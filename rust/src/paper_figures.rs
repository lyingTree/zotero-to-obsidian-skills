//! Bind a graphic-only TeX float to its complete printed caption and staged crop.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use crate::tex_source::FigureCaption;

fn rows(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .context("missing_figure_evidence")
}

fn unique<T>(mut items: impl Iterator<Item = T>, reason: &'static str) -> Result<T> {
    let value = items.next().context(reason)?;
    ensure!(items.next().is_none(), "{reason}");
    Ok(value)
}

fn prose_spaces(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn valid_sha(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn math_glyphs(math: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = math;
    let mut depth = 0usize;
    while let Some(ch) = rest.chars().next() {
        rest = &rest[ch.len_utf8()..];
        match ch {
            '\\' => {
                let n = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
                if n == 0 {
                    let symbol = rest.chars().next()?;
                    if !matches!(symbol, '{' | '}') {
                        return None;
                    }
                    out.push(symbol);
                    rest = &rest[symbol.len_utf8()..];
                    continue;
                }
                let name = &rest[..n];
                rest = &rest[n..];
                out.push_str(match name {
                    "subset" => "⊂",
                    "subseteq" => "⊆",
                    "geq" | "ge" => "≥",
                    "leq" | "le" => "≤",
                    "to" => "→",
                    "beta" => "β",
                    "lambda" => "λ",
                    "Delta" => "∆",
                    "tilde" if out.is_empty() && rest.starts_with(r"\lambda") => "˜",
                    "mathrm"
                        if rest
                            .strip_prefix('{')
                            .and_then(|s| s.split_once('}'))
                            .is_some_and(|(s, _)| {
                                !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphabetic())
                            }) =>
                    {
                        ""
                    }
                    _ => return None,
                });
            }
            '{' => {
                depth += 1;
            }
            '}' => {
                depth = depth.checked_sub(1)?;
            }
            '_' | '^'
                if rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '{')
                    && !out.is_empty() => {}
            c if c.is_whitespace() => {}
            c if c.is_ascii_alphanumeric() || "+-=.,()".contains(c) => out.push(c),
            _ => return None,
        }
    }
    if depth != 0 || out.is_empty() {
        return None;
    }
    if let Some(accented) = out.strip_prefix('˜') {
        let mut chars = accented.chars();
        out = format!("{}˜{}", chars.next()?, chars.as_str());
    }
    Some(out)
}

// Flattening scripts may interleave their glyphs. Keep the order inside each
// script as well as the exact accented base. The short inputs bound the search.
fn script_order(math: &str, printed: &str) -> bool {
    static SYMBOL: OnceLock<regex::Regex> = OnceLock::new();
    let Some(parts) = SYMBOL.get_or_init(|| regex::Regex::new(
        r"^((?:\\tilde)?(?:\\[A-Za-z]+|[A-Za-z]))_([A-Za-z0-9]|\{[A-Za-z0-9,]+\})\^([A-Za-z0-9]|\{[A-Za-z0-9,]+\})$"
    ).unwrap()).captures(math) else { return false };
    let Some(base) = math_glyphs(&parts[1]) else {
        return false;
    };
    let Some(tail) = printed.strip_prefix(&base) else {
        return false;
    };
    let low = parts[2].trim_matches(['{', '}']).as_bytes();
    let high = parts[3].trim_matches(['{', '}']).as_bytes();
    if low.len() + high.len() != tail.len() || tail.len() > 48 {
        return false;
    }
    let mut allowed = vec![false; high.len() + 1];
    allowed[0] = true;
    for i in 0..=low.len() {
        for j in 0..=high.len() {
            if i + j == 0 {
                continue;
            }
            let c = tail.as_bytes()[i + j - 1];
            allowed[j] = (i > 0 && allowed[j] && low[i - 1] == c)
                || (j > 0 && allowed[j - 1] && high[j - 1] == c);
        }
    }
    allowed[high.len()]
}

fn matches_caption(tex: &str, pdf: &str) -> bool {
    let pdf = prose_spaces(pdf.trim());
    let mut rest = pdf.as_str();
    let mut math = false;
    if pdf.is_empty() {
        return false;
    }
    for part in tex.trim().split('$') {
        if math {
            let Some(glyphs) = math_glyphs(part) else {
                return false;
            };
            let mut end = 0;
            let mut printed = String::new();
            for (at, c) in rest.char_indices() {
                if c.is_whitespace() {
                    continue;
                }
                printed.push(c);
                end = at + c.len_utf8();
                if printed.len() >= glyphs.len() {
                    break;
                }
            }
            if printed != glyphs && !script_order(part, &printed) {
                return false;
            }
            rest = &rest[end..];
        } else {
            let Some(tail) = rest.strip_prefix(&prose_spaces(part)) else {
                return false;
            };
            rest = tail;
        }
        math = !math;
    }
    math && rest.is_empty()
}

