//! Source-side structure that can be compared without translating prose.
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

macro_rules! rx {
    ($pat:literal) => {{
        static R: OnceLock<Regex> = OnceLock::new();
        R.get_or_init(|| Regex::new($pat).unwrap())
    }};
}

// Parse one balanced TeX argument, respecting escaped braces and Unicode.
pub(super) fn group(s: &str) -> Option<(&str, &str)> {
    let body = s.trim_start().strip_prefix('{')?;
    let mut depth = 1;
    let mut escaped = false;
    for (i, c) in body.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&body[..i], &body[i + 1..]));
                }
            }
            _ => (),
        }
    }
    None
}

/// Bind each explicit call to its source block and the section bearing its label.
/// IDs use block identity and occurrence order, independent of output language.
pub(super) fn section_calls(blocks: &[Value]) -> anyhow::Result<Vec<Value>> {
    let labels = rx!(r"\\label\s*\{([^{}]+)\}");
    let calls = rx!(r"\\(?:ref|autoref|nameref|[vV]ref|[cC]ref)\*?\s*\{([^{}]+)\}|\\hyperref\s*\[([^\[\]]+)\]|\\[cC]refrange\*?\s*\{([^{}]+)\}\s*\{([^{}]+)\}");
    let clean = |block: &Value| block["text"].as_str().unwrap_or("").lines()
        .map(super::strip_comment).collect::<Vec<_>>().join("\n");
    let mut targets = std::collections::BTreeMap::new();
    for (i, section) in blocks.iter().enumerate().filter(|(_, b)| b["kind"] == "section") {
        let text = clean(section);
        let next = blocks.get(i + 1).filter(|b| b["kind"] == "paragraph").map(clean).unwrap_or_default();
        let next = next.trim_start();
        for label in labels.captures_iter(&text).chain(labels.captures(next).filter(|c| c.get(0).unwrap().start() == 0)) {
            let key = label[1].trim().to_owned();
            anyhow::ensure!(targets.insert(key, &section["id"]).is_none(), "Duplicate TeX section label");
        }
    }
    let mut result = Vec::new();
    for block in blocks {
        let id=block["id"].as_str().filter(|s|!s.is_empty()).ok_or_else(||anyhow::anyhow!("Invalid TeX block ID"))?;
        let text = clean(block);
        let mut occurrence = 0;
        for call in calls.captures_iter(&text) {
            if crate::syntax::escaped(&text, call.get(0).unwrap().start()) { continue; }
            for key in call.iter().skip(1).flatten().flat_map(|m|m.as_str().split(',')).map(str::trim) {
                if let Some(target) = targets.get(key) {
                    occurrence += 1;
                    result.push(json!({"id":format!("{id}-call-{occurrence}"),
                        "origin_block":block["id"],"target_block":target,"label":key,
                        "locator":block["locator"],"command":call.get(0).unwrap().as_str()}));
                }
            }
        }
    }
    Ok(result)
}

