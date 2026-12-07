//! Align a numbered TeX bibliography with entries actually printed in the PDF.
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::{BTreeMap, BTreeSet}, sync::OnceLock};

struct Reference<'a> {
    number: usize,
    text: &'a str,
    block_id: &'a str,
    page: u64,
    corner: [f64; 2],
}

fn numbered_entries(layout: &Value) -> Result<Vec<Reference<'_>>> {
    let pages = layout["pages"].as_array().context("Missing PDF layout pages")?;
    let blocks: Vec<_> = pages.iter().enumerate()
        .flat_map(|(page_index, page)| page["blocks"].as_array().into_iter().flatten().map(move |block| (page_index, block))).collect();
    let first = blocks.iter().position(|(_, block)| block["kind"] == "reference").context("Missing numbered PDF references")?;
    let last = blocks.iter().rposition(|(_, block)| block["kind"] == "reference").unwrap();
    let start = blocks[..first].iter().rposition(|(_, block)| block["kind"] == "heading"
        && block["text"].as_str().is_some_and(|title| title.trim().eq_ignore_ascii_case("References")))
        .map_or(first, |heading| heading + 1);
    let end = blocks[last + 1..].iter().position(|(_, block)| block["kind"] == "heading")
        .map_or(blocks.len(), |heading| last + 1 + heading);
    let start_page = blocks.get(start.saturating_sub(1)).unwrap_or(&blocks[first]).0;
    let end_page = blocks.get(end).map_or(pages.len() - 1, |(page, _)| *page);
    ensure!(pages[start_page..=end_page].iter().all(|page|
        page["page_visual_required"] != true && page["ocr_whole_page"] != true),
        "PDF bibliography page requires visual verification");
    let mut entries = Vec::new();
    for (_, block) in &blocks[start..end] {
            ensure!(block["kind"] == "reference", "PDF bibliography contains content with no numbered reference binding");
            let (number, text) = block["text"].as_str().and_then(|text| text.strip_prefix('['))
                .and_then(|text| text.split_once(']')).context("PDF bibliography has an unbound continuation or unnumbered entry")?;
            let number = number.parse::<usize>().context("Invalid PDF bibliography entry number")?;
            ensure!(block["garbled"] == false && block["visual_required"] == false,
                "Numbered PDF reference {number} requires visual verification");
            let block_id = block["id"].as_str().context("Missing numbered reference block ID")?;
            let page = block["page"].as_u64().context("Missing numbered reference page")?;
            let point = &block["bbox"];
            let x = point[0].as_f64().context("Missing reference origin x")?;
            let y = point[1].as_f64().context("Missing reference origin y")?;
            let text = text.trim();
            ensure!(!text.is_empty() && number > 0, "Invalid numbered reference block");
            entries.push(Reference { number, text, block_id, page, corner: [x, y] });
    }
    Ok(entries)
}

pub(crate) fn assemble(scaffold: &str, tex: &Value, layout: &Value) -> Result<(String, Value)> {
    let bib = &tex["bibtex_evidence"];
    for field in ["pending", "pending_commands", "pending_declarations", "unsupported_members"] {
        ensure!(bib[field].as_array().is_some_and(Vec::is_empty), "Unresolved TeX bibliography field: {field}");
    }
    ensure!(tex["references"].as_array().is_some_and(Vec::is_empty), "A TeX bibliography is already present");
    let keys = tex["citations"].as_array().filter(|keys| !keys.is_empty()).context("Missing cited TeX keys")?;
    let known = bib["entries"].as_object().context("Missing source bibliography keys")?;
    let destinations = layout["named_link_evidence"]["destinations"].as_object().context("Missing PDF named destinations")?;
    let entries = numbered_entries(layout)?;
    let by_number: BTreeMap<_, _> = entries.iter().map(|entry| (entry.number, entry)).collect();
    ensure!(entries.len() == keys.len() && entries.len() == by_number.len() && by_number.keys().copied().eq(1..=entries.len()),
        "PDF numbered references do not uniquely cover the cited TeX keys");

    let mut by_key = BTreeMap::new();
    let mut evidence = Vec::new();
    for key in keys {
        let key = key.as_str().filter(|key| known.contains_key(*key)).context("Cited key has no known TeX entry")?;
        let destination = destinations.get(&format!("cite.{key}")).context("Cited key has no PDF destination")?;
        let page = destination["page"].as_u64().context("Invalid citation destination page")?;
        let x = destination["point"][0].as_f64().context("Missing citation destination x")?;
        let y = destination["point"][1].as_f64().context("Missing citation destination y")?;
        // The anchor may sit above or just to the left of the first glyph.
        // Do not use a nearest-neighbor match if two entries fit that envelope.
        let mut matches = entries.iter().filter(|entry| entry.page == page
            && (-6.0..=2.0).contains(&(x - entry.corner[0])) && (-10.0..=1.0).contains(&(y - entry.corner[1])));
        let found = matches.next().context("PDF citation destination does not identify a numbered entry")?;
        ensure!(matches.next().is_none() && by_key.insert(key, found.number).is_none(), "Ambiguous citation destination: {key}");
        evidence.push(json!({"key":key,"number":found.number,"page":page,"block_id":found.block_id}));
    }
    ensure!(by_key.values().collect::<BTreeSet<_>>().len() == keys.len(), "Several cited keys resolve to the same PDF number");

    let prose: BTreeSet<_> = tex["blocks"].as_array().into_iter().flatten().filter(|block| block["kind"] == "paragraph")
        .filter_map(|block| block["id"].as_str()).collect();
    let (mut output, used) = replace_citations(scaffold, &by_key, &prose)?;
    ensure!(used.len() == keys.len(), "Some TeX citations could not be safely rewritten from their source paragraph");
    static UNSUPPORTED_CITATION: OnceLock<Regex> = OnceLock::new();
    let unsupported = UNSUPPORTED_CITATION.get_or_init(|| Regex::new(r"(?i)\\[a-z]*cite[a-z]*\b").unwrap());
    ensure!(!unsupported.is_match(&output), "An unsupported or protected TeX citation remains in the source scaffold");
    ensure!(!output.lines().any(|line| line.starts_with("## References")), "Scaffold already contains a References section");
    output.push_str("\n## References\n\n");
    for (number, entry) in by_number {
        let text = entry.text.lines().map(str::trim).collect::<Vec<_>>().join(" ");
        output.push_str(&format!("{number}. {} ^ref-{number}\n",crate::render::literal(&text)));
    }
    Ok((output, json!(evidence)))
}

