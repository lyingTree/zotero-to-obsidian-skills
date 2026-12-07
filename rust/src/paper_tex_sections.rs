//! Bind source-local TeX section calls to numbered headings and native PDF destinations.
//! Run before bibliography substitution while source paragraphs still match.
//! Acceptance must resolve qualified heading paths to the same unique heading.
use crate::paper_tex_metadata::{
    centered, native_text_page, paragraph, rect, source_binding, unique, visible_prose, words,
    Native,
};
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::OnceLock,
};

macro_rules! rx {
    ($s:literal) => {{
        static RE: OnceLock<Regex> = OnceLock::new();
        RE.get_or_init(|| Regex::new($s).unwrap())
    }};
}
struct Heading<'a> {
    id: &'a str,
    title: String,
    level: usize,
    num: String,
    dest: String,
    parents: Vec<&'a str>,
    pos: usize,
}

fn headings<'a>(tex: &'a Value, native: &Native) -> Result<Vec<Heading<'a>>> {
    let clean = native
        .lines
        .iter()
        .map(|l| {
            let end = l
                .match_indices('%')
                .find(|(i, _)| !crate::syntax::escaped(l, *i))
                .map_or(l.len(), |(i, _)| i);
            &l[..end]
        })
        .collect::<Vec<_>>()
        .join("\n");
    let (pre, body) = clean
        .split_once(r"\begin{document}")
        .context("Missing TeX document")?;
    ensure!(
        clean.matches(r"\begin{document}").count() == 1
            && clean.matches(r"\end{document}").count() == 1
            && body.trim_end().ends_with(r"\end{document}"),
        "Ambiguous TeX document"
    );
    let standard_pkg = |name: &str| {
        matches!(
            name,
            "amsmath"
                | "amssymb"
                | "amsfonts"
                | "amsthm"
                | "graphicx"
                | "geometry"
                | "blindtext"
                | "tikz"
                | "tikz-cd"
                | "float"
                | "booktabs"
                | "wrapfig"
                | "authblk"
                | "hyperref"
                | "orcidlink"
                | "multirow"
                | "listings"
                | "subcaption"
                | "babel"
                | "titlesec"
                | "xy"
        )
    };
    let mut classes = 0;
    for l in pre.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if l == r"\documentclass{article}" {
            classes += 1;
            continue;
        }
        if let Some(c) =
            rx!(r"^\\usepackage(?:\[([a-zA-Z0-9 ,=.]+)\])?\{([a-zA-Z,-]+)\}$").captures(l)
        {
            let opts = c.get(1).map(|m| m.as_str());
            let pkgs = &c[2];
            ensure!(
                pkgs.split(',').all(standard_pkg)
                    && (opts.is_none()
                        || matches!(
                            (pkgs, opts),
                            ("geometry", _)
                                | ("babel", Some("english"))
                                | ("xy", Some("all,cmtip"))
                        )),
                "Unsupported section package/options"
            );
            continue;
        }
        ensure!(rx!(r"^\\(?:newtheorem\{[A-Za-z]+\}(?:\[[A-Za-z]+\])?\{[A-Za-z ]+\}(?:\[section\])?|theoremstyle\{[A-Za-z]+\}|newcommand\{\\[A-Z]\}\{\\mathbb\{[A-Z]\}\})$").is_match(l),"Unverified TeX numbering preamble");
        ensure!(
            !rx!(r"^\\newtheorem(?:\{(?:section|subsection|subsubsection)\}|\{[A-Za-z]+\}\[(?:section|subsection|subsubsection)\])").is_match(l),
            "Section counter shadowed"
        );
    }
    ensure!(classes == 1, "Unverified TeX article class");
    let local =
        rx!(r"\\renewcommand\{\\arraystretch\}\{[0-9]+(?:\.[0-9]+)?\}").replace_all(body, "");
    ensure!(
        !rx!(r"\\begin\s*\{(?:verbatim\*?|lstlisting|minted|comment|filecontents)\}")
            .is_match(&local),
        "Hidden TeX section scope"
    );
    ensure!(!rx!(r"\\(?:appendix|chapter|part|input|include|subfile|setcounter|addtocounter|stepcounter|refstepcounter|counterwithin|counterwithout|numberwithin|setsecnumdepth|newcounter|newtheorem|titleformat|titlespacing|titleclass|usepackage|RequirePackage|newcommand|renewcommand|providecommand|newenvironment|def|gdef|edef|xdef|let|catcode|csname|makeatletter|ExplSyntaxOn|if[A-Za-z]*|newif|thesection|thesubsection|thesubsubsection|setkeys|directlua|frontmatter|backmatter)\b").is_match(&local),"Nonstandard or hidden TeX numbering");
    let decl = rx!(r"^\\(section|subsection|subsubsection)(\*?)\{([^{}]+)\}$");
    let starts = rx!(r"\\(?:section|subsection|subsubsection)\b");
    let source = body
        .lines()
        .filter(|l| starts.is_match(l))
        .map(str::trim)
        .collect::<Vec<_>>();
    let blocks = tex["blocks"].as_array().context("Missing TeX blocks")?;
    let rows = blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| b["kind"] == "section")
        .collect::<Vec<_>>();
    ensure!(
        rows.len() == source.len(),
        "Extra or missing section declarations"
    );
    let mut counters = [0usize; 3];
    let mut hierarchy = Vec::<&str>::new();
    let mut sections = Vec::new();
    let mut ids = BTreeSet::new();
    for ((pos, b), l) in rows.into_iter().zip(source) {
        native.bind(b)?;
        ensure!(
            b["text"].as_str().is_some_and(|s| s.trim() == l),
            "Section source block mismatch"
        );
        let id = b["id"].as_str().context("Missing section id")?;
        ensure!(ids.insert(id), "Duplicate section ID");
        let c = decl
            .captures(l)
            .context("Unsupported section declaration")?;
        let level = match &c[1] {
            "section" => 0,
            "subsection" => 1,
            _ => 2,
        };
        if &c[2] == "*" {
            hierarchy.truncate(level);
            continue;
        }
        ensure!(hierarchy.len() >= level, "Missing numbered parent");
        hierarchy.truncate(level);
        counters[level] += 1;
        counters[level + 1..].fill(0);
        let num = counters[..=level]
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(".");
        let dest = format!("{}.{num}", &c[1]);
        let title = c[3].trim().to_owned();
        sections.push(Heading {
            id,
            title,
            level,
            num,
            dest,
            parents: hierarchy.clone(),
            pos,
        });
        hierarchy.push(id);
    }
    Ok(sections)
}
/// Preserve title mathematics in Markdown; only this small mathematical grammar has a known PDF projection.
fn printed_title(title: &str) -> Result<String> {
    let pieces = title.split('$').collect::<Vec<_>>();
    ensure!(pieces.len() % 2 == 1, "Unbalanced title math");
    let mut out = String::new();
    for (i, s) in pieces.into_iter().enumerate() {
        if i % 2 == 0 {
            ensure!(
                s.chars()
                    .all(|c| c.is_alphanumeric() || " -,'():".contains(c)),
                "Unsafe heading literal"
            );
            out.push_str(s);
        } else {
            ensure!(
                rx!(r"^[A-Za-z0-9]+(?:[=+<>-][A-Za-z0-9]+)*$").is_match(s),
                "Unsupported heading math"
            );
            for c in s.chars() {
                if "=+<>-".contains(c) {
                    out.push(' ');
                    out.push(c);
                    out.push(' ');
                } else {
                    out.push(c);
                }
            }
        }
    }
    Ok(words(&out))
}
fn clean_block(b: &Value, p: u64) -> bool {
    b["page"].as_u64() == Some(p) && b["garbled"] == false && b["visual_required"] == false
}
fn pdf_heading<'a>(h: &Heading, layout: &'a Value) -> Result<(&'a Value, Value)> {
    let ev = &layout["named_link_evidence"];
    ensure!(
        ev["schema_version"] == 1
            && ev["coordinate_system"] == "unrotated_top_left_pt"
            && ev["unresolved_destinations"]
                .as_array()
                .is_some_and(|a| a.iter().all(|x| x != &h.dest)),
        "Unresolved PDF destination"
    );
    let dest = &ev["destinations"][&h.dest];
    let page = dest["page"]
        .as_u64()
        .filter(|p| *p > 0)
        .context("Missing destination page")?;
    let point = dest["point"]
        .as_array()
        .filter(|a| a.len() == 2)
        .context("Missing destination XYZ")?;
    let x = point[0]
        .as_f64()
        .filter(|n| n.is_finite())
        .context("Invalid destination x")?;
    let y = point[1]
        .as_f64()
        .filter(|n| n.is_finite())
        .context("Invalid destination y")?;
    let pages = layout["pages"].as_array().context("Missing pages")?;
    let p = unique(
        pages.iter().filter(|p| p["page"] == page),
        "PDF destination page",
    )?;
    ensure!(
        native_text_page(p),
        "PDF destination page requires visual or OCR review"
    );
    let blocks = p["blocks"]
        .as_array()
        .context("Missing destination page blocks")?;
    let text = format!("{} {}", h.num, printed_title(&h.title)?);
    let annotations = ev["annotations"]
        .as_array()
        .context("Missing PDF annotations")?;
    let mut candidates = Vec::new();
    for pg in pages
        .iter()
        .filter(|p| p["page"] == page || page.checked_add(1).is_some_and(|n| p["page"] == n))
    {
        let n = pg["page"].as_u64().context("Missing heading page")?;
        let rows = pg["blocks"]
            .as_array()
            .context("Missing heading page blocks")?;
        if rows.iter().any(|b| {
            b["kind"] == "heading"
                && b["text"]
                    .as_str()
                    .is_some_and(|s| matches!(s.trim(), "Contents" | "Table of Contents"))
        }) {
            continue;
        }
        for (i, b) in rows.iter().enumerate().filter(|(_, b)| {
            clean_block(b, n)
                && b["kind"] == "heading"
                && b["text"].as_str().is_some_and(|s| words(s) == text)
        }) {
            ensure!(
                native_text_page(pg),
                "PDF heading page requires visual or OCR review"
            );
            let bbox = rect(&b["bbox"])?;
            if (bbox[0] - x).abs() > 2.0 {
                continue;
            }
            if annotations
                .iter()
                .any(|a| a["page"] == n && rect(&a["bbox"]).is_ok_and(|r| centered(r, bbox)))
            {
                continue;
            }
            let boundary = if n == page {
                if y > bbox[1] + 1. || bbox[1] - y > (bbox[3] - bbox[1]) * 2. {
                    continue;
                }
                let mut between = false;
                for other in &rows[..i] {
                    let r = rect(&other["bbox"])?;
                    if r[1] >= y && r[1] < bbox[1] {
                        between = true;
                    }
                }
                if between {
                    continue;
                }
                Value::Null
            } else {
                if i != 0 {
                    continue;
                }
                let last = blocks.last().context("Empty preceding page")?;
                let end = rect(&last["bbox"])?;
                if !clean_block(last, page)
                    || last["kind"] != "paragraph"
                    || (end[3] - y).abs() > 1.5
                    || (end[0] - x).abs() > 2.
                {
                    continue;
                }
                let mut tail = false;
                for other in blocks.iter().take(blocks.len() - 1) {
                    if rect(&other["bbox"])?[3] > end[3] + 1. {
                        tail = true;
                    }
                }
                if tail {
                    continue;
                }
                last["id"].clone()
            };
            candidates.push((b,json!({"destination":h.dest,"point":point,"destination_page":page,"heading":b["id"],"preceding_page_last_block":boundary})));
        }
    }
    unique(candidates.into_iter(), "body heading at PDF destination")
}
fn plain_call(line: &str, start: usize) -> bool {
    if [
        r"\(", r"\)", r"\[", r"\]", r"\verb", r"\begin", r"\end", "$$",
    ]
    .iter()
    .any(|s| line.contains(s))
    {
        return false;
    }
    let mut depth = 0usize;
    let mut math = false;
    let mut chars = line[..start].chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if chars.peek().is_some_and(|c| !c.is_ascii_alphabetic()) {
                    chars.next();
                }
            }
            '$' => math = !math,
            '{' | '[' if !math => depth += 1,
            '}' | ']' if !math => {
                let Some(n) = depth.checked_sub(1) else {
                    return false;
                };
                depth = n;
            }
            '%' | '<' | '|' | '\x60' => return false,
            _ => {}
        }
    }
    !math && depth == 0 && !line[..start].ends_with(|c: char| c.is_alphanumeric() || c == '\\')
}
fn excerpt(s: &str, right: bool) -> String {
    let word = |c: char| c.is_ascii_alphabetic() || c.is_whitespace() || ".,:()-".contains(c);
    if right {
        s.chars().take_while(|c| word(*c)).take(40).collect()
    } else {
        s.chars()
            .rev()
            .take_while(|c| word(*c))
            .take(40)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }
}
fn pdf_call(site: &str, span: Range<usize>, h: &Heading, layout: &Value) -> Result<Value> {
    let before = excerpt(&site[..span.start], false);
    let after = excerpt(&site[span.end..], true);
    let printed = format!("Section {}", h.num);
    let has_context = |s: &str| {
        s.split_whitespace()
            .filter(|w| w.chars().any(char::is_alphabetic))
            .count()
            >= 3
    };
    ensure!(
        has_context(&before) || has_context(&after),
        "Insufficient source call context"
    );
    let mut matches = Vec::new();
    let ann = layout["named_link_evidence"]["annotations"]
        .as_array()
        .context("Missing source link annotations")?;
    for p in layout["pages"].as_array().context("Missing PDF pages")? {
        let n = p["page"].as_u64().context("Missing PDF source page")?;
        for b in p["blocks"]
            .as_array()
            .context("Missing PDF blocks")?
            .iter()
            .filter(|b| clean_block(b, n) && b["kind"] == "paragraph")
        {
            let content = words(b["text"].as_str().context("Missing PDF source paragraph")?);
            for (offset, _) in content.match_indices(&printed) {
                let left = &content[..offset];
                let right = &content[offset + printed.len()..];
                if left.ends_with(char::is_alphanumeric)
                    || right.starts_with(|c: char| {
                        c.is_alphanumeric()
                            || c == '.' && right.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
                    })
                {
                    continue;
                }
                if !(has_context(&before) && left.ends_with(&before)
                    || has_context(&after) && right.starts_with(&after))
                {
                    continue;
                }
                ensure!(
                    native_text_page(p),
                    "PDF call page requires visual or OCR review"
                );
                let bb = rect(&b["bbox"])?;
                let mut boxes = Vec::new();
                for a in ann
                    .iter()
                    .filter(|a| a["page"] == n && a["destination"] == h.dest)
                {
                    let r = rect(&a["bbox"])?;
                    if centered(r, bb) {
                        boxes.push(r);
                    }
                }
                // Source prose plus link annotation must identify one occurrence, even within a merged PDF block.
                ensure!(
                    content
                        .match_indices(&printed)
                        .filter(
                            |(i, _)| !content[*i + printed.len()..].starts_with(|c: char| c
                                .is_ascii_digit()
                                || c == '.'
                                    && content
                                        .as_bytes()
                                        .get(*i + printed.len() + 1)
                                        .is_some_and(u8::is_ascii_digit))
                        )
                        .count()
                        == 1,
                    "Repeated PDF section call in source block"
                );
                let r = unique(boxes.into_iter(), "source annotation in PDF paragraph")?;
                matches.push(json!({"source_pdf_block":b["id"],"page":n,"annotation_bbox":r}));
            }
        }
    }
    unique(matches.into_iter(), "source PDF call")
}