pub(super) fn check_section_calls(source: &Value, rendering: &Value, delivery: &Value, raw: &str, inv: &crate::inventory::Inventory) -> Vec<Value> {
    let mut checks = Vec::new();
    let Some(calls) = source["section_calls"].as_array().filter(|v| !v.is_empty()) else { return checks };
    let canonical=raw.trim_start_matches('\u{feff}').replace("\r\n","\n").replace('\r',"\n");
    let lines: Vec<_> = canonical.lines().collect();
    let resolve_line=|value:&Value, scope:Option<&std::ops::RangeInclusive<usize>>|->Option<u64>{
        if let Some(n)=value.as_u64(){
            return scope.is_none_or(|range| usize::try_from(n).is_ok_and(|line| range.contains(&line))).then_some(n);
        }
        let needle=value["contains"].as_str().filter(|s|!s.is_empty())?;
        let mut matches=lines.iter().enumerate()
            .filter(|(i,s)|scope.is_none_or(|range|range.contains(&(i+1))) && s.contains(needle));
        let (i,_)=matches.next()?;
        matches.next().is_none().then_some(i as u64+1)
    };
    let mut units = std::collections::BTreeMap::<&str, Vec<&Value>>::new();
    for entry in rendering["mapping"].as_array().into_iter().flatten() {
        let loc = &entry["source"]["locator"];
        if let Some(id) = loc.as_str().or_else(|| loc["block_id"].as_str()) {
            units.entry(id).or_default().push(entry);
        }
    }
    let mut consumed = std::collections::BTreeSet::new();
    let mut target_ids=std::collections::BTreeMap::<usize,&str>::new();
    for call in calls {
        let origin = call["origin_block"].as_str().unwrap_or("");
        let target = call["target_block"].as_str().unwrap_or("");
        let mut heading_lines = units.get(target).into_iter().flatten().filter(|e| e["kind"] == "heading")
            .filter_map(|entry| usize::try_from(entry["start_line"].as_u64()?).ok())
            .collect::<Vec<_>>();
        let explicit_call = &delivery["calls"][call["id"].as_str().unwrap_or("")];
        let explicit_heading = &delivery["headings"][target];
        let source_marker = |block: &str, heading: bool| {
            let marker = format!("<!-- {block} -->");
            let mut matches = lines.iter().enumerate().filter(|(_, row)| {
                row.contains(&marker) && (!heading || crate::validate::heading(row).is_some())
            });
            let (i, _) = matches.next()?;
            matches.next().is_none().then_some(i)
        };
        let source_span = source_marker(origin, false).map(|start| {
                let abstract_block = source["blocks"].as_array().into_iter().flatten()
                    .any(|block| block["id"] == origin && block["kind"] == "abstract");
                let end = lines.iter().enumerate().skip(start + 1)
                    .find(|(_, row)| (!abstract_block && row.trim().is_empty()) || row.contains("<!--")
                        || crate::validate::heading(row).is_some())
                    .map_or(lines.len(), |(i, _)| i);
                start + 1..=end
            });
        let source_line = source_span.as_ref().and_then(|span| resolve_line(explicit_call, Some(span)));
        let marked=source_marker(target,true).map(|i|i+1);
        let has_marker=canonical.contains(&format!("<!-- {target} -->"));
        if rendering.is_null() {
            let heading_line=if explicit_heading.is_null() {marked}
                else {resolve_line(explicit_heading,None).and_then(|n|usize::try_from(n).ok())};
            if let Some(line)=heading_line {heading_lines.push(line);}
        }
        let hit = match heading_lines.as_slice() {
            [expected] if !has_marker || marked==Some(*expected) => {
                let unique=*target_ids.entry(*expected).or_insert(target)==target;
                inv.targets.iter().enumerate().find(|(i,(kind, href, line))| unique && !consumed.contains(i) &&
                    *kind == "heading" && inv.unique_heading_line(href)==Some(*expected) && (rendering.is_null() && (source_line == Some(*line as u64) || (explicit_call.is_null() && source_span.as_ref().is_some_and(|span| span.contains(line)))) ||
                        units.get(origin).into_iter().flatten().any(|entry|
                        entry["start_line"].as_u64().zip(entry["end_line"].as_u64()).is_some_and(|(a,b)| (a..=b).contains(&(*line as u64))))))
                    .map(|(i,_)| i)
            }
            _ => None,
        };
        if let Some(index) = hit { consumed.insert(index); }
        let covered=crate::handoff_native::require_call_coverage(call["id"].as_str().unwrap_or(""),hit.map(|_|target),target).is_ok();
        checks.push(json!({"code":"MAP_CALL_COVERAGE","location":call["id"],"expected":target,
            "actual":hit.map(|i| &inv.targets[i].1),"status":if covered {"pass"} else {"fail"}}));
    }
    checks
}

fn cell_span(cell: &str, command: &str) -> Option<usize> {
    let (_, rest) = cell.split_once(command)?;
    let rest = rest.trim_start();
    let rest = if rest.starts_with('[') {
        rest.split_once(']')?.1
    } else {
        rest
    };
    group(rest)?
        .0
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|&n| n > 0)
}