fn replace_citations<'a>(body: &str, references: &BTreeMap<&'a str, usize>, prose: &BTreeSet<&str>) -> Result<(String, BTreeSet<&'a str>)> {
    static CITATION: OnceLock<Regex> = OnceLock::new();
    static TEX_INLINE: OnceLock<Regex> = OnceLock::new();
    let citation = CITATION.get_or_init(|| Regex::new(
        r"\\cite[ \t]*(?:\[([\p{L}\p{N} .,:;()~\-]+)\][ \t]*)?\{([A-Za-z0-9_.:+/-]+(?:[ \t]*,[ \t]*[A-Za-z0-9_.:+/-]+)*)\}"
    ).unwrap());
    let tex_inline = TEX_INLINE.get_or_init(|| Regex::new(r"\\[\\()$]|\$\$?").unwrap());
    let visible = crate::tex_source::visible_citation_positions(body)?;
    let mut used = BTreeSet::new();
    let mut output = String::with_capacity(body.len());
    let mut in_prose = false;
    let mut math_end = None;
    let mut html_comment = false;
    for (index, line) in body.lines().enumerate() {
        let unhidden = crate::tex_source::visible_tex_line(line, &mut html_comment);
        ensure!(!unhidden.contains("\\iffalse"), "Conditional TeX requires citation review");
        let marker = line.strip_prefix("<!-- ").and_then(|line| line.split_once(" --> ")).map(|(mark, _)| mark);
        if let Some(mark) = marker {
            ensure!(math_end.is_none(), "Unclosed TeX math at a source block boundary");
            in_prose = prose.contains(mark);
        } else if line.trim().is_empty() || line.starts_with([ '<', '#', '`' ]) || line.trim_start().starts_with("$$") {
            ensure!(math_end.is_none(), "Unclosed TeX math at a source block boundary");
            in_prose = false;
        }
        if !in_prose {
            output.push_str(line);
            output.push('\n');
            continue;
        }
        ensure!(!["verbatim", "verbatim*", "Verbatim", "lstlisting", "minted", "comment"].iter()
            .any(|environment| unhidden.contains(&format!("\\begin{{{environment}}}"))), "TeX literal environment requires citation review");
        let mut protected_tex = Vec::new();
        let mut from = 0;
        for delimiter in tex_inline.find_iter(&unhidden).filter(|m| !crate::syntax::escaped(&unhidden, m.start())) {
            let marker = delimiter.as_str();
            match math_end {
                Some(end) if end == marker => {
                    protected_tex.push(from..delimiter.end());
                    math_end = None;
                }
                None => {
                    math_end = match marker { r"\(" => Some(r"\)"), "$" => Some("$"), "$$" => Some("$$"), _ => None };
                    from = delimiter.start();
                }
                _ => {}
            }
        }
        if math_end.is_some() { protected_tex.push(from..line.len()); }
        if !line.contains("\\cite") || line.contains('`') || line.contains("\\verb")
            || line.contains("\\[") || line.contains("\\]") {
            output.push_str(line);
        } else {
            let mut last = 0;
            for capture in citation.captures_iter(line) {
                let span = capture.get(0).unwrap();
                if !visible.contains(&(index, span.start())) || protected_tex.iter()
                    .any(|range| range.start < span.end() && span.start() < range.end) { continue; }
                let links = capture[2].split(',').map(str::trim).map(|key| {
                    let (&original, &number) = references.get_key_value(key).context("Unbound TeX citation")?;
                    used.insert(original);
                    Ok(format!("[{number}](<#^ref-{number}>)"))
                }).collect::<Result<Vec<_>>>()?;
                output.push_str(&line[last..span.start()]);
                let note = capture.get(1).map(|note| format!(", {}", crate::render::literal(&note.as_str().replace('~', "\u{a0}"))))
                    .unwrap_or_default();
                output.push_str(&format!("<sup>\\[{}{note}\\]</sup>", links.join(",")));
                last = span.end();
            }
            output.push_str(&line[last..]);
        }
        output.push('\n');
    }
    ensure!(math_end.is_none(), "Unclosed TeX math in source paragraph");
    Ok((output, used))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn citation_order_comes_from_the_pdf_and_ambiguous_links_are_rejected() {
        let tex = json!({"bibtex_evidence":{"entries":{"alpha":{},"beta":{}},"pending":[],"pending_commands":[],
            "pending_declarations":[],"unsupported_members":[]},"citations":["alpha","beta"],"references":[],
            "blocks":[{"kind":"paragraph","id":"main-tex-b2"}]});
        let mut layout = json!({"named_link_evidence":{"destinations":{
            "cite.alpha":{"page":2,"point":[10,56]},"cite.beta":{"page":2,"point":[10,24]}}},"pages":[{"blocks":[
            {"kind":"reference","page":2,"id":"b2-1","bbox":[12,28,40,30],"text":"[1] First item", "garbled":false,"visual_required":false},
            {"kind":"reference","page":2,"id":"b2-2","bbox":[12,61,40,63],"text":"[2] Second item", "garbled":false,"visual_required":false}
        ]}]});
        let input = "<!-- main-tex-b2 --> A paragraph continues.\nSee \\cite{alpha,beta}.\n";
        let (output, mapping) = assemble(input, &tex, &layout).unwrap();
        assert!(output.contains("<sup>\\[[2](<#^ref-2>),[1](<#^ref-1>)\\]</sup>"));
        assert!(output.ends_with("1. First item ^ref-1\n2. Second item ^ref-2\n"));
        assert_eq!(mapping[0]["number"], 2);
        let annotated = input.replace("\\cite{alpha,beta}", "\\cite[Theorem~4.6]{alpha,beta}");
        let (output, _) = assemble(&annotated, &tex, &layout).unwrap();
        assert!(output.contains("<sup>\\[[2](<#^ref-2>),[1](<#^ref-1>), Theorem\u{a0}4.6\\]</sup>"));
        let mixed = "<!-- main-tex-b2 --> Formula \\(x + % \\)\n\\cite[Lemma 3.3]{alpha}\\) and outside \\cite{beta}.\n";
        let (draft, _) = replace_citations(mixed, &BTreeMap::from([("alpha", 2), ("beta", 1)]), &BTreeSet::from(["main-tex-b2"])).unwrap();
        assert!(draft.contains(r"\cite[Lemma 3.3]{alpha}\) and outside <sup>\[[1](<#^ref-1>)\]</sup>"));
        assert!(assemble(mixed, &tex, &layout).is_err());
        let dollar = mixed.replace(r"\(", "$" ).replace(r"\)", "$" );
        let (draft, _) = replace_citations(&dollar, &BTreeMap::from([("alpha", 2), ("beta", 1)]), &BTreeSet::from(["main-tex-b2"])).unwrap();
        assert!(draft.contains(r"\cite[Lemma 3.3]{alpha}$ and outside <sup>\[[1](<#^ref-1>)\]</sup>"));
        let escaped = r"<!-- main-tex-b2 --> Cost \$$x+\cite[Lemma 3.3]{alpha}$ and outside \cite{beta}.";
        let (draft, _) = replace_citations(escaped, &BTreeMap::from([("alpha", 2), ("beta", 1)]), &BTreeSet::from(["main-tex-b2"])).unwrap();
        assert!(draft.contains(r"\cite[Lemma 3.3]{alpha}$ and outside <sup>\[[1](<#^ref-1>)\]</sup>"));
        assert!(assemble(&input.replace("\\cite{alpha,beta}", "\\cite[\\textbf{Theorem}]{alpha,beta}"), &tex, &layout).is_err());
        assert!(assemble(&format!("{input}<!-- main-tex-b2 --> $\\cite{{alpha}}$\n"), &tex, &layout).is_err());
        assert!(assemble(&input.replace("}.\n", "}. % Not visible: \\cite{alpha}\n"), &tex, &layout).is_err());
        let mut fragmented = layout.clone();
        fragmented["pages"][0]["blocks"].as_array_mut().unwrap().push(json!({"kind":"reference","text":"Continuation"}));
        assert!(assemble(input, &tex, &fragmented).is_err());
        let mut cross_page = layout.clone();
        cross_page["pages"].as_array_mut().unwrap().push(json!({"blocks":[{"kind":"paragraph","text":"Continuation"}]}));
        assert!(assemble(input, &tex, &cross_page).is_err());
        let mut empty_page = layout.clone();
        empty_page["pages"].as_array_mut().unwrap().push(json!({"blocks":[],"page_visual_required":true}));
        assert!(assemble(input, &tex, &empty_page).is_err());
        layout["named_link_evidence"]["destinations"]["cite.alpha"]["point"] = json!([10,24]);
        assert!(assemble(input, &tex, &layout).is_err());
    }
}