struct Verified {
    title: String,
    range: Range<usize>,
    evidence: Value,
}
fn heading_span(body: &str, h: &Heading, visible: &[String]) -> Result<Range<usize>> {
    let marker = format!("<!-- {} -->", h.id);
    let i = unique(
        body.match_indices(&marker).map(|(i, _)| i),
        "source heading marker",
    )?;
    let start = body[..i].rfind('\n').map_or(0, |n| n + 1);
    let end = body[i..].find('\n').map_or(body.len(), |n| i + n);
    let prefix = format!("{} ", "#".repeat(h.level + 2));
    let expected = format!("{prefix}{} {marker}", h.title);
    ensure!(
        body[start..end] == expected,
        "Source heading differs from scaffold"
    );
    let line = body[..start].bytes().filter(|&b| b == b'\n').count();
    ensure!(
        visible
            .get(line)
            .is_some_and(|s| s.trim_end() == format!("{prefix}{}", h.title)),
        "Protected source heading"
    );
    Ok(start + prefix.len()..i - 1)
}
pub(crate) fn assemble(
    body: &str,
    tex: &Value,
    layout: &Value,
    native: &str,
    tex_sha: &str,
    pdf_sha: &str,
) -> Result<(String, Value)> {
    source_binding(tex, layout, tex_sha, pdf_sha)?;
    let native = Native::read(tex, native)?;
    let hs = headings(tex, &native)?;
    let visible = visible_prose(body);
    let source_calls = tex["section_calls"]
        .as_array()
        .context("Missing section call inventory")?;
    ensure!(
        tex["label_counts"].is_object(),
        "Missing global label multiplicities"
    );
    let mut ids = BTreeSet::new();
    for c in source_calls {
        ensure!(
            ids.insert(c["id"].as_str().context("Missing call id")?),
            "Duplicate source call ID"
        );
    }
    let mut verified = BTreeMap::new();
    let mut pending = Vec::new();
    let mut edits = Vec::<(Range<usize>, String)>::new();
    for h in &hs {
        let proof = (|| -> Result<Verified> {
            let (_, evidence) = pdf_heading(h, layout)?;
            let range = heading_span(body, h, &visible)?;
            Ok(Verified {
                title: format!("{} {}", h.num, h.title),
                range,
                evidence,
            })
        })();
        match proof {
            Ok(v) => {
                verified.insert(h.id, v);
            }
            Err(e) => pending.push(json!({"heading":h.id,"reason":e.to_string()})),
        }
    }
    let mut calls = Vec::new();
    let mut claimed = BTreeSet::new();
    let blocks = tex["blocks"].as_array().context("Missing TeX blocks")?;
    let mut leaves = BTreeMap::new();
    for h in &hs {
        *leaves.entry(h.title.as_str()).or_insert(0usize) += 1;
    }
    for c in source_calls {
        let result = (|| -> Result<(Range<usize>, String, Value)> {
            let cid = c["id"].as_str().context("Missing call id")?;
            let target = c["target_block"].as_str().context("Missing call target")?;
            let h = unique(hs.iter().filter(|h| h.id == target), "numbered TeX section")?;
            let dest = verified.get(target).context("Unverified section heading")?;
            let label = c["label"].as_str().context("Missing section label")?;
            let declaration = blocks
                .get(h.pos + 1)
                .filter(|b| b["kind"] == "paragraph")
                .context("Missing target label paragraph")?;
            native.bind(declaration)?;
            ensure!(
                rx!(r"^[A-Za-z0-9:_-]+$").is_match(label)
                    && tex["label_counts"][label] == 1
                    && declaration["text"]
                        .as_str()
                        .and_then(|s| s.lines().next())
                        .is_some_and(|s| s.trim() == format!(r"\label{{{label}}}")),
                "Section label not uniquely bound to target"
            );
            let origin = c["origin_block"].as_str().context("Missing origin")?;
            let b = unique(
                blocks.iter().filter(|b| b["id"] == origin),
                "originating TeX block",
            )?;
            native.bind(b)?;
            ensure!(
                b["kind"] == "paragraph" && c["locator"] == b["locator"],
                "Unbound paragraph locator"
            );
            let (p, s) = paragraph(
                body,
                origin,
                b["text"].as_str().context("Missing source paragraph")?,
                &visible,
            )?;
            let command = format!(r"\ref{{{label}}}");
            ensure!(c["command"] == command, "Unsupported section call");
            let needle = format!("Section~{command}");
            let off = unique(
                s.match_indices(&needle).map(|(i, _)| i),
                "source call in paragraph",
            )?;
            ensure!(plain_call(s, off), "Call in protected TeX content");
            let r = off..off + needle.len();
            let witness = pdf_call(s, r.clone(), h, layout)?;
            let path = if leaves[h.title.as_str()] > 1 && !h.parents.is_empty() {
                let mut path = h
                    .parents
                    .iter()
                    .map(|id| {
                        verified
                            .get(id)
                            .map(|v| v.title.as_str())
                            .context("Unverified parent heading")
                    })
                    .collect::<Result<Vec<_>>>()?;
                path.push(&dest.title);
                path.join("#")
            } else {
                dest.title.clone()
            };
            let cover = p.start + r.start..p.start + r.end;
            ensure!(
                claimed.insert((cover.start, cover.end)),
                "Overlapping section call"
            );
            Ok((
                cover,
                format!("[[#{path}|Section {}]]", h.num),
                json!({"id":cid,"origin":origin,"target":target,"path":path,"pdf":witness}),
            ))
        })();
        match result {
            Ok((span, link, proof)) => {
                edits.push((span, link));
                calls.push(proof);
            }
            Err(e) => pending.push(json!({"call":c["id"],"reason":e.to_string()})),
        }
    }
    for v in verified.values() {
        edits.push((v.range.clone(), v.title.clone()));
    }
    edits.sort_by_key(|(r, _)| r.start);
    ensure!(
        edits.windows(2).all(|w| w[0].0.end <= w[1].0.start),
        "Conflicting source edits"
    );
    let mut output = body.to_owned();
    for (r, s) in edits.into_iter().rev() {
        output.replace_range(r, &s);
    }
    let inv = crate::inventory::inspect(&output)?;
    for c in &calls {
        let target = c["path"].as_str().unwrap();
        ensure!(
            inv.headings.get(target) == Some(&1),
            "Final heading is ambiguous"
        );
        let id = c["origin"].as_str().unwrap();
        let marker = format!("<!-- {id} -->");
        let i = unique(
            output.match_indices(&marker).map(|(i, _)| i),
            "final source paragraph",
        )?;
        let begin = output[..i].bytes().filter(|&c| c == b'\n').count() + 1;
        let lines = output[i..].split("\n\n").next().unwrap().lines().count();
        ensure!(
            inv.targets
                .iter()
                .filter(|(kind, path, line)| *kind == "heading"
                    && path == target
                    && (begin..begin + lines).contains(line))
                .count()
                == 1,
            "Final source call is hidden or ambiguous"
        );
    }
    Ok((
        output,
        json!({"tex_sha256":tex_sha,"pdf_sha256":pdf_sha,"calls":calls,"pending":pending,
        "headings":verified.iter().map(|(id,v)|json!({"block_id":id,"title":v.title,"pdf":v.evidence})).collect::<Vec<_>>()}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn target() -> Heading<'static> {
        Heading {
            id: "heading",
            title: "Computing when $N=3$".into(),
            num: "3".into(),
            level: 0,
            dest: "section.3".into(),
            parents: vec![],
            pos: 0,
        }
    }
    fn b(id: &str, p: u64, kind: &str, text: &str, bb: [f64; 4]) -> Value {
        json!({"id":id,"page":p,"kind":kind,"text":text,"bbox":bb,"garbled":false,"visual_required":false})
    }
    fn evidence() -> Value {
        let heading = "3 Computing when N = 3";
        json!({"named_link_evidence":{"schema_version":1,"coordinate_system":"unrotated_top_left_pt",
            "unresolved_destinations":[],"destinations":{"section.3":{"page":11,"point":[72.,771.827]}},
            "annotations":[{"page":3,"destination":"section.3","bbox":[95,152,101,159]}]},
            "pages":[{"page":1,"page_visual_required":false,"ocr_whole_page":false,"blocks":[b("toc",1,"heading","Contents",[72.,70.,150.,81.]),b("toc-title",1,"heading",heading,[72.,82.,250.,92.])]},
                     {"page":3,"page_visual_required":false,"ocr_whole_page":false,"blocks":[b("origin",3,"paragraph","Section 3 gives the formulas for Mayer Betti numbers.",[72.,150.,400.,162.])]},
                     {"page":11,"page_visual_required":false,"ocr_whole_page":false,"blocks":[b("last",11,"paragraph","End of preceding section.",[72.,700.,520.,771.8825])]},
                     {"page":12,"page_visual_required":false,"ocr_whole_page":false,"blocks":[b("real",12,"heading",heading,[72.,73.,350.,87.])]}]})
    }
    #[test]
    fn preceding_page_boundary_requires_last_prose_and_first_real_heading() {
        let h = target();
        let layout = evidence();
        let (hit, proof) = pdf_heading(&h, &layout).unwrap();
        assert_eq!(hit["id"], "real");
        assert_eq!(proof["preceding_page_last_block"], "last");
        for (page, y) in [(1, 80.), (11, 740.)] {
            let mut bad = layout.clone();
            bad["named_link_evidence"]["destinations"]["section.3"] =
                json!({"page":page,"point":[72.,y]});
            assert!(pdf_heading(&h, &bad).is_err());
        }
        let mut bad = layout;
        bad["pages"][3]["blocks"].as_array_mut().unwrap().insert(
            0,
            b(
                "before",
                12,
                "paragraph",
                "Earlier body",
                [72., 50., 250., 64.],
            ),
        );
        assert!(pdf_heading(&h, &bad).is_err());
    }
    #[test]
    fn paragraph_context_and_original_link_both_required() {
        let s = r"Section~\ref{abc} gives the formulas for Mayer Betti numbers.";
        let site = 0..s.find(' ').unwrap();
        let layout = evidence();
        assert_eq!(
            pdf_call(s, site.clone(), &target(), &layout).unwrap()["source_pdf_block"],
            "origin"
        );
        let mut bad = layout.clone();
        bad["named_link_evidence"]["annotations"][0]["page"] = json!(1);
        assert!(pdf_call(s, site.clone(), &target(), &bad).is_err());
        assert!(pdf_call(
            &s.replace("gives the formulas", "changes the graph"),
            site,
            &target(),
            &layout
        )
        .is_err());
        for protected in [
            r"$Section~\ref{abc}$",
            r"\text{Section~\ref{abc}}",
            r"\(Section~\ref{abc}\)",
            r"\verb|Section~\ref{abc}|",
        ] {
            assert!(!plain_call(protected, protected.find("Section").unwrap()));
        }
    }
    #[test]
    fn preserve_math_in_heading_and_qualified_targets() {
        let h = target();
        let body = "## Computing when $N=3$ <!-- heading -->";
        let span = heading_span(body, &h, &visible_prose(body)).unwrap();
        assert_eq!(&body[span], "Computing when $N=3$");
        assert_eq!(printed_title(&h.title).unwrap(), "Computing when N = 3");
        assert!(printed_title(r"$\foo{3}$").is_err());
        let note="## 2 First\n\n### 2.1 Common\n\n## 3 Second\n\n### 3.1 Common\n\n[[#3 Second#3.1 Common|Section 3.1]]";
        let inv = crate::inventory::inspect(note).unwrap();
        assert_eq!(inv.headings.get("3 Second#3.1 Common"), Some(&1));
        assert!(inv
            .targets
            .iter()
            .any(|(_, path, _)| path == "3 Second#3.1 Common"));
    }
    #[test]
    fn seven_source_calls_include_a_continuation_and_two_later_origins() {
        let cases = [
            (
                3,
                "b4",
                "2",
                "background",
                r"Section~\ref{background} recalls Mayer homology, path homology and Mayer path homology.",
            ),
            (
                3,
                "b4",
                "3",
                "computing",
                r"Section~\ref{computing} gives the formulas for Mayer Betti numbers when $N=3$.",
            ),
            (
                3,
                "b4",
                "4",
                "pers",
                r"Section~\ref{pers} establishes functoriality, defines persistent Mayer path homology.",
            ),
            (
                3,
                "b4",
                "5",
                "laplacian",
                r"Section~\ref{laplacian} introduces the Mayer path Laplacian and its persistent version.",
            ),
            (
                3,
                "b5",
                "6",
                "application",
                r"Section~\ref{application} presents the application to cucurbit[7]uril.",
            ),
            (
                11,
                "b12",
                "4",
                "pers",
                r"the non-regular Mayer boundary (Section~\ref{pers}). Consequently, when networks with different numbers of vertices are compared",
            ),
            (
                12,
                "b21",
                "3",
                "computing",
                r"The generators of $\Omega_2^N$ from Section~\ref{computing} are not orthonormal: each square $e$",
            ),
        ];
        let mut paragraphs = BTreeMap::<(u64, &str), String>::new();
        let mut annotations = Vec::new();
        for (page, id, num, label, s) in cases {
            let needle = format!(r"Section~\ref{{{label}}}");
            let p = paragraphs.entry((page, id)).or_default();
            p.push(' ');
            p.push_str(
                &s.replace(&needle, &format!("Section {num}"))
                    .replace("$N=3$", "N = 3"),
            );
            let y = if id == "b5" { 175 } else { 100 };
            annotations.push(
                json!({"page":page,"bbox":[120,y,125,y+6],"destination":format!("section.{num}")}),
            );
        }
        let mut pages = BTreeMap::<u64, Vec<Value>>::new();
        for ((page, id), text) in paragraphs {
            let y = if id == "b5" { 172. } else { 98. };
            pages.entry(page).or_default().push(b(
                id,
                page,
                "paragraph",
                &text,
                [72., y, 500., y + 20.],
            ));
        }
        let l = json!({"pages":pages.into_iter().map(|(page,blocks)|json!({"page":page,"page_visual_required":false,"ocr_whole_page":false,"blocks":blocks})).collect::<Vec<_>>(),
            "named_link_evidence":{"annotations":annotations}});
        for (_, expected, num, label, s) in cases {
            let needle = format!(r"Section~\ref{{{label}}}");
            let at = s.find(&needle).unwrap();
            let mut h = target();
            h.num = num.into();
            h.dest = format!("section.{num}");
            let proof = pdf_call(s, at..at + needle.len(), &h, &l).unwrap();
            assert_eq!(proof["source_pdf_block"], expected);
        }
    }
    #[test]
    fn archive_member_numbering_and_shadowed_counters() {
        let source = r"\documentclass{article}
\begin{document}
\section{A}
\subsection{Same}
\section{B}
\subsection{Same}
\end{document}";
        let run = |src: &str| {
            let native = format!(
                "%% ==== main.tex ====\n{src}\n\n%% ==== references.bib ====\n@misc{{ref}}\n"
            );
            let blocks=src.lines().enumerate().filter(|(_,s)|s.starts_with(r"\section")||s.starts_with(r"\subsection"))
                .map(|(i,s)|json!({"id":format!("s{i}"),"kind":"section","text":s,"locator":{"part":"main.tex","line_start":i+1,"line_end":i+1}})).collect::<Vec<_>>();
            let tex = json!({"native_document":{"sha256":crate::files::digest(native.as_bytes())},"main_file":"main.tex",
                "archive_files":["main.tex","references.bib"],"expanded_inputs":["main.tex"],"blocks":blocks});
            let evidence = Native::read(&tex, &native).unwrap();
            headings(&tex, &evidence)
                .map(|rows| rows.into_iter().map(|r| r.num).collect::<Vec<_>>())
        };
        assert_eq!(run(source).unwrap(), ["1", "1.1", "2", "2.1"]);
        assert!(
            run(&source.replace(r"\section{B}", "\\setcounter{section}{8}\n\\section{B}")).is_err()
        );
    }

    #[test]
    fn assembled_calls_resolve_numbered_parent_paths_and_preserve_heading_math() {
        let origin = r"Section~\ref{left} gives the first detailed estimate. Section~\ref{right} proves the other detailed estimate. Keep Corollary~\ref{other}.";
        let rows = [
            ("origin", "paragraph", origin),
            ("a", "section", r"\section{First}"),
            ("a1", "section", r"\subsection{Details $N=3$}"),
            ("l", "paragraph", r"\label{left}"),
            ("b", "section", r"\section{Second}"),
            ("b1", "section", r"\subsection{Details $N=3$}"),
            ("r", "paragraph", r"\label{right}"),
        ];
        let mut native =
            "%% ==== main.tex ====\n\\documentclass{article}\n\\begin{document}\n".to_owned();
        let mut blocks = Vec::new();
        for (i, (id, kind, s)) in rows.into_iter().enumerate() {
            native.push_str(s);
            native.push('\n');
            blocks.push(json!({"id":id,"kind":kind,"text":s,"locator":{"part":"main.tex","line_start":i+3,"line_end":i+3}}));
        }
        native.push_str("\\end{document}\n");
        let source = "a".repeat(64);
        let pdf = "b".repeat(64);
        let locator = &blocks[0]["locator"];
        let call = |id: &str, target: &str, label: &str| json!({"id":id,"target_block":target,"origin_block":"origin","label":label,"locator":locator,"command":format!(r"\ref{{{label}}}")});
        let tex = json!({"source_file":{"sha256":source},"native_document":{"sha256":crate::files::digest(native.as_bytes())},
            "main_file":"main.tex","archive_files":["main.tex"],"expanded_inputs":["main.tex"],"blocks":blocks,"label_counts":{"left":1,"right":1},
            "section_calls":[call("c1","a1","left"),call("c2","b1","right")]});
        let body=format!("# Paper\n\n<!-- origin --> {origin}\n\n## First <!-- a -->\n\n### Details $N=3$ <!-- a1 -->\n\n## Second <!-- b -->\n\n### Details $N=3$ <!-- b1 -->\n");
        let page = |n: u64, blocks: Vec<Value>| json!({"page":n,"page_visual_required":false,"ocr_whole_page":false,"blocks":blocks});
        let paragraph="Section 1.1 gives the first detailed estimate. Section 2.1 proves the other detailed estimate. Keep Corollary 9.";
        let layout = json!({"source_file":{"sha256":pdf},"pages":[
            page(1,vec![b("contents",1,"heading","Contents",[72.,50.,200.,60.]),b("toc",1,"heading","2.1 Details N = 3",[72.,73.,280.,87.])]),
            page(2,vec![b("origin-pdf",2,"paragraph",paragraph,[72.,20.,500.,45.]),b("a-pdf",2,"heading","1 First",[72.,60.,250.,74.])]),
            page(3,vec![b("a1-pdf",3,"heading","1.1 Details N = 3",[72.,73.,280.,87.]),b("b-pdf",3,"heading","2 Second",[72.,130.,280.,144.])]),
            page(4,vec![b("last",4,"paragraph","Last visible paragraph.",[72.,660.,450.,706.3])]),
            page(5,vec![b("b1-pdf",5,"heading","2.1 Details N = 3",[72.,73.,280.,87.])])],
            "named_link_evidence":{"schema_version":1,"coordinate_system":"unrotated_top_left_pt","unresolved_destinations":[],
            "destinations":{"section.1":{"page":2,"point":[72,56]},"subsection.1.1":{"page":3,"point":[72,68]},
                "section.2":{"page":3,"point":[72,128]},"subsection.2.1":{"page":4,"point":[72,706.8]}},
            "annotations":[{"page":2,"bbox":[100,24,107,33],"destination":"subsection.1.1"},{"page":2,"bbox":[240,24,247,33],"destination":"subsection.2.1"}]}});
        let run = |l: &Value| assemble(&body, &tex, l, &native, &source, &pdf).unwrap();
        let (note, proof) = run(&layout);
        assert_eq!(proof["calls"].as_array().unwrap().len(), 2);
        assert!(proof["pending"].as_array().unwrap().is_empty());
        for (parent, num) in [("1 First", "1.1"), ("2 Second", "2.1")] {
            assert!(note.contains(&format!("[[#{parent}#{num} Details $N=3$|Section {num}]]")));
            assert!(note.contains(&format!("### {num} Details $N=3$")));
        }
        assert!(note.contains(r"Corollary~\ref{other}"));
        assert!(proof["headings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["block_id"] == "b1" && h["pdf"]["preceding_page_last_block"] == "last"));
        for (page_index, flag, count) in [
            (1, "ocr_whole_page", 0),
            (2, "page_visual_required", 0),
            (3, "ocr_whole_page", 1),
            (4, "page_visual_required", 1),
        ] {
            let mut bad = layout.clone();
            bad["pages"][page_index][flag] = json!(true);
            let (note, proof) = run(&bad);
            assert_eq!(proof["calls"].as_array().unwrap().len(), count);
            assert!(note.contains(r"Section~\ref{right}"));
        }
    }
}