fn tabular_cells(raw: &str) -> Option<Vec<Vec<String>>> {
    let clean_raw = raw.lines().map(super::strip_comment).collect::<Vec<_>>().join("\n");
    let mut grids = rx!(r"\\begin\s*\{(tabular\*?|tabularx|longtable)\}").captures_iter(&clean_raw);
    let begin = grids.next()?;
    if grids.next().is_some() { return None; }
    let environment = &begin[1];
    let close = rx!(r"\\end\s*\{(tabular\*?|tabularx|longtable)\}");
    let tail = &clean_raw[begin.get(0)?.end()..];
    let end = close.captures(tail)?;
    if &end[1] != environment { return None; }
    let mut body = tail[..end.get(0)?.start()].trim_start();
    if environment == "tabularx" || environment == "tabular*" {
        body = group(body)?.1.trim_start();
    }
    if body.starts_with('[') {
        body = body.split_once(']')?.1;
    }
    body = group(body)?.1;
    let clean = rx!(r"\\(?:hline|toprule|midrule|bottomrule)\b|\\cline\s*\{[\d-]+\}")
        .replace_all(body, "");
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut chars = clean.chars().peekable();
    let mut depth = 0usize;
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'\\') && depth == 0 => {
                chars.next();
                if chars.peek() == Some(&'*') { chars.next(); }
                while chars.peek().is_some_and(|c| c.is_whitespace()) { chars.next(); }
                if chars.peek() == Some(&'[') {
                    chars.next();
                    let spacing: String = std::iter::from_fn(|| {
                        chars.next_if(|&c| c != ']')
                    }).collect();
                    if chars.next() != Some(']')
                        || !rx!(r"^\s*[+-]?(?:\d+(?:\.\d*)?|\.\d+)\s*(?:pt|bp|mm|cm|in|ex|em|pc|dd|cc|sp)\s*$").is_match(&spacing) { return None; }
                }
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            '\\' => {
                cell.push(c);
                if let Some(next) = chars.next() {
                    cell.push(next);
                }
            }
            '&' if depth == 0 => {
                row.push(std::mem::take(&mut cell));
            }
            '{' => {
                depth += 1;
                cell.push(c);
            }
            '}' => {
                depth = depth.checked_sub(1)?;
                cell.push(c);
            }
            _ => cell.push(c),
        }
    }
    if !row.is_empty() || !cell.trim().is_empty() {
        row.push(cell);
        rows.push(row);
    }
    (depth == 0).then_some(rows)
}

fn column_span(cell: &str) -> Option<usize> {
    if cell.contains("\\multicolumn") { cell_span(cell, "\\multicolumn") } else { Some(1) }
}

// Column coordinates are one-based. Grid row zero denotes the header.
fn table_merges(raw: &str) -> Option<Vec<Value>> {
    if !raw.contains("\\multicolumn") && !raw.contains("\\multirow") {
        return Some(vec![]);
    }
    let mut merges = Vec::new();
    for (row, cells) in tabular_cells(raw)?.iter().enumerate() {
        let mut col = 1usize;
        for cell in cells {
            let cols = column_span(cell)?;
            let rows = if cell.contains("\\multirow") { cell_span(cell, "\\multirow")? } else { 1 };
            if cols > 1 || rows > 1 {
                merges.push(json!({"row_start":row,"row_end":row.checked_add(rows-1)?,"column_start":col,"column_end":col.checked_add(cols-1)?}));
            }
            col = col.checked_add(cols)?;
        }
    }
    Some(merges)
}

fn table_cell_value(mut text: &str, math:&super::SourceMath) -> Option<String> {
    text = text.trim();
    while let Some(rest) = text.strip_prefix("\\multicolumn").or_else(|| text.strip_prefix("\\multirow")) {
        let rest = rest.trim_start();
        let rest = if rest.starts_with('[') { rest.split_once(']')?.1.trim_start() } else { rest };
        let (_, rest) = group(rest)?;
        let (_, rest) = group(rest.trim_start())?;
        let (value, tail) = group(rest.trim_start())?;
        if !tail.trim().is_empty() { return None; }
        text = value.trim();
    }
    if text.contains("\\multicolumn") || text.contains("\\multirow") || text.contains("\\cmidrule") {
        return None;
    }
    Some(super::render_prose_styles(&super::unfold_prose(text), 0,math))
}