fn resolve_caption(tex: &str, labels: &BTreeMap<&str, usize>) -> Option<(String, String)> {
    let mut printed = String::new();
    let mut markdown = String::new();
    let mut math = false;
    for part in tex.split('$') {
        if math {
            math_glyphs(part)?;
            printed.push_str(&format!("${part}$"));
            markdown.push_str(&format!("${part}$"));
        } else {
            let mut prose = part;
            while let Some((prefix, tail)) = prose.split_once(r"Figure~\ref{") {
                if prefix.chars().last().is_some_and(char::is_alphanumeric)
                    || prefix.contains(['\\', '{', '}', '~'])
                {
                    return None;
                }
                let (key, after) = tail.split_once('}')?;
                let number = labels.get(key)?;
                printed.push_str(&format!("{prefix}Figure {number}"));
                markdown.push_str(&crate::render::inline_literal(prefix));
                markdown.push_str(&format!("Figure {number}"));
                prose = after;
            }
            if prose.contains(['\\', '{', '}', '~']) || prose.chars().any(char::is_control) {
                return None;
            }
            printed.push_str(prose);
            markdown.push_str(&crate::render::inline_literal(prose));
        }
        math = !math;
    }
    math.then_some((printed, markdown))
}

type Rect = [f64; 4];
fn rect(value: &Value) -> Option<Rect> {
    let [l, t, r, b] = value.as_array()?.as_slice() else {
        return None;
    };
    let a = [l.as_f64()?, t.as_f64()?, r.as_f64()?, b.as_f64()?];
    (a.iter().all(|v| v.is_finite()) && a[0] < a[2] && a[1] < a[3]).then_some(a)
}
fn inside(a: Rect, b: Rect) -> bool {
    a[0] >= b[0] && a[1] >= b[1] && a[2] <= b[2] && a[3] <= b[3]
}
fn overlaps(a: Rect, b: Rect) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}
fn clean(block: &Value) -> bool {
    block["visual_required"] == false && block["garbled"] == false
}

struct Printed<'a> {
    row: &'a Value,
    page: &'a Value,
    caption: &'a Value,
    index: usize,
    text: String,
    continuations: Vec<&'a str>,
    boxes: Vec<Rect>,
}

