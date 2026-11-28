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
fn group(s: &str) -> Option<(&str, &str)> {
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

// Column coordinates are one-based. Grid row zero denotes the header.
fn table_merges(raw: &str) -> Option<Vec<Value>> {
    if !raw.contains("\\multicolumn") && !raw.contains("\\multirow") {
        return Some(vec![]);
    }
    let begin = rx!(r"\\begin\{(tabular\*?|tabularx|longtable)\}").captures(raw)?;
    let environment = &begin[1];
    let end = format!("\\end{{{environment}}}");
    let mut body = raw[begin.get(0)?.end()..].split_once(&end)?.0.trim_start();
    if environment == "tabularx" || environment == "tabular*" {
        body = group(body)?.1.trim_start();
    }
    if body.starts_with('[') {
        body = body.split_once(']')?.1;
    }
    body = group(body)?.1;
    let clean = body
        .lines()
        .map(super::strip_comment)
        .collect::<Vec<_>>()
        .join("\n");
    let clean = rx!(r"\\(?:hline|toprule|midrule|bottomrule)\b|\\cline\s*\{[\d-]+\}")
        .replace_all(&clean, "");
    let mut merges = vec![];
    let mut row = 0usize;
    let mut col = 1usize;
    let mut cell = String::new();
    let mut chars = clean.chars().peekable();
    let mut depth = 0usize;
    let mut finish = |cell: &str, row: usize, col: usize| -> Option<usize> {
        let cols = if cell.contains("\\multicolumn") {
            cell_span(cell, "\\multicolumn")?
        } else {
            1
        };
        let rows = if cell.contains("\\multirow") {
            cell_span(cell, "\\multirow")?
        } else {
            1
        };
        if cols > 1 || rows > 1 {
            merges.push(json!({"row_start":row,"row_end":row.checked_add(rows-1)?,"column_start":col,"column_end":col.checked_add(cols-1)?}));
        }
        col.checked_add(cols)
    };
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'\\') && depth == 0 => {
                chars.next();
                finish(&cell, row, col)?;
                cell.clear();
                row += 1;
                col = 1;
            }
            '\\' => {
                cell.push(c);
                if let Some(next) = chars.next() {
                    cell.push(next);
                }
            }
            '&' if depth == 0 => {
                col = finish(&cell, row, col)?;
                cell.clear();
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
    finish(&cell, row, col)?;
    (depth == 0).then_some(merges)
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
    let diagram = diagram(raw).map(str::to_owned);
    record["original_number"] = json!(tag);
    record["numbering"] = json!(numbering);
    record["navigation_index"] = json!(ordinal);
    if let Some(spans) = merges {
        record["merges"] = json!(spans);
    }
    if let Some(array) = diagram {
        record["diagram_tex"] = json!(array);
    }
}

// Inspect only active display-math blocks, never text in comments or code fences.
pub(crate) fn check_structure(
    source: &Value,
    raw: &str,
    inv: &crate::inventory::Inventory,
) -> (Vec<Value>, Vec<Value>) {
    let mut prompts = Vec::new();
    let mut checks = Vec::new();
    let mut check = |code: &str, loc: String, expected: Value, actual: Value| {
        checks.push(json!({"code":code,"location":loc,"expected":expected,"actual":actual,"status":if expected==actual{"pass"}else{"fail"}}));
    };
    let lines: Vec<_> = raw.lines().collect();
    let compact = |s: &str| s.split_whitespace().collect::<String>();
    let formulas: Vec<_> = inv
        .events
        .iter()
        .flat_map(|(end, events)| {
            events
                .iter()
                .filter(|(k, _)| *k == "formula")
                .map(move |(_, start)| (*start, *end))
        })
        .map(|(start, end)| compact(&lines[start - 1..end].join("\n")))
        .collect();
    for eq in source["equations"].as_array().into_iter().flatten() {
        if let Some(array) = eq["diagram_tex"].as_str() {
            let expected = compact(array);
            let location = format!("TeX line {}", eq["line_start"]);
            if formulas.iter().any(|f| f.contains(&expected)) {
                check("TEX_DIAGRAM", location, json!(true), json!(true));
            } else if array.contains("\\begin{tikzcd}") {
                prompts.push(json!({"code":"TEX_DIAGRAM_REVIEW","status":"pending","location":location,"message":"逐箭头核对 tikzcd 的 MathJax 转写、节点和方向。"}));
            } else {
                check("TEX_DIAGRAM", location, json!(true), json!(false));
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
    let mut sheets = Vec::new();
    for (line, data) in &inv.rich_tables {
        if data["version"] == 3 {
            sheets.extend(
                data["sheets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|sheet| (*line, sheet)),
            );
        } else {
            sheets.push((*line, data));
        }
    }
    for (i, table) in source["tables"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let anchor = format!("tbl-{}", i + 1);
        let bound = inv
            .anchors
            .get(&anchor)
            .and_then(|line| line.checked_sub(1))
            .and_then(|end| inv.events.get(&end))
            .and_then(|events| events.iter().find(|(kind, _)| *kind == "table"))
            .and_then(|(_, start)| sheets.iter().find(|(line, _)| line == start));
        let matched = bound.or_else(|| {
            (sheets.len() == source["tables"].as_array().map_or(0, Vec::len))
                .then(|| sheets.get(i))
                .flatten()
        });
        let Some((line, sheet)) = matched else {
            check(
                "SOURCE_TABLE_MISSING",
                format!("TeX line {}", table["line_start"]),
                json!(anchor),
                Value::Null,
            );
            continue;
        };
        let location = format!("line {line}");
        if table["merges"].is_null() {
            check(
                "SOURCE_MERGE_UNRESOLVED",
                location.clone(),
                json!("resolved source spans"),
                Value::Null,
            );
        } else {
            for f in crate::grid::check_merges(&location, Some(table), sheet) {
                check(
                    f.code,
                    location.clone(),
                    json!("source merge grid"),
                    json!(f.message),
                );
            }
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
        let found = header.iter().any(|(_, s)| {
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