pub(super) fn render_source_table(table: &Value, number: Option<&str>,math:&super::SourceMath) -> anyhow::Result<Value> {
    use anyhow::{ensure, Context};
    let raw = table["raw"].as_str().context("Missing source table text")?;
    let ordinal = table["navigation_index"].as_u64().filter(|&n| n > 0).context("Missing source table ordinal")?;
    let width = table["column_count"].as_u64().filter(|n| (1..=128).contains(n))
        .context("Unresolved source column layout")? as usize;
    let span_rows = tabular_cells(raw).context("Unresolved TeX table grammar")?;
    ensure!(span_rows.len() >= 2, "Expected a header and data rows");
    let mut plain = Vec::with_capacity(span_rows.len());
    for row in span_rows {
        let mut cells = Vec::with_capacity(width);
        for cell in row {
            let span = column_span(&cell).filter(|span| *span <= width - cells.len()).context("Invalid source column span")?;
            cells.push(table_cell_value(&cell, math).context("Unresolved TeX cell syntax")?);
            cells.resize(cells.len() + span - 1, String::new());
        }
        ensure!(cells.len() == width, "Source table row does not fill the declared grid");
        plain.push(cells);
    }
    let col_id = |i| format!("c_{i:06}");
    let row_id = |i| if i == 0 { "header".to_owned() } else { format!("r_{i:06}") };
    let columns: Vec<_> = plain[0].iter().enumerate().map(|(i, name)| json!({"id":col_id(i+1),"name":name})).collect();
    let rows: Vec<_> = plain.iter().enumerate().skip(1).map(|(r, cells)| {
        let fields = cells.iter().enumerate().map(|(i,value)| (col_id(i+1), json!(value))).collect::<serde_json::Map<_,_>>();
        json!({"id":row_id(r),"cells":fields})
    }).collect();
    let expected = table["merges"].as_array().context("Missing source merger geometry")?;
    let mut merges = Vec::with_capacity(expected.len());
    for span in expected {
        let number = |key| span[key].as_u64().and_then(|n| usize::try_from(n).ok()).context("Invalid source merge coordinate");
        merges.push(json!({
            "anchor":format!("{}.{}",row_id(number("row_start")?),col_id(number("column_start")?)),
            "end":format!("{}.{}",row_id(number("row_end")?),col_id(number("column_end")?))
        }));
    }
    let mut data = json!({"version":2,"locked":true,"theme":"grid","columns":columns,"rows":rows,"merges":merges});
    if let Some(number) = number {
        ensure!(rx!(r"(?i)^(?:[A-Z]?\d+(?:[.-]\d+)*|[IVXLCDM]+)$").is_match(number),
            "Unresolved visible source table number");
        let caption = table["source_caption"].as_str().filter(|caption| !caption.trim().is_empty())
            .context("Numbered source table is missing a caption")?;
        data["title"] = json!(format!("Table {number}. {caption}"));
    } else if let Some(caption) = table["source_caption"].as_str() {
        data["title"] = json!(caption);
    }
    let anchor = format!("tbl-{ordinal}");
    let findings = crate::grid::check_merges(&anchor, Some(table), &data);
    ensure!(findings.is_empty(), "Rendered table does not match the source merge grid: {findings:?}");
    let markdown = crate::yaml_emit::rich_table(&data, &anchor, true, "\n")?;
    Ok(json!({"anchor":anchor,"source_table":ordinal,"line_start":table["line_start"],
        "line_end":table["line_end"],"markdown":markdown}))
}

pub(super) fn diagram(raw: &str) -> Option<&str> {
    if let Some(start) = raw.find("\\begin{tikzcd}") {
        let end = raw[start..].find("\\end{tikzcd}")? + start + "\\end{tikzcd}".len();
        return Some(&raw[start..end]);
    }
    let start = raw.find("\\begin{array}")?;
    let end = raw[start..].find("\\end{array}")? + start + "\\end{array}".len();
    let array = &raw[start..end];
    rx!(r"\\(?:x(?:left|right)arrow|(?:long)?(?:left|right)arrow|downarrow|uparrow|to|mapsto)\b")
        .is_match(array)
        .then_some(array)
}

pub(super) fn annotate(record: &mut Value, ordinal: usize) {
    let raw = record["raw"].as_str().unwrap_or("");
    let env = record["environment"].as_str().unwrap_or("");
    let tag = rx!(r"\\tag\*?\s*\{([^{}]+)\}")
        .captures(raw)
        .map(|c| c[1].to_owned());
    let numbering = if tag.is_some() {
        "explicit"
    } else if record["kind"] == "table" {
        if rx!(r"\\caption\s*[\[\{]").is_match(raw) {
            "automatic"
        } else {
            "unnumbered"
        }
    } else if matches!(
        env,
        "equation" | "align" | "gather" | "multline" | "eqnarray"
    ) {
        "automatic"
    } else {
        "unnumbered"
    };
    let merges = if record["kind"] == "table" {
        Some(table_merges(raw))
    } else {
        None
    };
    let columns=rx!(r"\\begin\{(?:tabular|longtable)\}\s*(?:\[[^\]]*\]\s*)?\{([lcrX|\s]+)\}").captures(raw)
        .map(|c|c[1].chars().filter(|x|matches!(x,'l'|'c'|'r'|'X')).count()).filter(|n|*n>0);
    let diagram = diagram(raw).map(str::to_owned);
    let caption=if record["kind"]=="table" {
        let clean=raw.lines().map(super::strip_comment).collect::<Vec<_>>().join("\n");
        rx!(r"\\caption(?:\s*\[[^\]]*\])?\s*\{").find(&clean)
            .and_then(|m|group(&clean[m.end()-1..])).map(|(s,_)|s.trim().to_owned())
    } else {None};
    record["original_number"] = json!(tag);
    if let Some(caption)=caption {record["source_caption"]=json!(caption);}
    if let Some(columns)=columns{record["column_count"]=json!(columns);}
    record["numbering"] = json!(numbering);
    record["navigation_index"] = json!(ordinal);
    if let Some(spans) = merges {
        record["merges"] = json!(spans);
    }
    if let Some(array) = diagram {
        record["diagram_tex"] = json!(array);
    }
}