fn printed<'a>(row: &'a Value, layout: &'a Value) -> Result<Printed<'a>> {
    let number = row["page"]
        .as_u64()
        .filter(|n| *n > 0)
        .context("missing_page")?;
    let page = unique(
        rows(&layout["pages"])?
            .iter()
            .filter(|p| p["page"] == number),
        "ambiguous_layout_page",
    )?;
    let local = unique(
        rows(&page["figure_candidates"])?.iter().filter(|c| {
            c["block_id"] == row["block_id"] || c["suggested_fig_id"] == row["suggested_fig_id"]
        }),
        "ambiguous_layout_candidate",
    )?;
    ensure!(local == row, "layout_candidate_differs");
    let blocks = rows(&page["blocks"])?;
    let id = row["block_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing_caption_id")?;
    let (index, caption) = unique(
        blocks.iter().enumerate().filter(|(_, b)| b["id"] == id),
        "ambiguous_caption_block",
    )?;
    ensure!(
        caption["kind"] == "caption"
            && caption["page"] == number
            && row["caption_text"] == caption["text"],
        "layout_caption_differs"
    );
    let (ordinal, body) = row["caption_text"]
        .as_str()
        .and_then(|s| s.strip_prefix("Figure "))
        .and_then(|s| s.split_once(':'))
        .context("invalid_printed_label")?;
    ensure!(
        ordinal
            .parse::<usize>()
            .is_ok_and(|n| n > 0 && n.to_string() == ordinal)
            && row["suggested_fig_id"] == format!("fig{ordinal}"),
        "printed_label_differs"
    );
    let bounds = rect(&page["bounds"]).context("missing_page_bounds")?;
    let column = caption["column"]
        .as_i64()
        .filter(|c| (-1..=1).contains(c))
        .context("invalid_caption_column")?;
    let mut last = rect(&caption["bbox"])
        .filter(|a| inside(*a, bounds))
        .context("invalid_caption_bbox")?;
    let mut boxes = vec![last];
    let mut text = body.trim().to_owned();
    let mut continuations = Vec::new();
    for next in &blocks[index + 1..] {
        if next["kind"] != "paragraph" || next["column"].as_i64() != Some(column) {
            break;
        }
        let b = rect(&next["bbox"]).context("invalid_adjacent_bbox")?;
        if (last[0] - b[0]).abs() > 0.75 || !(-0.25..=3.0).contains(&(b[1] - last[3])) {
            break;
        }
        let id = next["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("missing_continuation_id")?;
        ensure!(
            next["page"] == number
                && clean(next)
                && inside(b, bounds)
                && blocks.iter().filter(|block| block["id"] == id).count() == 1,
            "unverified_caption_continuation"
        );
        text.push(' ');
        text.push_str(
            next["text"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("empty_caption_continuation")?,
        );
        continuations.push(id);
        boxes.push(b);
        last = b;
    }
    Ok(Printed {
        row,
        page,
        caption,
        index,
        text,
        continuations,
        boxes,
    })
}

fn page_quality(pdf: &Printed, crop: Rect) -> Result<()> {
    let p = pdf.page;
    let c = &p["classification"];
    let compare = &p["extraction_comparison"];
    ensure!(
        pdf.row["confidence"] == "high"
            && clean(pdf.caption)
            && compare["requires_review"] == false
            && compare["word_order_disagreement"] == false
            && rows(&compare["region_decisions"])?.is_empty()
            && c["structure_uncertain"] == false
            && c["replacement_character_count"] == 0,
        "page_or_caption_requires_review"
    );
    let exception = p["page_visual_required"] == true
        && p["ocr_whole_page"] == true
        && c["ocr_whole_page"] == true
        && c["native_text_uncertain"] == true
        && p["page_visual_reason"] == "mojibake_page(private_use_area_glyph)"
        && c["mojibake_reasons"] == json!(["private_use_area_glyph"]);
    if exception {
        ensure!(
            c["largest_image_page_area_fraction"]
                .as_f64()
                .is_some_and(|v| (0.0..0.85).contains(&v)),
            "missing_or_scan_sized_image_fraction"
        );
        let selected = compare["selected"]
            .as_str()
            .filter(|name| !name.is_empty())
            .context("missing_selected_engine")?;
        let evidence = unique(
            rows(&compare["candidates"])?
                .iter()
                .filter(|entry| entry["engine"] == selected),
            "missing_or_ambiguous_selected_engine",
        )?;
        // The extractor records a truncated native glyph stream as an engine failure.
        ensure!(
            evidence["words"].as_u64().is_some_and(|words| words > 0)
                && evidence.get("truncated").is_none_or(|value| value == false)
                && rows(&compare["failures"])?
                    .iter()
                    .all(|failure| failure["engine"]
                        .as_str()
                        .is_some_and(|engine| !engine.is_empty() && engine != selected)),
            "selected_engine_failed_or_truncated"
        );
    }
    ensure!(
        exception
            || (p["page_visual_required"] == false
                && p["page_visual_reason"].is_null()
                && p["ocr_whole_page"] == false
                && c["ocr_whole_page"] == false
                && c["native_text_uncertain"] == false
                && rows(&c["mojibake_reasons"])?.is_empty()),
        "page_requires_visual_review"
    );
    let intersects = |a| overlaps(crop, a) || pdf.boxes.iter().any(|b| overlaps(*b, a));
    let mut fragments = 0;
    for block in rows(&p["blocks"])? {
        let text = block["text"]
            .as_str()
            .context("missing_layout_block_text")?;
        let pua: Vec<_> = text.chars().filter(|c| matches!(*c,'\u{e000}'..='\u{f8ff}'|'\u{f0000}'..='\u{ffffd}'|'\u{100000}'..='\u{10fffd}')).collect();
        if !pua.is_empty() || block["garbled"] == true {
            ensure!(
                exception
                    && block["garbled"] == true
                    && !pua.is_empty()
                    && pua
                        .iter()
                        .all(|c| matches!(*c,'\u{f8eb}'..='\u{f8ed}'|'\u{f8f6}'..='\u{f8f8}'))
                    && matches!(
                        block["visual_reason"].as_str(),
                        Some("matrix_delimiter_fragment" | "garbled_glyphs")
                    ),
                "unlocalized_page_corruption"
            );
            fragments += 1;
        }
        if !clean(block) {
            ensure!(
                !intersects(rect(&block["bbox"]).context("missing_review_bbox")?),
                "review_intersects_figure"
            );
        }
    }
    let mut page_notices = 0;
    for region in rows(&p["visual_review_regions"])? {
        if region["visual_required"] == false {
            continue;
        }
        ensure!(
            region["visual_required"] == true && region["page"] == p["page"],
            "unknown_review_region"
        );
        if exception
            && region["kind"] == "mojibake_page"
            && region["reason"] == p["page_visual_reason"]
            && region["bbox"] == p["bounds"]
            && region["block_id"]
                .as_str()
                .is_some_and(|s| s.ends_with("-page"))
        {
            page_notices += 1;
            continue;
        }
        ensure!(
            !intersects(rect(&region["bbox"]).context("missing_review_bbox")?),
            "review_intersects_figure"
        );
    }
    ensure!(
        !exception || (fragments > 0 && page_notices == 1),
        "missing_page_exception_evidence"
    );
    Ok(())
}

fn verify_images(
    pdf: &Printed,
    layout: &Value,
    candidates: &[Value],
    graphics: usize,
) -> Result<()> {
    let refs = rows(&pdf.row["matched_image_xrefs"])?;
    ensure!(
        refs.len() == graphics && graphics > 0,
        "figure_graphics_count_differs"
    );
    let mut seen = BTreeSet::new();
    for xref in refs {
        let xref = xref
            .as_u64()
            .filter(|v| *v > 0)
            .context("invalid_pdf_xref")?;
        ensure!(seen.insert(xref), "duplicate_pdf_xref");
        let object = unique(
            rows(&layout["image_objects"])?
                .iter()
                .filter(|v| v["image_xref"] == xref),
            "ambiguous_pdf_image",
        )?;
        ensure!(
            object["page"] == pdf.page["page"] && valid_sha(&object["asset"]["sha256"]),
            "image_on_wrong_page_or_unbound"
        );
        for other in candidates {
            if std::ptr::eq(other, pdf.row) {
                continue;
            }
            ensure!(
                !rows(&other["matched_image_xrefs"])?
                    .iter()
                    .any(|v| *v == xref),
                "image_shared_by_figures"
            );
        }
    }
    Ok(())
}

fn verify_crop<'a>(
    pdf: &Printed,
    receipt: &Value,
    layout: &Value,
    staged: &'a Value,
) -> Result<(&'a Value, Rect)> {
    let label = &pdf.row["suggested_fig_id"];
    let asset = unique(
        rows(staged)?.iter().filter(|a| a["label"] == *label),
        "missing_or_ambiguous_staged_crop",
    )?;
    ensure!(
        asset["priority_visual_review"] == false && asset["page"] == pdf.row["page"],
        "flagged_or_mismatched_staged_crop"
    );
    let mut crops = Vec::new();
    for batch in rows(&receipt["crops"])? {
        for crop in rows(&batch["items"])? {
            if crop["label"] == *label {
                crops.push((batch, crop));
            }
        }
    }
    let (batch, crop) = unique(crops.into_iter(), "missing_or_ambiguous_pdf_crop")?;
    let index = crop["index"].as_u64().context("missing_crop_index")?;
    let items = rows(&batch["items"])?;
    ensure!(
        batch["count"].as_u64() == Some(items.len() as u64)
            && index > 0
            && index <= items.len() as u64
            && items.iter().filter(|c| c["index"] == index).count() == 1
            && rows(&batch["priority_visual_review"])?
                .iter()
                .all(|r| r["index"]
                    .as_u64()
                    .is_some_and(|n| n > 0 && n <= items.len() as u64 && n != index)),
        "crop_priority_or_index_unverified"
    );
    let b = rect(&pdf.row["suggested_bbox"]).context("invalid_crop_bbox")?;
    ensure!(
        inside(b, rect(&pdf.page["bounds"]).context("missing_page_bounds")?)
            && !pdf.boxes.iter().any(|a| overlaps(*a, b))
            && batch["status"] == "ok"
            && valid_sha(&batch["source_file"]["sha256"])
            && batch["source_file"]["sha256"] == layout["source_file"]["sha256"]
            && crop["page"] == pdf.row["page"]
            && crop["requested_bbox"] == pdf.row["suggested_bbox"]
            && crop["rendered_bbox"] == crop["requested_bbox"]
            && valid_sha(&asset["asset"]["sha256"])
            && crop["asset"]["sha256"] == asset["asset"]["sha256"],
        "crop_evidence_differs"
    );
    let path = asset["relative_path"]
        .as_str()
        .context("missing_staged_path")?;
    ensure!(
        path.ends_with(".png")
            && !path.contains(['[', ']', '^', '#', '|', '%', '\r', '\n'])
            && rows(staged)?
                .iter()
                .filter(|a| a["relative_path"] == path)
                .count()
                == 1,
        "ambiguous_crop_path"
    );
    Ok((asset, b))
}

fn panel_rows(pdf: &Printed, figure: &FigureCaption, crop: Rect) -> Result<(Vec<String>, Value)> {
    if figure.panels.is_empty() {
        return Ok((Vec::new(), Value::Null));
    }
    let blocks = rows(&pdf.page["blocks"])?;
    let panel = pdf
        .index
        .checked_sub(1)
        .and_then(|i| blocks.get(i))
        .context("missing_pdf_panel_labels")?;
    let id = panel["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing_panel_block_id")?;
    ensure!(
        panel["kind"] == "paragraph"
            && clean(panel)
            && panel["page"] == pdf.row["page"]
            && panel["column"] == pdf.caption["column"]
            && blocks.iter().filter(|b| b["id"] == id).count() == 1
            && rect(&panel["bbox"]).is_some_and(|b| inside(b, crop)),
        "unbound_pdf_panel_labels"
    );
    let mut expected = Vec::new();
    let mut rendered = Vec::new();
    for (i, caption) in figure.panels.iter().enumerate() {
        let letter = (b'a' + u8::try_from(i)?) as char;
        let (plain, markdown) =
            resolve_caption(caption, &BTreeMap::new()).context("unsupported_panel_caption")?;
        expected.push(format!("({letter}) {plain}"));
        rendered.push(format!("- ({letter}) {markdown}"));
    }
    ensure!(
        panel["text"]
            .as_str()
            .is_some_and(|s| matches_caption(&expected.join(" "), s)),
        "pdf_panel_labels_differ"
    );
    Ok((rendered, json!(id)))
}

fn protected_line(text: &str, index: usize) -> bool {
    let mut delimiter = None;
    for (i, (line, indented_raw)) in crate::inventory::visible_lines(text, false).enumerate() {
        if i == index {
            return delimiter.is_some() || line.trim().is_empty();
        }
        let line = line.trim();
        if let Some(end) = delimiter {
            let indented_bracket_close = end == r"\]" && indented_raw.is_some_and(|raw| raw.trim() == r"\]");
            if line == end || indented_bracket_close || (end == "$$" && crate::validate::math_environment_close(line)) {
                delimiter = None;
            }
        } else if line == "$$" || crate::validate::math_environment_open(line) {
            delimiter = Some("$$");
        } else if line == r"\[" {
            delimiter = Some(r"\]");
        }
    }
    true
}

pub(crate) fn assemble(
    body: &str,
    tex: &Value,
    receipt: &Value,
    staged: &Value,
    layout: &Value,
) -> Result<(String, Value)> {
    let all = rows(&tex["blocks"])?;
    let blocks: Vec<_> = all.iter().filter(|b| b["kind"] == "figure").collect();
    let unchanged = |reason: &str| {
        let pending: Vec<_> = blocks
            .iter()
            .map(|b| json!({"block_id":b["id"],"reason":reason}))
            .collect();
        (body.to_owned(), json!({"placed":[],"pending":pending}))
    };
    if blocks.is_empty() {
        return Ok(unchanged(""));
    }
    if tex["figure_numbering"] != true {
        return Ok(unchanged("unverified_tex_figure_numbering"));
    }
    let Some(captions): Option<Vec<_>> = blocks
        .iter()
        .map(|b| {
            b["text"]
                .as_str()
                .and_then(crate::tex_source::figure_captions)
        })
        .collect()
    else {
        return Ok(unchanged("unsupported_or_competing_tex_float"));
    };
    let mut labels = BTreeMap::new();
    for (index, figure) in captions.iter().enumerate() {
        if let Some(label) = figure.label.as_deref() {
            if tex["label_counts"][label] != 1 || labels.insert(label, index + 1).is_some() {
                return Ok(unchanged("ambiguous_tex_figure_label"));
            }
        }
    }
    let Some(source): Option<Vec<_>> = captions
        .iter()
        .map(|f| resolve_caption(&f.text, &labels))
        .collect()
    else {
        return Ok(unchanged("unsupported_or_competing_tex_caption"));
    };
    let Some(candidates) = receipt["figure_candidates"].as_array() else {
        return Ok(unchanged("missing_pdf_figure_candidates"));
    };
    let pdf_receipts = (|| -> Result<Vec<Printed<'_>>> {
        let mut local: Vec<&Value> = Vec::new();
        for p in rows(&layout["pages"])? {
            local.extend(rows(&p["figure_candidates"])?);
        }
        ensure!(
            local.len() == candidates.len()
                && local
                    .iter()
                    .all(|c| candidates.iter().filter(|item| item == c).count() == 1)
                && candidates.len() == blocks.len(),
            "incomplete_layout_or_tex_figure_inventory"
        );
        candidates.iter().map(|r| printed(r, layout)).collect()
    })();
    let printed = match pdf_receipts {
        Ok(value) => value,
        Err(e) => return Ok(unchanged(&e.to_string())),
    };
    // Resolve the label in a cross-reference only if its target's complete
    // printed caption agrees independently with that numbered PDF float.
    static REFERENCE: OnceLock<regex::Regex> = OnceLock::new();
    let refs = REFERENCE.get_or_init(|| regex::Regex::new(r"Figure~\\ref\{([^{}]+)\}").unwrap());
    let mut output = body.to_owned();
    let mut pending = Vec::new();
    let mut placed = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        let attempt = (|| -> Result<(String, Value)> {
            let (plain, caption) = &source[index];
            let figure = &captions[index];
            let number = index + 1;
            let label = format!("fig{number}");
            let bind = |i: usize| -> Result<&Printed<'_>> {
                let pdf = unique(
                    printed
                        .iter()
                        .filter(|p| matches_caption(&source[i].0, &p.text)),
                    "missing_or_ambiguous_complete_caption",
                )?;
                ensure!(
                    pdf.row["suggested_fig_id"] == format!("fig{}", i + 1)
                        && printed
                            .iter()
                            .filter(|p| p.row["suggested_fig_id"] == pdf.row["suggested_fig_id"])
                            .count()
                            == 1
                        && source
                            .iter()
                            .filter(|(s, _)| matches_caption(s, &pdf.text))
                            .count()
                            == 1,
                    "ambiguous_tex_or_printed_ordinal"
                );
                Ok(pdf)
            };
            let pdf = bind(index)?;
            for m in refs.captures_iter(&figure.text) {
                let target = labels.get(&m[1]).context("unknown_caption_reference")? - 1;
                ensure!(
                    !refs.is_match(&captions[target].text),
                    "recursive_caption_number_proof"
                );
                let target_pdf = bind(target)?;
                let (_, target_crop) = verify_crop(target_pdf, receipt, layout, staged)?;
                verify_images(target_pdf, layout, candidates, captions[target].graphics)?;
                page_quality(target_pdf, target_crop)?;
            }
            let (asset, crop) = verify_crop(pdf, receipt, layout, staged)?;
            verify_images(pdf, layout, candidates, figure.graphics)?;
            page_quality(pdf, crop)?;
            let (panels, panel_block) = panel_rows(pdf, figure, crop)?;
            let path = asset["relative_path"]
                .as_str()
                .context("missing_asset_path")?;
            let anchor = format!("fig-{number}");
            let existing = crate::inventory::inspect(&output)?;
            ensure!(
                !existing
                    .anchors
                    .keys()
                    .any(|key| key.eq_ignore_ascii_case(&anchor))
                    && !existing.resources.iter().any(|(href, _, _)| href == path),
                "existing_figure_placement"
            );
            let id = block["id"]
                .as_str()
                .filter(|s| {
                    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
                .context("invalid_tex_block_id")?;
            let raw = block["text"].as_str().context("missing_tex_figure")?.trim();
            let marker = format!("<!-- {id} (figure) -->");
            let original = format!("{marker}\n{raw}\n\n");
            ensure!(
                all.iter().filter(|b| b["id"] == id).count() == 1
                    && output.matches(&marker).count() == 1
                    && output.matches(&original).count() == 1,
                "figure_scaffold_changed"
            );
            let at = output.find(&original).context("missing_tex_figure")?;
            ensure!(
                (at == 0 || output[..at].ends_with('\n'))
                    && !protected_line(
                        &output,
                        output[..at].bytes().filter(|c| *c == b'\n').count() + 1
                    ),
                "figure_in_protected_context"
            );
            let mut replacement =
                format!("{marker}\n![[{path}]]  \n**Figure {number}: {caption}**\n^{anchor}\n\n");
            if !panels.is_empty() {
                replacement.push_str(&panels.join("\n"));
                replacement.push_str("\n\n");
            }
            let next = output.replacen(&original, &replacement, 1);
            let observed = crate::inventory::inspect(&next)?;
            ensure!(
                observed
                    .anchors
                    .get(&anchor)
                    .and_then(|n| n.checked_sub(2))
                    .is_some_and(|image_line| observed.resources.iter().any(
                        |(href, line, syntax)| *syntax == "wiki"
                            && *line == image_line
                            && path == href
                    ))
                    && observed.counts.get("figures").copied()
                        == existing.counts.get("figures").map(|n| n + 1),
                "figure_placement_not_visible"
            );
            Ok((
                next,
                json!({"block_id":id,"label":label,"asset":asset["asset"],"relative_path":path,"anchor":anchor,
                "page":pdf.row["page"],"pdf_caption_block":pdf.row["block_id"],"pdf_continuations":pdf.continuations,
                "pdf_panel_block":panel_block,"page_visual_reason":pdf.page["page_visual_reason"],"matched_caption":plain}),
            ))
        })();
        match attempt {
            Ok((next, evidence)) => {
                output = next;
                placed.push(evidence);
            }
            Err(e) => pending.push(json!({"block_id":block["id"],"reason":e.to_string()})),
        }
    }
    Ok((output, json!({"placed":placed,"pending":pending})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caption_requires_printed_math_and_prose() {
        for (tex, pdf) in [
            ("$x$", "x"),
            (r"Sequence $G_1\subset G_2$.", "Sequence G1 ⊂ G2."),
            (r"Smallest $\tilde\lambda_n^{N,q}$.", "Smallest λ˜Nn ,q."),
            (r"$\Delta_{n,q}^{N}$", "∆Nn,q"),
        ] {
            assert!(matches_caption(tex, pdf));
        }
        for (tex, pdf) in [
            ("The filtration $G_s$ continues.", "The filtration Gs"),
            ("$x", "x"),
            ("$x$.", "x. etc."),
            (r"$\Delta_{n,q}^{N}$", "∆qN,n"),
            (r"$\beta_n^{N,q}$", "βnq,N"),
        ] {
            assert!(!matches_caption(tex, pdf));
        }
        let labels = BTreeMap::from([("target", 6)]);
        assert_eq!(
            resolve_caption(r"As in Figure~\ref{target}.", &labels)
                .unwrap()
                .0,
            "As in Figure 6."
        );
        assert!(resolve_caption(r"As in Figure~\ref{other}.", &labels).is_none());
        let range = "($s=0.745$-$0.75$) [site] * %%";
        assert_eq!(
            resolve_caption(range, &labels).unwrap(),
            (
                range.to_owned(),
                r"($s=0.745$-$0.75$) \[site\] \* \%\%".to_owned()
            )
        );
        assert_eq!(crate::render::literal("- item"), r"\- item");
    }

    #[test]
    fn localized_matrix_warning_requires_complete_selected_extraction() {
        let caption = json!({"text":"Figure 1: Signal","kind":"caption","bbox":[4,64,49,68],"garbled":false,"visual_required":false});
        let row = json!({"confidence":"high"});
        let matrix = json!({"text":"\u{f8ec}","bbox":[5,76,20,85],"garbled":true,"visual_required":true,"visual_reason":"matrix_delimiter_fragment"});
        let page = json!({
            "page":15, "bounds":[0,0,100,100],"page_visual_required":true,"page_visual_reason":"mojibake_page(private_use_area_glyph)","ocr_whole_page":true,
            "classification":{"structure_uncertain":false,"replacement_character_count":0,"ocr_whole_page":true,
                "native_text_uncertain":true,"mojibake_reasons":["private_use_area_glyph"],"largest_image_page_area_fraction":0.010155608039611269},
            "extraction_comparison":{"selected":"pdfcraft","candidates":[{"engine":"pdfcraft","words":454,"garbled_blocks":10}],
                "failures":[{"engine":"mupdf","attempted":false,"error":"native library missing"}],"requires_review":false,
                "word_order_disagreement":false,"region_decisions":[]},
            "blocks":[caption,matrix],"visual_review_regions":[{"visual_required":true,"kind":"mojibake_page","page":15,
                "reason":"mojibake_page(private_use_area_glyph)","bbox":[0,0,100,100],"block_id":"p15-page"}]
        });
        let quality = |p: &Value| {
            let pdf = Printed {
                row: &row,
                page: p,
                caption: &caption,
                index: 0,
                text: "Signal".into(),
                continuations: Vec::new(),
                boxes: vec![[4., 64., 49., 68.]],
            };
            page_quality(&pdf, [0., 10., 80., 60.])
        };
        assert!(quality(&page).is_ok());
        for (ptr, value) in [
            (
                "/classification/largest_image_page_area_fraction",
                json!(0.85),
            ),
            (
                "/classification/largest_image_page_area_fraction",
                Value::Null,
            ),
            ("/extraction_comparison/selected", json!("other")),
            ("/extraction_comparison/selected", Value::Null),
            ("/extraction_comparison/candidates", json!([])),
            (
                "/extraction_comparison/candidates",
                json!([{"engine":"pdfcraft","words":454,"truncated":true}]),
            ),
            ("/extraction_comparison/failures", Value::Null),
            (
                "/extraction_comparison/failures",
                json!([{"engine":"pdfcraft","error":"truncated or unavailable glyph extraction"}]),
            ),
        ] {
            let mut changed = page.clone();
            *changed.pointer_mut(ptr).unwrap() = value;
            assert!(quality(&changed).is_err(), "{ptr}");
        }
    }

    #[test]
    fn indented_bracket_closers_only_end_open_visible_brackets() {
        let protected_after=|before:&str|{
            let input=format!("{before}\nFigure target");
            protected_line(&input,before.bytes().filter(|c|*c==b'\n').count()+1)
        };
        for indent in ["    ","        ","\t"] {
            assert!(!protected_after(&format!("\\[\n    x\n{indent}\\]\n\\[\n    y\n{indent}\\]")));
            assert!(!protected_after(&format!("{indent}\\[\nplain\n{indent}\\]")));
            assert!(protected_after(&format!("\\[\nx\n{indent}\\\\]")));
            assert!(protected_after(&format!("\\[\nx\n{indent}$$")));
            assert!(protected_after(&format!("$$\nx\n{indent}\\]")));
            assert!(protected_after(&format!("\\[\n<!--\n{indent}\\]\n-->")));
            assert!(protected_after(&format!("\\[\n%%\n{indent}\\]\n%%")));
            assert!(protected_after(&format!("\\[\n\x60\x60\x60text\n{indent}\\]\n\x60\x60\x60")));
            let code=format!("{indent}\\]");
            assert!(crate::inventory::visible(&code,false)[0].trim().is_empty());
        }
    }

    #[test]
    fn outer_caption_with_panels_requires_a_unique_verified_crop() {
        let raw = r"\begin{figure}
\begin{subfigure}{0.3\textwidth}
\includegraphics{x.png}\caption{Small panel}
\end{subfigure}
\caption{Observed signal $G_1$. And details.}
\end{figure}";
        let source = format!("<!-- b3 (figure) -->\n{raw}\n\n");
        let tex = json!({"figure_numbering":true,"label_counts":{},"blocks":[{"kind":"figure","id":"b3","text":raw}]});
        let pdf_sha = "a".repeat(64);
        let crop_sha = "b".repeat(64);
        let c = json!({"page":1,"suggested_fig_id":"fig1","suggested_bbox":[0,10,80,60],"block_id":"p1-b2",
            "matched_image_xrefs":[7],"confidence":"high","caption_text":"Figure 1: Observed signal G1."});
        let page = json!({"page":1,"bounds":[0,0,100,100],"figure_candidates":[c],"page_visual_required":false,"ocr_whole_page":false,
        "classification":{"ocr_whole_page":false,"native_text_uncertain":false,"mojibake_reasons":[],"structure_uncertain":false,"replacement_character_count":0},
        "extraction_comparison":{"requires_review":false,"word_order_disagreement":false,"region_decisions":[]},
        "visual_review_regions":[],"blocks":[
            {"page":1,"id":"p1-b1","kind":"paragraph","column":0,"bbox":[1,51,79,59],"text":"(a) Small panel","garbled":false,"visual_required":false},
            {"page":1,"id":"p1-b2","kind":"caption","column":0,"bbox":[1,61,79,70],"text":c["caption_text"],"garbled":false,"visual_required":false},
            {"page":1,"id":"p1-b3","kind":"paragraph","column":0,"bbox":[1,71,41,80],"text":"And details.","garbled":false,"visual_required":false}
        ]});
        let layout = json!({"pages":[page],"image_objects":[{"page":1,"image_xref":7,"asset":{"sha256":crop_sha}}],"source_file":{"sha256":pdf_sha}});
        let crop = json!({"label":"fig1","index":1,"page":1,"requested_bbox":c["suggested_bbox"],"rendered_bbox":c["suggested_bbox"],"asset":{"sha256":crop_sha}});
        let receipt = json!({"figure_candidates":[c],"crops":[{"status":"ok","source_file":{"sha256":pdf_sha},"count":1,"priority_visual_review":[],"items":[crop]}]});
        let asset = json!([{"label":"fig1","relative_path":"media/fig1.png","page":1,"priority_visual_review":false,"asset":{"sha256":crop_sha}}]);
        let (output, report) = assemble(&source, &tex, &receipt, &asset, &layout).unwrap();
        assert!(output.contains("![[media/fig1.png]]") && output.contains("- (a) Small panel"));
        assert_eq!(report["placed"][0]["pdf_continuations"], json!(["p1-b3"]));
        let prior = "<!-- main-tex-b20 (equation) -->\n\\[\n        \\begin{array}{ccc}\n        A & \\unknown & B \\\\\n        \\end{array}\n        \\]\n\n<!-- main-tex-b86 (equation) -->\n\\[\n    T:\\K\\to\\K,\n    \\]\n\n";
        let (with_prior, with_report) = assemble(&format!("{prior}{source}"), &tex, &receipt, &asset, &layout).unwrap();
        assert_eq!(with_prior,format!("{prior}{output}"));
        assert_eq!(with_report["placed"],report["placed"]);
        let mut left = layout.clone();
        for block in left["pages"][0]["blocks"].as_array_mut().unwrap() {
            block["column"] = json!(-1);
        }
        assert_eq!(
            assemble(&source, &tex, &receipt, &asset, &left).unwrap().0,
            output
        );
        left["pages"][0]["blocks"][2]["column"] = json!(1);
        assert_eq!(
            assemble(&source, &tex, &receipt, &asset, &left).unwrap().0,
            source
        );
        for invalid in [-2, 2] {
            left["pages"][0]["blocks"][1]["column"] = json!(invalid);
            assert!(printed(&c, &left).is_err());
        }

        // A self-referencing panel can look correct in the PDF even though
        // only the outer caption has a checked number.
        let referring = raw
            .replace("Small panel", r"Figure~\ref{self}")
            .replace(r"\end{figure}", r"\label{self}\end{figure}");
        let mut self_tex = tex.clone();
        self_tex["label_counts"] = json!({"self":1});
        self_tex["blocks"][0]["text"] = json!(referring);
        let mut self_pdf = layout.clone();
        self_pdf["pages"][0]["blocks"][0]["text"] = json!("(a) Figure 1");
        let original = source.replace(raw, &referring);
        let (kept, review) = assemble(&original, &self_tex, &receipt, &asset, &self_pdf).unwrap();
        assert_eq!(kept, original);
        assert_eq!(review["pending"][0]["reason"], "unsupported_panel_caption");
        let unknown = referring.replace(r"\ref{self}", r"\ref{unverified}");
        self_tex["blocks"][0]["text"] = json!(unknown);
        let original = source.replace(raw, &unknown);
        let (kept, review) = assemble(&original, &self_tex, &receipt, &asset, &self_pdf).unwrap();
        assert_eq!(kept, original);
        assert_eq!(review["pending"][0]["reason"], "unsupported_panel_caption");
        for (ptr, value) in [
            ("/pages/0/blocks/0/text", json!("(b) Small panel")),
            ("/pages/0/blocks/2/text", json!("Other details.")),
            ("/pages/0/blocks/2/column", json!(1)),
            ("/pages/0/blocks/2/bbox", json!([1, 77, 40, 85])),
            (
                "/pages/0/figure_candidates/0/matched_image_xrefs",
                json!([7, 7]),
            ),
            ("/pages/0/ocr_whole_page", json!(true)),
            ("/image_objects/0/page", json!(3)),
        ] {
            let mut bad = layout.clone();
            *bad.pointer_mut(ptr).unwrap() = value;
            assert_eq!(
                assemble(&source, &tex, &receipt, &asset, &bad).unwrap().0,
                source
            );
        }
        for (ptr, value) in [
            ("/crops/0/priority_visual_review", json!([{"index":1}])),
            ("/crops/0/items/0/asset/sha256", json!("other")),
            ("/crops/0/items/0/requested_bbox", json!([1, 2, 3, 4])),
        ] {
            let mut bad = receipt.clone();
            *bad.pointer_mut(ptr).unwrap() = value;
            assert_eq!(
                assemble(&source, &tex, &bad, &asset, &layout).unwrap().0,
                source
            );
        }
        assert_eq!(
            assemble(&source, &tex, &Value::Null, &Value::Null, &layout)
                .unwrap()
                .0,
            source
        );
        for protected in [
            format!("\x60\x60\x60md\n{source}\x60\x60\x60\n"),
            format!("$$\n{source}$$\n"),
        ] {
            assert_eq!(
                assemble(&protected, &tex, &receipt, &asset, &layout)
                    .unwrap()
                    .0,
                protected
            );
        }
        let extra = raw.replace(
            r"\end{subfigure}",
            r"\includegraphics{second.png}\end{subfigure}",
        );
        assert!(crate::tex_source::figure_captions(&extra).is_none());
    }
}