fn check_sheet_ranges(table:&Value,book:&Value,binding:&Value)->anyhow::Result<()>{
    use anyhow::{ensure,Context};
    let sheets=book["sheets"].as_array().context("Missing worksheets")?;
    let maps=binding["coordinates"].as_array().context("Supply source row and column coordinates for each worksheet")?;
    ensure!(sheets.len()==maps.len(),"Worksheet coordinate map count differs");
    let spans=table["merges"].as_array().context("Missing source spans")?;
    let mut covered=vec![false;spans.len()];
    let mut columns=std::collections::BTreeSet::new();
    for (sheet,map) in sheets.iter().zip(maps){
        let axis=|key:&str,size:usize|->anyhow::Result<Vec<u64>>{
            let values=map[key].as_array().context("Worksheet coordinate array")?.iter()
                .map(|v|v.as_u64().context("Expected nonnegative grid coordinate")).collect::<anyhow::Result<Vec<_>>>()?;
            ensure!(values.len()==size && values.windows(2).all(|v|v[0]<v[1]),"Worksheet coordinates must increase strictly");Ok(values)
        };
        let rows=axis("rows",sheet["rows"].as_array().context("Worksheet rows")?.len()+1)?;
        let cols=axis("columns",sheet["columns"].as_array().context("Worksheet columns")?.len())?;
        ensure!(cols.first().is_some_and(|c|*c>0),"Source column numbers begin at one");
        columns.extend(cols.iter().copied());
        let mut expected=Vec::new();
        for (i,span) in spans.iter().enumerate(){
            let val=|k:&str|span[k].as_u64().context("Invalid source merge coordinate");
            let (a,b,c,d)=(val("row_start")?,val("row_end")?,val("column_start")?,val("column_end")?);
            ensure!(a<=b && c<=d && c>0,"Invalid source merge bounds");
            let rr=rows.partition_point(|n|*n<a)..rows.partition_point(|n|*n<=b);
            let cc=cols.partition_point(|n|*n<c)..cols.partition_point(|n|*n<=d);
            if rr.is_empty()||cc.is_empty(){continue;}
            ensure!(rr.len() as u64-1==b-a && cc.len() as u64-1==d-c,"A source merge crosses a worksheet boundary");
            covered[i]=true;
            expected.push(json!({"row_start":rr.start,"row_end":rr.end-1,"column_start":cc.start+1,"column_end":cc.end}));
        }
        let projected=json!({"merges":expected});
        let errors=crate::grid::check_merges("worksheet",Some(&projected),sheet);
        ensure!(errors.is_empty(),"Worksheet merged grid differs: {:?}",errors.first().map(|e|e.code));
    }
    let width=table["column_count"].as_u64().context("Source column count required for worksheet coverage")?;
    ensure!(columns.len() as u64==width && columns.last()==Some(&width),"Worksheet union differs from source columns");
    ensure!(covered.into_iter().all(|v|v),"Source merge omitted from all worksheets");Ok(())
}

// Inspect only active display-math blocks, never text in comments or code fences.
#[cfg(test)]
pub(crate) fn check_structure(
    source: &Value,
    raw: &str,
    inv: &crate::inventory::Inventory,
) -> (Vec<Value>, Vec<Value>) {
    check_structure_with_diagrams(source,raw,inv,&Default::default())
}

pub(crate) fn check_structure_with_diagrams(
    source: &Value, raw: &str, inv: &crate::inventory::Inventory, confirmed: &std::collections::BTreeSet<u64>,
) -> (Vec<Value>, Vec<Value>) {
    let mut prompts = Vec::new();
    let mut checks = Vec::new();
    let mut check = |code: &str, loc: String, expected: Value, actual: Value| {
        checks.push(json!({"code":code,"location":loc,"expected":expected,"actual":actual,"status":if expected==actual{"pass"}else{"fail"}}));
    };
    let canonical=raw.trim_start_matches('\u{feff}').replace("\r\n","\n").replace('\r',"\n");
    let lines: Vec<_> = canonical.lines().collect();
    let compact = |s: &str| s.split_whitespace().collect::<String>();
    if let Some(figures)=source["figures"].as_array().filter(|rows|!rows.is_empty()){
        let actual=inv.counts.get("figures").copied().unwrap_or(0);
        if actual<figures.len(){
            check("SOURCE_FIGURE_MISSING","TeX figure environments including appendices".into(),json!(figures.len()),json!(actual));
        }
        prompts.push(json!({"code":"SOURCE_FIGURE_IDENTITY_REVIEW","status":"pending",
            "source_figures":figures.len(),"candidate_figures":actual,"message":"逐图核对正文和附录图的身份、顺序及裁图内容。"}));
    }
    let media=rx!(r"(?i)\\(?:movie|includemedia|includevideo)\b");
    for block in source["blocks"].as_array().into_iter().flatten(){
        if block["text"].as_str().is_some_and(|s|s.lines().any(|l|media.is_match(&super::strip_comment(l)))){
            prompts.push(json!({"code":"SOURCE_VIDEO_REVIEW","status":"pending","location":block["locator"],
                "message":"核对源视频是否本地可得、补充材料归属及笔记中的实际引用。"}));
        }
    }
    let formula_ranges: Vec<_> = inv
        .events
        .iter()
        .flat_map(|(end, events)| {
            events
                .iter()
                .filter(|(k, _)| *k == "formula")
                .map(move |(_, start)| (*start, *end))
        })
        .collect();
    let formulas:Vec<_>=formula_ranges.iter().map(|&(start,end)|compact(&lines[start-1..end].join("\n"))).collect();
    let math=super::SourceMath::new(source);
    let mut in_formula=vec![false;lines.len()];
    for &(start,end) in &formula_ranges {in_formula[start-1..end].fill(true);}
    let display_lines:Vec<_>=crate::inventory::display_source_lines(&canonical).collect();
    let mut bracket=false;
    let mut active=String::new();
    for (i,line) in crate::inventory::visible(&canonical,false).iter().enumerate() {
        let raw_math=&display_lines[i];
        let inside=in_formula.get(i)==Some(&true) || bracket;
        if inside {active.push_str(&super::strip_comment(raw_math));} else {active.push_str(line);}
        active.push('\n');
        if bracket {
            if raw_math.trim()==r"\]" {bracket=false;}
        } else if line.trim()==r"\[" && !inside {bracket=true;}
    }
    let has_raw_tikz=rx!(r"\\begin\s*\{\s*tikzcd\s*\}").find_iter(&active)
        .any(|m|!crate::syntax::escaped(&active,m.start()));
    let delivered_arrays:Vec<_>=formula_ranges.iter().filter_map(|&(start,end)|{
        let display=display_lines[start-1..end].join("\n");
        Some(display.trim().strip_prefix("$$")?.strip_suffix("$$")?.trim().to_owned())
    }).collect();
    for eq in source["equations"].as_array().into_iter().flatten() {
        if let Some(array) = eq["diagram_tex"].as_str() {
            let location = format!("TeX line {}", eq["line_start"]);
            if array.contains("\\begin{tikzcd}") {
                let delivered = eq["line_start"].as_u64().is_some_and(|line| confirmed.contains(&line)) && !has_raw_tikz;
                check("TEX_DIAGRAM",location.clone(),json!(true),json!(delivered));
                if !delivered { prompts.push(json!({"code":"TEX_DIAGRAM_REVIEW","status":"pending","location":location,
                    "message":"缺少与源 PDF、选区、确认图片及实际嵌入绑定的交换图。"})); }
            } else {
                let expected=eq["raw"].as_str().filter(|raw|diagram(raw)==Some(array)).and_then(|raw|math.display(raw));
                let delivered=expected.is_some_and(|target|delivered_arrays.iter().any(|s|s==target.trim()));
                check("TEX_DIAGRAM",location,json!(true),json!(delivered));
            }
        }
        // Navigation IDs may be attached to unnumbered math. Reject invented
        // displayed tags when the unchanged expression identifies its source.
        if eq["numbering"] == "unnumbered" {
            let body = eq["raw"].as_str().unwrap_or("").trim();
            let expr = body
                .strip_prefix("\\[")
                .and_then(|s| s.strip_suffix("\\]"))
                .or_else(|| body.strip_prefix("$$").and_then(|s| s.strip_suffix("$$")));
            if let Some(expr) = expr.filter(|s| !s.trim().is_empty()) {
                let expected = compact(expr);
                for f in formulas.iter().filter(|f| f.contains("\\tag")) {
                    let without = rx!(r"\\tag\*?\{[^{}]+\}").replace_all(f.trim_matches('$'), "");
                    if without == expected {
                        check(
                            "EQUATION_SOURCE_NUMBER",
                            format!("TeX line {}", eq["line_start"]),
                            Value::Null,
                            json!("added tag"),
                        );
                    }
                }
            }
        }
    }
    let mut sheets = std::collections::BTreeMap::new();
    let table_count = source["tables"].as_array().map_or(0, Vec::len);
    for (line, data) in &inv.rich_tables {
        if table_count==0 {continue;}
        let end=inv.events.iter().find(|(_,events)|events.iter().any(|(k,start)|*k=="table" && start==line)).map(|(end,_)|*end+1);
        let anchor=inv.anchors.iter().find(|(key,n)|key.starts_with("tbl-")&&Some(**n)==end).map(|(key,_)|key.as_str()).unwrap_or("");
        let binding=&source["table_delivery"][anchor];
        let children=data["sheets"].as_array().map(Vec::as_slice).unwrap_or_default();
        let sources=if let Some(ids)=binding["source_tables"].as_array(){
            ids.iter().map(|id|id.as_u64().and_then(|n|usize::try_from(n).ok()).unwrap_or(0)).collect::<Vec<_>>()
        }else if children.len()<=1{
            anchor.strip_prefix("tbl-").and_then(|n|n.parse::<usize>().ok()).into_iter().collect()
        }else{vec![]};
        if sources.is_empty() || sources.len()!=1 && sources.len()!=children.len(){
            check("SOURCE_TABLE_OWNERSHIP",format!("line {line}"),json!("per-workbook source table IDs"),json!(sources));continue;
        }
        for (j,id) in sources.iter().copied().enumerate(){
            let unit=if children.is_empty() || sources.len()==1 && children.len()>1{data}else{&children[j]};
            if id==0 || id>table_count || sheets.insert(id,(*line,unit,binding)).is_some(){
                check("SOURCE_TABLE_OWNERSHIP",format!("line {line}"),json!("unique source table ID"),json!(id));
            }
        }
    }
    if sheets.len() != table_count && table_count > 0 {
        check("SOURCE_TABLE_OWNERSHIP", "Rich Table".into(), json!(table_count), json!(sheets.len()));
    }
    let mut numbered=0usize;
    for (i, table) in source["tables"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let is_numbered=table["numbering"]=="automatic"||table["numbering"]=="explicit";
        if is_numbered{numbered+=1;}
        let anchor = format!("tbl-{}", i + 1);
        let Some((line, sheet,binding)) = sheets.get(&(i+1)) else {
            check(
                "SOURCE_TABLE_MISSING",
                format!("TeX line {}", table["line_start"]),
                json!(anchor),
                Value::Null,
            );
            continue;
        };
        let location = format!("line {line}");
        if is_numbered {
            let title = sheet["title"].as_str().unwrap_or("").trim();
            let caption = rx!(r"(?i)^(?:\*\*)?(?:表|table)\s*([A-Z]?\d+(?:[.-]\d+)*|[IVXLCDM]+)(?:\*\*)?[\s.：:、—–-]+(?:\*\*)?\s*[^*\s]");
            check("SOURCE_TABLE_TITLE", location.clone(), json!(true), json!(caption.is_match(title)));
            let number=table["original_number"].as_str().map(str::to_owned).unwrap_or_else(||numbered.to_string());
            let actual=caption.captures(title).and_then(|c|c.get(1)).map(|m|m.as_str());
            if source["custom_table_numbers"]==true && table["original_number"].is_null(){
                prompts.push(json!({"code":"TABLE_SOURCE_NUMBER_REVIEW","status":"pending","location":location,
                    "message":"源稿自定义表号，请按排印原号逐表核实。"}));
            }else{
                check("TABLE_SOURCE_NUMBER",location.clone(),json!(number),json!(actual));
            }
            if let Some(children) = sheet["sheets"].as_array() {
                let repeated = children.iter().any(|s| s["title"].as_str().is_some_and(|s| caption.is_match(s.trim())));
                check("SOURCE_TABLE_DUPLICATE_TITLE", location.clone(), json!(false), json!(repeated));
            } else if let Some((_, workbook)) = inv.rich_tables.iter().find(|(n,_)| n == line) {
                if workbook["version"] == 3 && workbook["title"].as_str().is_some_and(|s| caption.is_match(s.trim())) {
                    check("SOURCE_TABLE_DUPLICATE_TITLE", location.clone(), json!(false), json!(true));
                }
            }
            let before = lines[..line.saturating_sub(1)].iter().rev().map(|s| s.trim()).find(|s| !s.is_empty());
            let end = inv.events.iter().find(|(_,es)| es.iter().any(|(kind,start)| *kind == "table" && start == line)).map(|(end,_)| *end);
            let after = end.and_then(|n| lines.get(n..)).into_iter().flatten().map(|s| s.trim())
                .find(|s| !s.is_empty() && !s.starts_with("^tbl-"));
            let external_caption = rx!(r"(?i)^(?:\*\*)?(?:表|table)\s*(?:[A-Z]?\d+(?:[.-]\d+)*|[IVXLCDM]+)\s*[.：:、—–-]");
            let outside = [before, after].into_iter().flatten().any(|s| s == title || external_caption.is_match(s) &&
                (s.starts_with("**")||s.contains('：')||s.split_once(':').is_some_and(|(prefix,_)|prefix.len()<20)));
            check("SOURCE_TABLE_OUTSIDE_TITLE", location.clone(), json!(false), json!(outside));
        }
        if table["merges"].is_null() {
            check(
                "SOURCE_MERGE_UNRESOLVED",
                location.clone(),
                json!("resolved source spans"),
                Value::Null,
            );
        } else if sheet.get("sheets").is_none() {
            if let Some(width)=table["column_count"].as_u64(){
                check("SOURCE_TABLE_COLUMNS",location.clone(),json!(width),json!(sheet["columns"].as_array().map(Vec::len)));
            }
            for f in crate::grid::check_merges(&location, Some(table), sheet) {
                check(
                    f.code,
                    location.clone(),
                    json!("source merge grid"),
                    json!(f.message),
                );
            }
        } else if let Err(e)=check_sheet_ranges(table,sheet,binding){
            check("SOURCE_MERGE_UNRESOLVED", location.clone(), json!("matching source merge coordinates for each sheet"), json!(e.to_string()));
        }
        if table["numbering"] == "unnumbered" {
            let title = sheet["title"].as_str().unwrap_or("");
            let visible = rx!(r"(?i)^\s*(?:\*\*)?(?:表|table)\s*[A-Za-z]?\d+").is_match(title);
            check(
                "TABLE_SOURCE_NUMBER",
                location,
                Value::Null,
                if visible { json!(title) } else { Value::Null },
            );
        }
    }
    let header: Vec<_> = lines
        .iter()
        .enumerate()
        .take_while(|(_, s)| !s.trim_start().starts_with("## "))
        .filter(|(_, s)| !s.trim_start().starts_with("<!--"))
        .collect();
    for note in source["correspondence_notes"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let emails = note["emails"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        let found = header.iter().any(|(_, s)| redundant_correspondence(note["text"].as_str().unwrap_or(""), s))
            || header.iter().any(|(_, s)| {
            rx!(r"(?i)correspond(?:ing|ence)\b|通讯作者|通信作者").is_match(s)
                && emails.iter().all(|email| s.contains(email))
        });
        check(
            "CORRESPONDENCE_NOTE",
            format!("header (TeX line {})", note["line"]),
            json!(true),
            json!(found),
        );
    }
    (checks, prompts)
}

/// A standalone correspondence label is redundant only when every detail
/// is already present on one starred author entry.
pub(crate) fn redundant_correspondence(note: &str, authors: &str) -> bool {
    let note = note.trim().trim_start_matches('>').trim();
    let Some(label) = rx!(r"(?i)^\**(?:corresponding author|correspondence|通讯作者|通信作者)\**\s*[:：]\**\s*").find(note) else {
        return false;
    };
    let detail = note[label.end()..].trim().trim_end_matches(['.', '。']).trim();
    for author in rx!(r"\[([^\]\r\n]+)\]\(mailto:([^\s)]+)\)\$\{\}\^\{([^{}]+)\}\$").captures_iter(authors) {
        if !author[3].split(',').any(|mark| matches!(mark.trim(), "*" | "\\ast" | "\\star")) {
            continue;
        }
        let name = &author[1];
        let email = &author[2];
        let labeled = format!("[{email}](mailto:{email})");
        let tex = format!("\\href{{mailto:{email}}}{{{email}}}");
        if [email, labeled.as_str(), tex.as_str()].iter().any(|value|
            detail.eq_ignore_ascii_case(value)
                || detail.eq_ignore_ascii_case(&format!("{name} ({value})"))
        ) {
            return true;
        }
    }
    false
}

pub(super) fn correspondence(text: &str) -> Vec<Value> {
    let mut notes = vec![];
    for m in rx!(r"\\(?:footnote|thanks|cortext)\b(?:\s*\[[^\]]*\])?").find_iter(text) {
        let Some((body, _)) = group(&text[m.end()..]) else {
            continue;
        };
        if !rx!(r"(?i)correspond(?:ing|ence)\b|通讯作者|通信作者").is_match(body) {
            continue;
        }
        let emails: std::collections::BTreeSet<_> =
            rx!(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")
                .find_iter(body)
                .map(|m| m.as_str())
                .collect();
        notes.push(json!({"text":body,"emails":emails,"line":text[..m.start()].bytes().filter(|&c|c==b'\n').count()+1}));
    }
    notes
}
