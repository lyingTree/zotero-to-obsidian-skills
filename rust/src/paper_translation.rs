//! Source-bound translation of subtitles and prose with immutable inline spans.
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{cmp::Reverse, collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}, sync::OnceLock};

use crate::{check_ledger, files, inventory, pipeline, properties, syntax, validate, vault_publish};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema_version: u64,
    source_publication: Value,
    work_dir: PathBuf,
    response: Option<Value>,
    batch_bytes: Option<usize>,
    responses: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Translation {
    slot_id: usize,
    source_sha256: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    source_sha256: String,
    batch_id: Option<String>,
    translations: Vec<Translation>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum BatchRow {
    Slot { slot_id: usize, text: String },
}

struct Slot<'a> {
    line: usize,
    start: usize,
    end: usize,
    text: &'a str,
    request_text: String,
    tokens: Vec<&'a str>,
    kind: SlotKind<'a>,
}

#[derive(Clone, Copy)]
enum SlotKind<'a> {
    Subtitle(&'a str),
    Heading,
    Prose,
    StandardHeading(&'static str),
    Keyword(usize),
    TableText(usize, usize),
}

impl SlotKind<'_> {
    fn name(self) -> &'static str {
        match self {
            Self::Subtitle(_) => "subtitle",
            Self::Heading | Self::StandardHeading(_) => "heading",
            Self::Prose => "prose",
            Self::Keyword(_) => "keyword",
            Self::TableText(_, _) => "table_text",
        }
    }
}

impl Slot<'_> {
    fn requires_translation(&self) -> bool {
        !matches!(self.kind, SlotKind::StandardHeading(_))
    }
}

const TOKEN: &str = "{{z2o-inline:";

fn token(number: usize) -> String {
    format!("{TOKEN}{number}}}}}")
}

fn protected_heading(title: &str) -> bool {
    let title = title[section_number_prefix(title).len()..].trim()
        .trim_end_matches([':', '：']).trim_end();
    crate::validate::bibliography_heading(title) || [
        "author", "authors", "affiliation", "affiliations", "author affiliations",
        "authors and affiliations", "correspondence", "corresponding author",
        "article information", "作者", "作者及单位", "作者单位", "单位", "通讯作者"
    ].iter().any(|name| title.eq_ignore_ascii_case(name))
}

fn section_number_prefix(title: &str) -> &str {
    static EXTRA: OnceLock<Regex> = OnceLock::new();
    let prefix = validate::heading_number_prefix(title);
    if !prefix.is_empty() {
        return prefix;
    }
    EXTRA.get_or_init(|| Regex::new(concat!(
        r"^(?:Appendix[ \t]+[A-Z](?:\.[0-9]+)*[.、:：]?|[A-Z][0-9]+(?:\.[0-9]+)*[.、:：]?|",
        r"[A-Z](?:\.[0-9]+)+[.、:：]?|[A-Z][.、:：]|[IVXLCDM]+[.、:：]?)[ \t]+",
    )).unwrap()).find(title).map_or("", |matched| matched.as_str())
}

fn standard_heading(depth: usize, title: &str) -> Option<&'static str> {
    let name = title[section_number_prefix(title).len()..].trim_end_matches([':', '：']).trim_end();
    if depth == 2 && name.eq_ignore_ascii_case("abstract") {
        Some("摘要")
    } else if validate::bibliography_heading(name) && name != "参考文献" {
        Some("参考文献")
    } else {
        None
    }
}

fn source_marker_id(id: &str) -> bool {
    let positive = |number: &str| number.bytes().all(|byte| byte.is_ascii_digit())
        && number.parse::<usize>().is_ok_and(|n| n > 0);
    let tex = id.rsplit_once("-tex-b").filter(|(_, block)| positive(block)).map(|(part, _)| part);
    let pdf = id.rsplit_once("-b").filter(|(_, block)| positive(block)).and_then(|(page_id, _)| {
        page_id.rsplit_once("-p").filter(|(_, page)| positive(page)).map(|(part, _)| part)
    });
    tex.or(pdf).is_some_and(|part| part.starts_with(|c: char| c.is_ascii_alphabetic())
        && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
}

fn prose_between_source_markers(text: &str) -> &str {
    let prose = text.strip_prefix("<!-- ").and_then(|tail| tail.split_once(" --> "))
        .filter(|(id, _)| source_marker_id(id)).map_or(text, |(_, prose)| prose.trim_start());
    prose.strip_suffix(" -->").and_then(|head| head.rsplit_once(" <!-- "))
        .filter(|(_, id)| source_marker_id(id)).map_or(prose, |(prose, _)| prose.trim_end())
}

fn foreign_clause(text: &str) -> bool {
    static CLAUSE: OnceLock<Regex> = OnceLock::new();
    CLAUSE.get_or_init(|| Regex::new(r"(?:[A-Za-z]+[ \t]+){3}[A-Za-z]+").unwrap()).is_match(text)
}

fn needs_prose(text: &str) -> bool {
    text.chars().any(char::is_alphabetic)
        && (vault_publish::needs_chinese_translation(text) || foreign_clause(text))
}

fn plain_chars(text: &str) -> bool {
    !text.chars().any(|c| c.is_control() && c != '\t')
        && !text.chars().any(|c| "[]{}<>|\\$`*_^~#!".contains(c))
        && !text.contains("%%") && !text.contains("==")
        && !text.contains("://") && !text.contains('@')
}

fn number_regex() -> Result<Regex> {
    Ok(Regex::new(concat!(
        r"[-+−]?(?:\p{N}+(?:[.,'’ \x{00A0}\x{202F}\x{066B}\x{066C}]\p{N}+)*|\.\p{N}+)",
        r"(?:[eE][-+−]?\p{N}+)?(?:[ \x{00A0}\x{202F}]*[%％])?",
    ))?)
}

fn local_wiki_links(text: &str) -> impl Iterator<Item = (regex::Match<'_>, regex::Match<'_>)> {
    static WIKI: OnceLock<Regex> = OnceLock::new();
    WIKI.get_or_init(|| Regex::new(r"\[\[#([^\[\]\r\n|]+)(?:\|[^\[\]\r\n]*)?\]\]").unwrap())
        .captures_iter(text).filter_map(move |captures| {
            let link = captures.get(0)?;
            (!syntax::escaped(text, link.start()) && !text[..link.start()].ends_with('!'))
                .then_some((link, captures.get(1)?))
        })
}

struct Inline<'a> {
    request_text: String,
    tokens: Vec<&'a str>,
    needs_translation: bool,
}

fn protect_inline<'a>(
    text: &'a str, math: &fancy_regex::Regex, numbers: &Regex, allow_links: bool,
) -> Result<Option<Inline<'a>>> {
    if text.contains(TOKEN) || text.contains("%%") || text.starts_with(['-', '+', ':', '>']) {
        return Ok(None);
    }
    let links = crate::syntax::scan_links(text);
    if links.iter().any(|link| link.image || !allow_links || text[link.start..link.end].contains("![")) {
        return Ok(None);
    }
    let mut spans = links.into_iter().map(|link| (link.start, link.end)).collect::<Vec<_>>();
    let urls = crate::source_urls::translation_url_spans(text);
    if !allow_links && !urls.is_empty() { return Ok(None); }
    spans.extend(urls);
    if allow_links {
        // Exact spelling emitted by render::citation and paper_references::assemble.
        static CITATION: OnceLock<Regex> = OnceLock::new();
        static REFERENCE: OnceLock<Regex> = OnceLock::new();
        let citation = CITATION.get_or_init(|| Regex::new(concat!(
            r"<sup>\\\[(?:\[[1-9][0-9]*\]\(<#\^ref-[1-9][0-9]*>\))",
            r"(?:[,-]\[[1-9][0-9]*\]\(<#\^ref-[1-9][0-9]*>\))*",
            r"(?:, [\p{L}\p{N} .,:;()\x{00a0}\-]+)?\\\]</sup>"
        )).unwrap());
        let reference = REFERENCE.get_or_init(|| Regex::new(r"\[([0-9]+)\]\(<#\^ref-([0-9]+)>\)").unwrap());
        spans.extend(citation.find_iter(text).filter(|m| !syntax::escaped(text, m.start())
            && reference.captures_iter(m.as_str()).all(|c| c[1] == c[2])).map(|m| (m.start(),m.end())));
    }
    for (link, _) in local_wiki_links(text) {
        if !allow_links {
            return Ok(None);
        }
        spans.push((link.start(), link.end()));
    }
    for formula in math.find_iter(text) {
        let formula = formula?;
        spans.push((formula.start(), formula.end()));
    }
    // A bare inline template marker is source data, like a formula or link.
    static TEMPLATE: OnceLock<Regex> = OnceLock::new();
    let template = TEMPLATE.get_or_init(|| Regex::new(r"\{\{[A-Za-z_][A-Za-z0-9_.-]*\}\}").unwrap());
    spans.extend(template.find_iter(text).filter(|marker| {
        !syntax::escaped(text, marker.start()) && !text[..marker.start()].ends_with('{')
            && !text[marker.end()..].starts_with('}')
    }).map(|marker| (marker.start(), marker.end())));
    static UNIT: OnceLock<Regex> = OnceLock::new();
    let unit = UNIT.get_or_init(|| Regex::new(concat!(
        r"^[ \t\x{00a0}]*(?:km|cm|mm|ms|kg|mg|hPa|kPa|Pa|Hz|K|m|s|g)",
        r"(?:[−⁻-][0-9¹²³⁰⁴⁵⁶⁷⁸⁹]+)?"
    )).unwrap());
    for number in numbers.find_iter(text) {
        let suffix = &text[number.end()..];
        let end = unit.find(suffix).filter(|m| !suffix[m.end()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c=='_'))
            .map_or(number.end(), |m| number.end() + m.end());
        spans.push((number.start(), end));
    }
    // Protect a printed comparison only with its numeric right operand. A tag
    // delimiter must never become admissible plain prose during restoration.
    static COMPARISON: OnceLock<Regex> = OnceLock::new();
    let comparison = COMPARISON.get_or_init(|| Regex::new(
        r"(?:[A-Za-z]+,[A-Za-z]+[ \t]+)?(?:<=|>=|<|>|≤|≥)[ \t]+"
    ).unwrap());
    for m in comparison.find_iter(text) {
        if text[..m.start()].ends_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '/'|'<'|'>'|'-'|'=')) { continue; }
        if let Some((_, end)) = spans.iter().find(|&&(start, _)| start == m.end()
            && text[start..].starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+'|'−'|'-'))) {
            spans.push((m.start(), *end));
        }
    }
    spans.sort_unstable_by_key(|&(start, end)| (start, Reverse(end)));

    let mut result = String::new();
    let mut tokens = Vec::new();
    let mut cursor = 0;
    let mut previous_start = 0;
    let mut plain = String::new();
    for (start, end) in spans {
        if start < cursor {
            if start >= previous_start && end <= cursor {
                continue;
            }
            return Ok(None);
        }
        let prose = &text[cursor..start];
        if !plain_chars(prose) {
            return Ok(None);
        }
        plain.push_str(prose);
        result.push_str(prose);
        tokens.push(&text[start..end]);
        result.push_str(&token(tokens.len()));
        previous_start = start;
        cursor = end;
    }
    let tail = &text[cursor..];
    plain.push_str(tail);
    result.push_str(tail);
    Ok(plain_chars(tail).then(|| Inline {
        request_text: result, tokens, needs_translation: needs_prose(&plain),
    }))
}

#[cfg(test)]
fn translation_slots(source: &str) -> Result<Vec<Slot<'_>>> {
    translation_slots_with_pending(source, &mut Vec::new())
}

fn translation_slots_with_pending<'a>(source: &'a str, pending: &mut Vec<usize>) -> Result<Vec<Slot<'a>>> {
    let canonical = source.replace("\r\n", "\n");
    ensure!(!canonical.contains('\r'), "Translation source contains a lone carriage return");
    let visible = crate::inventory::visible(&canonical, false);
    let inventory = crate::inventory::inspect(&canonical)?;
    let mut formulas = inventory.events.iter().flat_map(|(end, events)| {
        events.iter().filter_map(move |(kind, start)| (*kind == "formula").then_some((*start, *end)))
    }).collect::<Vec<_>>();
    formulas.sort_unstable();
    let mut formulas = formulas.into_iter().peekable();
    let mut start = 0;
    let mut in_body = false;
    let mut seen_h1 = false;
    let mut protected_section = None;
    let mut slots = Vec::new();
    let math = crate::translation_math::inline_regex()?;
    let numbers = number_regex()?;
    let list_marker = Regex::new(r"^(?:[0-9]{1,9}[.)]|[-+*])[ \t]+")?;
    let footer = source.lines().enumerate().filter(|(_, line)| !line.trim().is_empty()).last()
        .filter(|(_, line)| line.contains("zotero://") && vault_publish::verify_zotero_footer(source, false, false).is_ok())
        .map(|(index, _)| index);
    for (index, line) in source.split_inclusive('\n').enumerate() {
        let offset = start;
        start += line.len();
        let number = index + 1;
        if Some(index) == footer { continue; }
        while formulas.peek().is_some_and(|(_, end)| *end < number) { formulas.next(); }
        if formulas.peek().is_some_and(|(start, end)| (*start..=*end).contains(&number)) { continue; }
        let masked = visible.get(index).context("Missing visible source line")?;
        if let Some((depth, heading)) = crate::validate::heading(masked) {
            if depth == 1 {
                ensure!(!seen_h1, "Paper must have exactly one H1 title");
                seen_h1 = true;
                let original_line = line.trim_end_matches(['\r', '\n']);
                let already_has_subtitle = visible.get(index + 1).is_some_and(|next| vault_publish::has_han(next))
                    && vault_publish::verify_translation_title(&canonical, &canonical).is_ok();
                if !already_has_subtitle && (vault_publish::needs_chinese_translation(heading) || needs_prose(heading)) {
                    // The original H1 is immutable. A mixed title which the
                    // publication contract treats as Chinese cannot receive
                    // a subtitle mechanically.
                    if !vault_publish::needs_chinese_translation(heading) { pending.push(number); continue; }
                    if masked != original_line { pending.push(number); continue; }
                    let (_, text) = crate::validate::heading(original_line).context("Missing original H1")?;
                    match protect_inline(text, &math, &numbers, false)? {
                        Some(Inline {request_text, tokens, needs_translation:true}) => {
                            let insertion = offset + original_line.len();
                            let separator = if line.ends_with("\r\n") { "\r\n" } else { "\n" };
                            slots.push(Slot { line:number, start:insertion, end:insertion,
                                text, request_text, tokens, kind:SlotKind::Subtitle(separator) });
                        }
                        _ => pending.push(number),
                    }
                }
            } else {
                in_body = true;
                if protected_section.is_some_and(|level| depth <= level) {
                    protected_section = None;
                }
                let within_protected = protected_section.is_some();
                if protected_section.is_none() && protected_heading(heading) { protected_section = Some(depth); }
                if within_protected { continue; }
                let original_line = line.trim_end_matches(['\r', '\n']);
                let prefix = section_number_prefix(heading);
                let masked_at = heading.as_ptr() as usize - masked.as_ptr() as usize + prefix.len();
                let visible_title = &heading[prefix.len()..];
                let original_offsets = syntax::Offsets::new(original_line);
                let masked_offsets = syntax::Offsets::new(masked);
                let at = original_offsets.remap(&masked_offsets, masked_at);
                let end = original_offsets.remap(&masked_offsets, masked_at + visible_title.len());
                let text = &original_line[at..end];
                // The title itself must be intact. Leave any trailing source
                // comment or closing heading markers outside the edit.
                if text == visible_title {
                    if let Some(translation) = standard_heading(depth, heading) {
                        slots.push(Slot { line:number, start:offset + at, end:offset + at + text.len(),
                            text, request_text:String::new(), tokens:Vec::new(), kind:SlotKind::StandardHeading(translation) });
                    } else if protected_section.is_none() {
                        match protect_inline(text, &math, &numbers, false)? {
                            Some(Inline {request_text, tokens, needs_translation: true}) => {
                                slots.push(Slot { line:number, start:offset + at, end:offset + at + text.len(),
                                    text, request_text, tokens, kind:SlotKind::Heading });
                            }
                            None if needs_prose(text) => pending.push(number),
                            _ => {}
                        }
                    }
                } else if protected_section.is_none() && needs_prose(visible_title) {
                    pending.push(number);
                }
            }
            continue;
        }
        let source_text = prose_between_source_markers(line.trim());
        // Unsupported structures stay untouched and require further assembly.
        let setext = visible.get(index + 1).is_some_and(|next| {
            let next = next.trim();
            !next.is_empty() && (next.bytes().all(|c| c == b'=') || next.bytes().all(|c| c == b'-'))
        });
        if in_body && protected_section.is_none() {
            let text = list_marker.find(source_text).map_or(source_text, |prefix| &source_text[prefix.end()..]);
            let text = text.strip_prefix("**").and_then(|body| body.strip_suffix("**"))
                .filter(|caption| caption.starts_with("Figure ")).unwrap_or(text);
            let inline = if masked.trim() == source_text && !setext {
                protect_inline(text, &math, &numbers, true)?
            } else { None };
            let visible_text = masked.trim();
            match inline {
                Some(Inline { request_text, tokens, needs_translation: true }) => {
                    let begin = text.as_ptr() as usize - line.as_ptr() as usize;
                    slots.push(Slot { line:number, start:offset + begin, end:offset + begin + text.len(),
                        text, request_text, tokens, kind:SlotKind::Prose });
                }
                None if !standalone_object(text) && needs_prose(visible_text) => pending.push(number),
                _ => {}
            }
        }
    }
    ensure!(seen_h1, "Paper requires an original H1 title");
    Ok(slots)
}

fn standalone_object(text: &str) -> bool {
    if validate::whole_anchor(text).is_some() { return true; }
    let text = text.rsplit_once([' ','\t']).filter(|(_, tail)| validate::whole_anchor(tail).is_some())
        .map_or(text, |(embed, _)| embed.trim_end());
    static OBJECT: OnceLock<Regex> = OnceLock::new();
    OBJECT.get_or_init(|| Regex::new(r"^!\[\[[^\[\]\r\n]+\]\]$").unwrap()).is_match(text)
        || syntax::scan_links(text).iter().any(|link| link.image && link.start == 0 && link.end == text.len())
}

fn bound_response_bytes(work: &Path, binding: &Value, max_bytes: u64) -> Result<Vec<u8>> {
    let original = crate::path(&binding["path"])?;
    let file = files::canonical(&original)?;
    ensure!(file.starts_with(work), "Translation response must belong to the paper workspace");
    ensure!(std::fs::metadata(&file)?.len() <= max_bytes, "Translation response exceeds size budget");
    let (bytes, actual) = files::read_bound(&file)?;
    ensure!(bytes.len() as u64 <= max_bytes, "Translation response exceeds size budget");
    ensure!(actual["sha256"] == binding["sha256"], "Translation response SHA-256 mismatch");
    Ok(bytes)
}

fn decode_response(bytes: &[u8], source_sha: &str) -> Result<Response> {
    let response: Response = serde_json::from_slice(bytes)?;
    ensure!(response.source_sha256 == source_sha, "Translation response belongs to a different source snapshot");
    Ok(response)
}

fn restore_inline(slot: &Slot<'_>, text: &str) -> Option<String> {
    let mut remaining = text;
    let mut restored = String::new();
    let mut has_han = false;
    let mut valid_prose = |prose: &str| {
        has_han |= vault_publish::has_han(prose);
        plain_chars(prose) && !prose.chars().any(char::is_numeric)
            && !copied_prose(slot, prose)
    };
    for (index, value) in slot.tokens.iter().enumerate() {
        let (prose, tail) = remaining.split_once(&token(index + 1))?;
        if !valid_prose(prose) {
            return None;
        }
        restored.push_str(prose);
        restored.push_str(value);
        remaining = tail;
    }
    if !valid_prose(remaining) || !has_han {
        return None;
    }
    restored.push_str(remaining);
    Some(restored)
}

fn copied_prose(slot: &Slot<'_>, prose: &str) -> bool {
    static WORDS: OnceLock<Regex> = OnceLock::new();
    let words = WORDS.get_or_init(|| Regex::new(r"[A-Za-z]+(?:[ \t]+[A-Za-z]+)*").unwrap());
    words.find_iter(prose).any(|m| {
        let run = m.as_str();
        (foreign_clause(run) || run.split_whitespace().count() >= 2
            && slot.request_text.trim_matches(|c:char| !c.is_alphabetic()).eq_ignore_ascii_case(run))
            && slot.request_text.to_ascii_lowercase().contains(&run.to_ascii_lowercase())
    })
}

fn heading_targets(lines: &[String]) -> syntax::HeadingTargets {
    let mut targets = syntax::HeadingTargets::default();
    for (depth, title) in lines.iter().filter_map(|line| validate::heading(line)) {
        targets.push(depth, title);
    }
    targets
}

fn section_replacement<'a>(source: &syntax::HeadingTargets, original: &str, translated: &'a syntax::HeadingTargets) -> Result<Option<&'a str>> {
    let id = source.resolve(original).with_context(|| format!("Unresolved source section target {original}"))?;
    if translated.resolve(original) == Some(id) {
        return Ok(None);
    }
    let (_, title, path) = &translated.headings[id];
    [title, path].into_iter().find(|name| translated.resolve(name) == Some(id))
        .map(|name| Some(name.as_str())).with_context(|| format!("Ambiguous translated section target for {original}"))
}

fn retarget_sections(source: &str, draft: &str) -> Result<String> {
    let original = heading_targets(&inventory::visible(&source.replace("\r\n", "\n"), false));
    let visible = inventory::visible(&draft.replace("\r\n", "\n"), false);
    let translated = heading_targets(&visible);
    ensure!(original.headings.iter().map(|row| row.0).eq(translated.headings.iter().map(|row| row.0)),
        "Translation changed section hierarchy");
    let inventory = inventory::inspect(draft)?;
    let mut targets_by_line = BTreeMap::<usize, Vec<&str>>::new();
    for (kind, target, number) in &inventory.targets {
        if *kind == "heading" {
            targets_by_line.entry(*number).or_default().push(target);
        }
    }
    let mut output = String::with_capacity(draft.len());
    for (index, line) in draft.split_inclusive('\n').enumerate() {
        let Some(expected) = targets_by_line.get(&(index + 1)) else {
            output.push_str(line);
            continue;
        };
        let safe = validate::mask_delimited(&visible[index], '$');
        let raw_offsets = syntax::Offsets::new(line);
        let safe_offsets = syntax::Offsets::new(&safe);
        let active = |at| safe.as_bytes().get(safe_offsets.remap(&raw_offsets, at)) == line.as_bytes().get(at);
        let body = line.trim_end_matches(['\r','\n']);
        let links = syntax::scan_links(body);
        let mut edits = Vec::new();
        let mut found = Vec::new();
        for link in links.iter().filter(|link| !link.image && active(link.start)) {
            let Some(raw) = link.href.strip_prefix('#') else { continue };
            let name = percent_encoding::percent_decode_str(raw).decode_utf8()?;
            if name.starts_with('^') { continue; }
            found.push((link.start, name.to_string()));
            if let Some(replacement) = section_replacement(&original, &name, &translated)? {
                let (start, end, _) = syntax::link_destination_span(body, link).context("Missing section link destination")?;
                let target = percent_encoding::utf8_percent_encode(replacement, percent_encoding::NON_ALPHANUMERIC);
                edits.push((start, end, format!("#{target}")));
            }
        }
        for (link, name) in local_wiki_links(body).filter(|(link, name)| active(link.start()) && !name.as_str().starts_with('^')) {
            found.push((link.start(), name.as_str().to_owned()));
            if let Some(replacement) = section_replacement(&original, name.as_str(), &translated)? {
                ensure!(!replacement.contains(['[', ']', '|', '\r', '\n']), "Invalid section target {replacement}");
                edits.push((name.start(), name.end(), replacement.to_owned()));
            }
        }
        found.sort_unstable_by_key(|(start, _)| *start);
        ensure!(found.iter().map(|(_, name)| name.as_str()).eq(expected.iter().copied()),
            "Could not safely locate all section links on line {}", index + 1);
        edits.sort_unstable_by_key(|(start, _, _)| *start);
        let mut cursor = 0;
        for (start, end, target) in edits {
            ensure!(start >= cursor, "Overlapping section links on line {}", index + 1);
            output.push_str(&line[cursor..start]);
            output.push_str(&target);
            cursor = end;
        }
        output.push_str(&line[cursor..]);
    }
    Ok(output)
}

fn apply(source: &str, slots: &[Slot<'_>], translations: Vec<Translation>, source_keywords: Option<&[String]>, table_plans: &[TablePlan<'_>]) -> Result<String> {
    let mut by_id = BTreeMap::new();
    for item in translations {
        let id = item.slot_id;
        ensure!(by_id.insert(id, item).is_none(), "Repeated translation slot {id}");
    }
    ensure!(by_id.len() == slots.iter().filter(|slot| slot.requires_translation()).count(),
        "Every translation slot needs one translation");
    let mut out = String::new();
    let mut cursor = 0;
    let math = crate::translation_math::inline_regex()?;
    let numbers = number_regex()?;
    let list_marker = Regex::new(r"^(?:[0-9]{1,9}[.)]|[-+*])[ \t]+")?;
    let mut subtitle_inserted = false;
    let mut keywords = source_keywords.map(<[String]>::to_vec);
    let mut table_edits = BTreeMap::<usize, Value>::new();
    let table_math = slots.iter().any(|slot| matches!(slot.kind, SlotKind::TableText(_, _)))
        .then(vault_publish::TableMath::new).transpose()?;
    for slot in slots {
        if let SlotKind::StandardHeading(heading) = slot.kind {
            out.push_str(&source[cursor..slot.start]);
            out.push_str(heading);
            cursor = slot.end;
            continue;
        }
        let item = by_id.remove(&slot.line).with_context(|| format!("Missing translation slot {}", slot.line))?;
        ensure!(item.source_sha256 == files::digest(slot.text.as_bytes()), "Stale source for translation slot {}", slot.line);
        let text = restore_inline(slot, item.text.trim()).with_context(|| format!("Unsafe translation text for slot {}", slot.line))?;
        let tokens = protect_inline(&text, &math, &numbers, matches!(slot.kind, SlotKind::Prose))?.map(|inline| inline.tokens);
        ensure!(text != slot.text && !list_marker.is_match(&text) && tokens.as_ref() == Some(&slot.tokens),
            "Unsafe translation text for slot {}", slot.line);
        if let SlotKind::Keyword(index) = slot.kind {
            keywords.as_mut().and_then(|words| words.get_mut(index)).context("Missing source keyword")?.clone_from(&text);
            continue;
        }
        if let SlotKind::TableText(table, field) = slot.kind {
            ensure!(!text.trim_start().starts_with('='), "Unsafe formula in Rich Table translation slot {}", slot.line);
            let math = table_math.as_ref().context("Missing Rich Table math verifier")?;
            ensure!(math.text_signature(slot.text)? == math.text_signature(&text)?
                && table_functions(slot.text).eq(table_functions(&text)),
                "Changed math in Rich Table translation slot {}", slot.line);
            let plan = &table_plans[table];
            let workbook = table_edits.entry(table).or_insert_with(|| (*plan.value).clone());
            let cell = workbook.pointer_mut(&plan.fields[field]).context("Missing Rich Table text field")?;
            ensure!(cell.as_str() == Some(slot.text), "Rich Table text changed during assembly");
            *cell = json!(text);
            continue;
        }
        out.push_str(&source[cursor..slot.start]);
        if let SlotKind::Subtitle(separator) = slot.kind {
            out.push_str(separator);
            subtitle_inserted = true;
        }
        out.push_str(&text);
        cursor = slot.end;
    }
    out.push_str(&source[cursor..]);
    if !table_edits.is_empty() {
        out = apply_tables(&out, table_plans, table_edits)?;
    }
    if subtitle_inserted {
        vault_publish::verify_translation_title(source, &out)?;
    }
    if slots.iter().any(|slot| matches!(slot.kind, SlotKind::Heading | SlotKind::StandardHeading(_))) {
        out = retarget_sections(source, &out)?;
    }
    if let Some(words) = keywords {
        out = String::from_utf8(properties::translate_managed(out.as_bytes(), &words)?)?;
    }
    Ok(out)
}

fn keyword_slots(words: &[String], line_count: usize) -> Result<(Vec<Slot<'_>>, Vec<usize>)> {
    let math = crate::translation_math::inline_regex()?;
    let numbers = number_regex()?;
    let mut slots = Vec::new();
    let mut pending = Vec::new();
    for (index, text) in words.iter().enumerate() {
        // Standalone acronyms and instrument identifiers do not need a rewrite.
        if text.starts_with(|c: char| c.is_ascii_uppercase()) && (2..=7).contains(&text.len())
            && text.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        {
            continue;
        }
        match protect_inline(text, &math, &numbers, false)? {
            Some(Inline {request_text, tokens, needs_translation: true}) => {
                slots.push(Slot { line:line_count + index + 1, start:0, end:0,
                    text, request_text, tokens, kind:SlotKind::Keyword(index) });
            }
            None if needs_prose(text) => pending.push(index + 1),
            _ => {}
        }
    }
    Ok((slots, pending))
}

struct TablePlan<'a> {
    value: &'a Value,
    fields: Vec<String>,
}

fn table_payload(source: &str, rows: &[usize], inventory: &inventory::Inventory, opening: usize, value: &Value) -> Result<Option<(usize, usize, &'static str)>> {
    let end_line = inventory.events.iter().find_map(|(end, events)|
        events.iter().any(|&(kind, start)| kind == "table" && start == opening).then_some(*end))
        .context("Missing Rich Table fence boundary")?;
    let start = *rows.get(opening).context("Missing Rich Table payload")?;
    let end = *rows.get(end_line - 1).context("Missing Rich Table closing fence")?;
    let actual = &source[start..end];
    let newline = if actual.contains("\r\n") { "\r\n" } else { "\n" };
    let canonical = crate::yaml_emit::dump(value)?;
    let canonical = if newline == "\n" { canonical } else { canonical.replace('\n', newline) };
    if actual == canonical {
        return Ok(Some((start, end, newline)));
    }
    let marker = format!("---{newline}");
    if actual.strip_prefix(&marker).and_then(|body| body.strip_suffix(&marker)) == Some(canonical.as_str()) {
        return Ok(Some((start + marker.len(), end - marker.len(), newline)));
    }
    // Reserializing a noncanonical payload could discard comments or aliases.
    Ok(None)
}

fn line_starts(source: &str) -> Vec<usize> {
    std::iter::once(0).chain(source.match_indices('\n').map(|(at, _)| at + 1)).collect()
}

fn table_fields(value: &Value) -> Vec<String> {
    let mut fields = vec!["/title".to_owned(), "/footer".to_owned()];
    let sheets: Vec<_> = match value["version"].as_u64() {
        Some(2) => vec![(String::new(), value)],
        Some(3) => value["sheets"].as_array().into_iter().flatten().enumerate().map(|(i, sheet)| {
            let path = format!("/sheets/{i}");
            fields.extend([format!("{path}/title"), format!("{path}/footer")]);
            (path, sheet)
        }).collect(),
        _ => return Vec::new(),
    };
    for (path, sheet) in sheets {
        for (column, _) in sheet["columns"].as_array().into_iter().flatten().enumerate() {
            fields.push(format!("{path}/columns/{column}/name"));
        }
        for (row, entry) in sheet["rows"].as_array().into_iter().flatten().enumerate() {
            if let Some(cells) = entry["cells"].as_object() {
                for id in cells.keys() {
                    let id = id.replace('~', "~0").replace('/', "~1");
                    fields.push(format!("{path}/rows/{row}/cells/{id}"));
                }
            }
        }
    }
    fields.retain(|path| value.pointer(path).is_some());
    fields
}

fn contains_foreign_text(value: &Value) -> bool {
    match value {
        Value::String(text) => needs_prose(text),
        Value::Array(values) => values.iter().any(contains_foreign_text),
        Value::Object(fields) => fields.values().any(contains_foreign_text),
        _ => false,
    }
}

fn table_functions(text: &str) -> impl Iterator<Item = &str> {
    static FUNCTIONS: OnceLock<Regex> = OnceLock::new();
    FUNCTIONS.get_or_init(|| Regex::new(concat!(
        r"(?i-u:\b(?:sin|cos|tan|asin|acos|atan|sinh|cosh|tanh|exp|log|log10|ln|sqrt|abs|[fgh]))",
        r"[ \t]*\(",
    )).unwrap()).find_iter(text).map(move |found| {
        let end = syntax::balanced(text, found.end() - 1, '(', ')').unwrap_or(text.len());
        &text[found.start()..end]
    })
}

fn table_variable(text: &str) -> bool {
    static VARIABLE: OnceLock<Regex> = OnceLock::new();
    VARIABLE.get_or_init(|| Regex::new(r"^[A-Za-z\p{Greek}]$").unwrap()).is_match(text)
}

fn table_slots<'a>(source: &str, inventory: &'a inventory::Inventory, first_id: usize) -> Result<(Vec<TablePlan<'a>>, Vec<Slot<'a>>, Vec<Value>)> {
    if inventory.rich_tables.is_empty() {
        return Ok((Vec::new(), Vec::new(), Vec::new()));
    }
    let rows = line_starts(source);
    let math = crate::translation_math::inline_regex()?;
    let numbers = number_regex()?;
    let table_math = vault_publish::TableMath::new()?;
    let mut plans = Vec::new();
    let mut slots = Vec::new();
    let mut pending = Vec::new();
    for (table, (opening, value)) in inventory.rich_tables.iter().enumerate() {
        let fields = table_fields(value);
        if !matches!(value["version"].as_u64(), Some(2 | 3)) {
            pending.push(json!({"table":table + 1,"reason":"unsupported_version"}));
        } else if !fields.is_empty() && table_payload(source, &rows, inventory, *opening, value)?.is_none() {
            pending.push(json!({"table":table + 1,"reason":"noncanonical_yaml"}));
        } else {
            for (field, path) in fields.iter().enumerate() {
                let original = value.pointer(path).context("Missing Rich Table field")?;
                let Some(text) = original.as_str() else {
                    if contains_foreign_text(original) {
                        pending.push(json!({"table":table + 1,"field":path,"reason":"structured_text"}));
                    }
                    continue;
                };
                let trimmed = text.trim();
                if trimmed.starts_with('=') || table_variable(trimmed) || table_functions(trimmed).any(|found| found == trimmed)
                    || math.find(trimmed)?.is_some_and(|span| span.as_str() == trimmed)
                {
                    continue;
                }
                let signature = table_math.text_signature(text)?;
                if signature.len() == 1 && signature[0] == trimmed.chars().filter(|ch| !ch.is_whitespace()).collect::<String>() {
                    continue;
                }
                match protect_inline(text, &math, &numbers, false)? {
                    Some(Inline {request_text, tokens, needs_translation: true}) => {
                        let mut token_math = Vec::new();
                        for token in &tokens {
                            token_math.extend(table_math.text_signature(token)?);
                        }
                        if token_math != signature || !table_functions(text).eq(tokens.iter().flat_map(|token| table_functions(token))) {
                            pending.push(json!({"table":table + 1,"field":path,"reason":"unsupported_math"}));
                            continue;
                        }
                        slots.push(Slot {line:first_id + slots.len(),start:0,end:0,text,request_text,tokens,
                            kind:SlotKind::TableText(table, field)});
                    }
                    None if needs_prose(text) => {
                        pending.push(json!({"table":table + 1,"field":path,"reason":"unsupported_text"}));
                    }
                    _ => {}
                }
            }
        }
        plans.push(TablePlan {value, fields});
    }
    Ok((plans, slots, pending))
}

fn apply_tables(draft: &str, plans: &[TablePlan<'_>], edits: BTreeMap<usize, Value>) -> Result<String> {
    let inventory = inventory::inspect(draft)?;
    let rows = line_starts(draft);
    let mut output = String::with_capacity(draft.len());
    let mut cursor = 0;
    for (table, value) in edits {
        let (opening, original) = inventory.rich_tables.get(table).context("Missing Rich Table in assembled draft")?;
        ensure!(original == plans[table].value, "Rich Table changed before assembly");
        let (start, end, newline) = table_payload(draft, &rows, &inventory, *opening, original)?
            .context("Rich Table payload changed before assembly")?;
        let text = crate::yaml_emit::dump(&value)?;
        output.push_str(&draft[cursor..start]);
        if newline == "\n" { output.push_str(&text); } else { output.push_str(&text.replace('\n', newline)); }
        cursor = end;
    }
    output.push_str(&draft[cursor..]);
    Ok(output)
}

struct Batch {
    id: String,
    slots: Vec<Value>,
}

fn split_batches(source_sha: &str, rows: Vec<Value>, budget: usize) -> Result<Vec<Batch>> {
    ensure!((1024..=64 * 1024).contains(&budget), "Batch byte budget must be between 1024 and 65536");
    let envelope_bytes = serde_json::to_vec(&json!({
        "batch_id":"0".repeat(64), "source_sha256":source_sha, "slots":[]
    }))?.len();
    let mut groups = Vec::new();
    let mut group = Vec::new();
    let mut size = envelope_bytes;
    for row in rows {
        let row_bytes = serde_json::to_vec(&row)?.len();
        ensure!(envelope_bytes + row_bytes <= budget, "Translation slot {} exceeds the batch byte budget", row["slot_id"]);
        let separator = usize::from(!group.is_empty());
        if size + separator + row_bytes > budget {
            groups.push(std::mem::take(&mut group));
            size = envelope_bytes + row_bytes;
        } else {
            size += separator + row_bytes;
        }
        group.push(row);
    }
    if !group.is_empty() { groups.push(group); }
    ensure!(groups.len() <= 64, "Translation requires more than 64 batches");
    groups.into_iter().map(|slots| {
        let id = files::digest(&serde_json::to_vec(&json!([source_sha, budget, slots]))?);
        Ok(Batch { id, slots })
    }).collect()
}

fn batched_translations(work: &Path, bindings: &[Value], source_sha: &str, batches: &[Batch]) -> Result<Vec<Translation>> {
    ensure!(bindings.len() == batches.len(), "Every translation batch needs one response");
    let mut remaining: BTreeMap<_, _> = batches.iter().map(|batch| (batch.id.as_str(), &batch.slots)).collect();
    let mut translations = Vec::new();
    for binding in bindings {
        let bytes = bound_response_bytes(work, binding, 256 * 1024)?;
        // A file with compact rows carries the batch ID in its binding.
        // A full response stores its batch ID and source hashes in the file.
        let transport_id = binding.get("batch_id").map(|value|
            value.as_str().context("Invalid transport batch ID")).transpose()?;
        let legacy = if transport_id.is_none() { Some(decode_response(&bytes, source_sha)?) } else { None };
        let id = transport_id.or_else(|| legacy.as_ref()?.batch_id.as_deref()).context("Missing translation batch ID")?.to_owned();
        let slots = remaining.remove(id.as_str()).with_context(|| format!("Unexpected or repeated translation batch {id}"))?;
        let expected = slot_hashes(slots);
        let rows = if let Some(response) = legacy {
            response.translations
        } else {
            let rows = serde_json::from_slice::<Vec<BatchRow>>(&bytes)
                .with_context(|| format!("Expected translation objects in batch {id}"))?;
            bind_batch_rows(rows, &expected, &id)?
        };
        verify_batch_slots(&rows, &expected, &id)?;
        translations.extend(rows);
    }
    Ok(translations)
}

fn slot_hashes(slots: &[Value]) -> BTreeMap<usize, &str> {
    slots.iter().map(|slot| (slot["slot_id"].as_u64().unwrap() as usize,
        slot["source_sha256"].as_str().unwrap())).collect()
}

fn bind_batch_rows(rows: Vec<BatchRow>, expected: &BTreeMap<usize, &str>, batch_id: &str) -> Result<Vec<Translation>> {
    rows.into_iter().map(|BatchRow::Slot { slot_id, text }| {
        let hash = expected.get(&slot_id).with_context(|| format!("Unexpected translation slot {slot_id} in batch {batch_id}"))?;
        Ok(Translation { slot_id, source_sha256: (*hash).to_owned(), text })
    }).collect()
}

fn verify_batch_slots(rows: &[Translation], expected: &BTreeMap<usize, &str>, batch_id: &str) -> Result<()> {
    let actual: BTreeSet<_> = rows.iter().map(|row| row.slot_id).collect();
    ensure!(actual.len() == rows.len() && actual.iter().copied().eq(expected.keys().copied()),
        "Translation batch {batch_id} must contain every assigned slot exactly once");
    Ok(())
}

pub fn run(input: &Value, assemble: bool) -> Result<Value> {
    run_with_source(input, assemble, vault_publish::bound_translation_source)
}

fn run_with_source(input: &Value, assemble: bool, load_source: impl FnOnce(&Value) -> Result<String>) -> Result<Value> {
    let request: Request = serde_json::from_value(input.clone())?;
    ensure!(match request.schema_version {
        1 => request.batch_bytes.is_none() && request.responses.is_none() && request.response.is_some() == assemble,
        2 => request.batch_bytes.is_some() && request.response.is_none() && request.responses.is_some() == assemble,
        _ => false,
    }, "Expected translation planning without a response, or assembly with bound responses");
    let work = files::canonical(&request.work_dir)?;
    ensure!(work.is_dir(), "Translation workspace must be an existing directory");
    pipeline::ensure_outside_vault(&work.join("probe"))?;
    let source = load_source(&request.source_publication)?;
    let source_sha = files::digest(source.as_bytes());
    let mut pending_prose = Vec::new();
    let mut slots = translation_slots_with_pending(&source, &mut pending_prose)?;
    let source_keywords = properties::source_keywords(source.as_bytes())?;
    let pending_keywords = if let Some(words) = &source_keywords {
        properties::translate_managed(source.as_bytes(), words)?;
        let (keywords, pending) = keyword_slots(words, source.lines().count())?;
        slots.extend(keywords);
        pending
    } else { Vec::new() };
    let inventory = inventory::inspect(&source)?;
    let first_table_id = source.lines().count() + source_keywords.as_deref().map_or(0, <[String]>::len) + 1;
    let (tables, table_text, pending_tables) = table_slots(&source, &inventory, first_table_id)?;
    slots.extend(table_text);
    ensure_complete_request(request.schema_version, &pending_prose, &pending_keywords, &pending_tables)?;
    let request_slots = || slots.iter().filter(|slot| slot.requires_translation());
    let slot_count = request_slots().count();
    let request_rows = || request_slots().map(|slot| json!({
        "slot_id":slot.line, "source_sha256":files::digest(slot.text.as_bytes()),
        "kind":slot.kind.name(), "text":slot.request_text, "protected":slot.tokens
    })).collect::<Vec<_>>();
    let mut result = json!({"schema_version":request.schema_version,"source_sha256":source_sha,"slot_count":slot_count,
        "source_prose_bytes":request_slots().filter(|slot| !matches!(slot.kind, SlotKind::Keyword(_) | SlotKind::TableText(_, _)))
            .map(|slot| slot.text.len()).sum::<usize>(),
        "subtitle_slot":slots.iter().find(|slot| matches!(slot.kind, SlotKind::Subtitle(_))).map(|slot| slot.line),
        "pending_keyword_indices":pending_keywords, "pending_table_fields":pending_tables, "pending_prose_lines":pending_prose,
        "remaining":"Unsupported source blocks require assembly."});
    let batches = request.batch_bytes.map(|budget| split_batches(&source_sha, request_rows(), budget)).transpose()?;
    let (name, bytes, status) = if assemble {
        let translations = if let Some(response) = &request.response {
            let bytes = bound_response_bytes(&work, response, 16 * 1024 * 1024)?;
            let bound = decode_response(&bytes, &source_sha)?;
            ensure!(bound.batch_id.is_none(), "A schema 1 translation response cannot contain a batch ID");
            bound.translations
        } else {
            batched_translations(&work, request.responses.as_deref().context("Missing translation responses")?,
                &source_sha, batches.as_deref().context("Missing translation batch plan")?)?
        };
        let draft = apply(&source, &slots, translations, source_keywords.as_deref(), &tables)?;
        translation_scaffold(request.schema_version, &source, draft)?
    } else if let Some(batches) = batches {
        let mut bindings = Vec::with_capacity(batches.len());
        for batch in batches {
            let bytes = serde_json::to_vec(&json!({"batch_id":batch.id,"source_sha256":source_sha,"slots":batch.slots}))?;
            let destination = work.join(format!("translation-batch-{}.json", batch.id));
            pipeline::publish(&destination, &bytes)?;
            bindings.push(json!({"batch_id":batch.id,"slot_count":batch.slots.len(),
                "input_bytes":bytes.len(),"artifact":check_ledger::bind_file(&destination)?}));
        }
        result["status"] = json!("translation_batches");
        result["batches"] = json!(bindings);
        return Ok(result);
    } else {
        let batch = json!({"source_sha256":source_sha,"slots":request_rows()});
        let bytes = serde_json::to_vec(&batch)?;
        (format!("translation-slots-{}.json", files::digest(&bytes)), bytes, "translation_slots")
    };
    let destination = work.join(name);
    pipeline::publish(&destination, &bytes)?;
    result["status"] = json!(status);
    result["artifact"] = check_ledger::bind_file(&destination)?;
    Ok(result)
}

fn translation_scaffold(schema: u64, source: &str, draft: String) -> Result<(String, Vec<u8>, &'static str)> {
    if schema == 1 {
        vault_publish::verify_translation_title(source, &draft)?;
        vault_publish::verify_translation_math(source, &draft)?;
    }
    Ok((format!("translation-scaffold-{}.md", files::digest(draft.as_bytes())), draft.into_bytes(), "translation_scaffold"))
}

fn ensure_complete_request(schema: u64, prose: &[usize], keywords: &[usize], tables: &[Value]) -> Result<()> {
    ensure!(schema != 1 || (prose.is_empty() && keywords.is_empty() && tables.is_empty()),
        "Incomplete whole-paper translation coverage: pending_prose_lines={prose:?}, pending_keyword_indices={keywords:?}, pending_table_fields={tables:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(slot: &Slot<'_>, text: &str) -> Translation {
        Translation { slot_id:slot.line, source_sha256:files::digest(slot.text.as_bytes()), text:text.to_owned() }
    }

    #[test]
    fn ordered_list_prose_is_translated_without_editing_the_marker() {
        let source = "# 原题名\n\n## 摘要\n\n1. We measured temperature.\n";
        let slots = translation_slots(source).unwrap();
        let item = slots.iter().find(|slot| slot.text == "We measured temperature.").unwrap();
        let output = apply(source, &slots, vec![reply(item, "我们测量了温度。")], None, &[]).unwrap();
        assert!(output.contains("1. 我们测量了温度。"));
    }

    #[test]
    fn bold_figure_caption_preserves_its_wrapper_and_anchor() {
        let source = "# 原题名\n\n## 摘要\n\n![[media/fig1.png]]  \n**Figure 1. Apparatus.**\n^fig-1\n";
        let slots = translation_slots(source).unwrap();
        assert_eq!(slots.len(), 1);
        let output = apply(source, &slots, vec![reply(&slots[0], "图 {{z2o-inline:1}}。仪器。")], None, &[]).unwrap();
        assert!(output.contains("**图 1。仪器。**\n^fig-1\n"));
    }

    #[test]
    fn short_bullets_and_inline_template_markers_are_translatable() {
        let source = "# 原题名\n\n## 摘要\n\n- Short label\n10. Measure at {{inline}}.\n";
        let slots = translation_slots(source).unwrap();
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].text, "Short label");
        assert_eq!(slots[1].tokens, ["{{inline}}"]);
        let output = apply(source, &slots, vec![reply(&slots[0], "短标签"),
            reply(&slots[1], "在 {{z2o-inline:1}} 测量。")], None, &[]).unwrap();
        assert!(output.contains("- 短标签\n10. 在 {{inline}} 测量。"));
    }

    #[test]
    fn pdf_markers_create_slots_and_masked_prose_reports_its_line() {
        let source = "# 原题名\n\n## 摘要\n\n<!-- main-p1-b7 --> We measured temperature.\nUse the `sensor` now.\n\n```text\nThis is code\n```\n";
        let mut pending = Vec::new();
        let slots = translation_slots_with_pending(source, &mut pending).unwrap();
        assert_eq!(slots.iter().map(|slot| slot.text).collect::<Vec<_>>(), ["We measured temperature."]);
        assert_eq!(pending, [6]);
    }

    #[test]
    fn paired_markers_urls_and_numbered_comparison_round_trip() {
        let source = concat!("# 原始题名\r\n\r\n## Abstract\r\n",
            "<!-- main-p2-b2 --> Previous studies have demonstrated this. <!-- main-p2-b3 -->\r\n",
            "## 1. Ground-based phase speed cph,gb < 10 ms−1 <!-- main-p3-b7 -->\r\n",
            "<!-- main-p12-b3 --> Data are on Zenodo (https://doi.org/10.5281/zenodo.17251039, Rhode).\r\n",
            "<!-- main-p2-b7 --> https://doi.org/10.5194/acp-26-8145-2026\r\n",
            "See <sup>\\[[2](<#^ref-2>),[1](<#^ref-1>), Theorem\u{a0}4.6\\]</sup> again.\r\n",
            "## References\r\n- Smith, 2026.\r\n\r\n## [Zotero Item](zotero://select/library/items/4GPLBBA5)\r\n");
        let mut pending = Vec::new();
        let slots = translation_slots_with_pending(source, &mut pending).unwrap();
        assert!(pending.is_empty(), "{pending:?}");
        let requested: Vec<_> = slots.iter().filter(|s| s.requires_translation()).collect();
        assert_eq!(requested.iter().map(|s| s.line).collect::<Vec<_>>(), [4,5,6,8]);
        assert_eq!(requested[1].tokens, ["cph,gb < 10 ms−1"]);
        assert_eq!(requested[2].tokens, ["https://doi.org/10.5281/zenodo.17251039"]);
        assert_eq!(requested[3].tokens, ["<sup>\\[[2](<#^ref-2>),[1](<#^ref-1>), Theorem\u{a0}4.6\\]</sup>"]);
        let replies = ["既有研究已证实。","地基相速 {{z2o-inline:1}}","数据见 Zenodo（{{z2o-inline:1}}，Rhode）。",
            "参见{{z2o-inline:1}}。"];
        let draft = apply(source, &slots, requested.iter().zip(replies).map(|(s,t)| reply(s,t)).collect(), None, &[]).unwrap();
        assert!(draft.contains("<!-- main-p2-b2 --> 既有研究已证实。 <!-- main-p2-b3 -->\r\n"));
        assert!(draft.contains("## 1. 地基相速 cph,gb < 10 ms−1 <!-- main-p3-b7 -->\r\n"));
        assert!(draft.contains("Zenodo（https://doi.org/10.5281/zenodo.17251039，Rhode）"));
        assert!(draft.contains("<!-- main-p2-b7 --> https://doi.org/10.5194/acp-26-8145-2026\r\n"));
        assert!(draft.contains("## 参考文献\r\n- Smith, 2026."));
        assert!(draft.contains("## [Zotero Item](zotero://select/library/items/4GPLBBA5)"));
        assert!(restore_inline(requested[0], "已有中文。Previous studies have demonstrated this.").is_none());
        assert!(restore_inline(requested[1], "地基相速 cph,gb > 10 km").is_none());
    }

    #[test]
    fn unsupported_visible_text_blocks_whole_request_only() {
        let source = concat!("# 原题\n\n## Abstract\n",
            "## An <i>unsafe</i> title\n",
            "已知。These English words are untranslated <i>here</i>.\n",
            "See <sup>\\[[3](<#^ref-2>)\\]</sup>.\n",
            "A paragraph. <!-- arbitrary -->\n",
            "已知。Some English words remain here.\n",
            "仅有 GPS 与 AIRS。\n![[attachments/supplement.mp4]] ^mov-s1\n",
            "~~~text\n<!-- main-p2-b2 --> Hidden prose. <!-- main-p2-b3 -->\n~~~\n");
        let mut pending = Vec::new();
        let slots = translation_slots_with_pending(source, &mut pending).unwrap();
        assert_eq!(pending, [4,5,6,7]);
        assert!(slots.iter().any(|s| s.line == 8));
        assert!(ensure_complete_request(1,&pending,&[],&[]).is_err());
        assert!(ensure_complete_request(1,&[],&[1],&[]).is_err());
        assert!(ensure_complete_request(1,&[],&[],&[json!({"table":1})]).is_err());
        assert!(ensure_complete_request(2,&pending,&[],&[]).is_ok());
        for source in ["# $x$\n\n## 摘要\n", "# 中文 Some words remain in English\n\n## 摘要\n"] {
            let mut title_pending = Vec::new();
            translation_slots_with_pending(source, &mut title_pending).unwrap();
            assert_eq!(title_pending, [1]);
        }
    }

    #[test]
    fn comparisons_never_create_quotes_or_consume_ascii_arrows() {
        let source = "# 原题\n\n## 摘要\n\n> 5 observations remain.\nThe change -> 5 units.\nThe change => 5 units.\nThe count is > 5 units.\n";
        let mut pending = Vec::new();
        let slots = translation_slots_with_pending(source, &mut pending).unwrap();
        assert_eq!(pending, [5,6,7]);
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].tokens, ["> 5"]);
        let moved = reply(&slots[0], "{{z2o-inline:1}} 项观测。");
        assert!(apply(source,&slots,vec![moved],None,&[]).is_err());
        let kept = reply(&slots[0], "观测数 {{z2o-inline:1}} 项。");
        assert!(apply(source,&slots,vec![kept],None,&[]).unwrap().contains("观测数 > 5 项。"));
    }

    #[test]
    fn single_request_plans_and_applies_exactly_one_complete_response() {
        let directory = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()).unwrap();
        let source = "# Original title\n\n## Abstract\n\nMeasure $x$ near [Ref](<#^ref-1>).\n";
        let plan = json!({"schema_version":1,"source_publication":{"fixture":true},"work_dir":directory.path()});
        let execute = |request: &Value, assemble| run_with_source(request,assemble,|publication| {
            assert_eq!(publication,&plan["source_publication"]);
            Ok(source.to_owned())
        });
        let planned = execute(&plan,false).unwrap();
        assert_eq!(planned["status"],"translation_slots");
        assert_eq!(planned["slot_count"],2);
        let read = |result: &Value| std::fs::read_to_string(crate::path(&result["artifact"]["path"]).unwrap()).unwrap();
        let input = crate::parse_json(&read(&planned)).unwrap();
        assert_eq!(input["slots"][0]["slot_id"],1);
        assert_eq!(input["slots"][1]["slot_id"],5);
        assert_eq!(input["slots"][1]["protected"],json!(["$x$","[Ref](<#^ref-1>)"]));
        let rows = json!([
            {"slot_id":5,"source_sha256":input["slots"][1]["source_sha256"],"text":"测量 {{z2o-inline:1}}，见 {{z2o-inline:2}}。"},
            {"slot_id":1,"source_sha256":input["slots"][0]["source_sha256"],"text":"原文标题"}]);
        let response = json!({"source_sha256":input["source_sha256"],"translations":rows});
        let response_file = directory.path().join("response.json");
        let bind = |bytes: &[u8]| {
            std::fs::write(&response_file, bytes).unwrap();
            let mut request = plan.clone();
            request["response"] = check_ledger::bind_file(&response_file).unwrap();
            request
        };
        let assemble = |payload: &Value| execute(&bind(&serde_json::to_vec(payload).unwrap()),true);
        let assembled = assemble(&response).unwrap();
        let draft = read(&assembled);
        assert_eq!(assembled["status"],"translation_scaffold");
        assert_eq!(draft,"# Original title\n原文标题\n\n## 摘要\n\n测量 $x$，见 [Ref](<#^ref-1>)。\n");
        for (changed, error) in [
            (draft.replace("Original title","Changed title"),"Translated H1"),
            (draft.replace("$x$","$y$"),"Inline formula difference"),
            (draft.replace("ref-1","ref-2"),"link target difference"),
        ] {
            assert!(translation_scaffold(1,source,changed).unwrap_err().to_string().contains(error),"{error}");
        }
        for (pointer,value,error) in [
            ("/source_sha256", json!("stale"), "different source snapshot"),
            ("/translations/0/source_sha256", json!("stale"), "Stale source for translation slot"),
            ("/translations/0/slot_id", json!(9), "Missing translation slot"),
            ("/translations/0/slot_id", json!(1), "Repeated translation slot"),
            ("/translations/0/text", json!("先 {{z2o-inline:2}} 后 {{z2o-inline:1}}。"), "Unsafe translation text"),
        ] {
            let mut bad = response.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert!(assemble(&bad).unwrap_err().to_string().contains(error), "{pointer}");
        }
        let mut missing = response.clone();
        missing["translations"].as_array_mut().unwrap().pop();
        assert!(assemble(&missing).unwrap_err().to_string().contains("Every translation slot"));
        let mut extra = response.clone();
        extra["translations"][0]["unknown"] = json!(true);
        assert!(assemble(&extra).is_err());
        let mut extra = response.clone();
        extra["unknown"] = json!(true);
        assert!(assemble(&extra).is_err());
        let mut mixed = bind(&serde_json::to_vec(&response).unwrap());
        mixed["responses"] = json!([]);
        assert!(execute(&mixed,true).unwrap_err().to_string().contains("Expected translation planning"));
        let mut batched = plan.clone();
        batched["batch_bytes"] = json!(1024);
        assert!(execute(&batched,false).unwrap_err().to_string().contains("Expected translation planning"));
        let raw = serde_json::to_string(&response).unwrap();
        for duplicate in [raw.replace("\"source_sha256\":","\"source_sha256\":\"stale\",\"source_sha256\":"),
            raw.replace("\"slot_id\":","\"slot_id\":2,\"slot_id\":")] {
            assert!(execute(&bind(duplicate.as_bytes()),true).unwrap_err().to_string().contains("duplicate field"));
        }
        let stale_binding = bind(raw.as_bytes());
        std::fs::write(&response_file,b"{}").unwrap();
        assert!(execute(&stale_binding,true).unwrap_err().to_string().contains("response SHA-256 mismatch"));
    }

    #[test]
    fn pending_coverage_blocks_both_single_modes_before_writing_artifacts() {
        let directory = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()).unwrap();
        let source = "# 原题\n\n## 摘要\n\n> 5 quoted words.\nRegular sentence.\n";
        let plan = json!({"schema_version":1,"work_dir":directory.path(),"source_publication":{}});
        let execute = |request: &Value, assemble| run_with_source(request,assemble,|_| Ok(source.to_owned()));
        let mut response = plan.clone();
        response["response"] = json!({"path":directory.path().join("unused.json"),"sha256":"unused"});
        for (request, assemble) in [(&plan,false),(&response,true)] {
            assert!(execute(request,assemble).unwrap_err().to_string().contains("pending_prose_lines=[5]"));
        }
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(),0);
        let mut legacy = plan;
        legacy["schema_version"] = json!(2);
        legacy["batch_bytes"] = json!(1024);
        let batches = execute(&legacy,false).unwrap();
        assert_eq!(batches["status"],"translation_batches");
        assert_eq!(batches["pending_prose_lines"],json!([5]));
        assert_eq!(batches["batches"].as_array().unwrap().len(),1);
    }

    #[test]
    fn batches_enforce_size_and_slot_membership_for_out_of_order_responses() {
        let source_sha = files::digest(b"published source");
        let rows = || (1..=3).map(|id| json!({"slot_id":id,"source_sha256":format!("slot-{id}"),"text":"\"α".repeat(150)})).collect();
        let batches = split_batches(&source_sha, rows(), 1024).unwrap();
        assert_eq!(batches.len(), 3);
        let repeat = split_batches(&source_sha, rows(), 1024).unwrap();
        for (batch, same) in batches.iter().zip(&repeat) {
            assert_eq!(batch.id, same.id);
            let payload = json!({"batch_id":batch.id,"source_sha256":source_sha,"slots":batch.slots});
            assert!(serde_json::to_vec(&payload).unwrap().len() <= 1024);
        }
        assert!(split_batches(&source_sha, vec![json!({"slot_id":9,"text":"α".repeat(900)})], 1024).is_err());

        let directory = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()).unwrap();
        let work = files::canonical(directory.path()).unwrap();
        let write_response = |name: &str, batch: &Batch, slot: u64| {
            let path = work.join(name);
            let response = json!({"batch_id":batch.id, "source_sha256":source_sha,
                "translations":[{"slot_id":slot,"source_sha256":"test","text":"中文"}]});
            std::fs::write(&path, serde_json::to_vec(&response).unwrap()).unwrap();
            check_ledger::bind_file(&path).unwrap()
        };
        let first = write_response("first.json", &batches[0], 1);
        let second = write_response("second.json", &batches[1], 2);
        let third = write_response("third.json", &batches[2], 3);
        let reversed = [third.clone(), second.clone(), first.clone()];
        let replies = batched_translations(&work, &reversed, &source_sha, &batches).unwrap();
        assert_eq!(replies.iter().map(|item| item.slot_id).collect::<Vec<_>>(), [3, 2, 1]);
        assert!(batched_translations(&work, &reversed[..2], &source_sha, &batches).is_err());
        assert!(batched_translations(&work, &[first.clone(), first.clone(), third.clone()], &source_sha, &batches).is_err());
        let raw_path = work.join("raw.json");
        std::fs::write(&raw_path, serde_json::to_vec(&json!([{"slot_id":2,"text":"中文"}])).unwrap()).unwrap();
        let mut raw = check_ledger::bind_file(&raw_path).unwrap();
        raw["batch_id"] = json!(batches[1].id);
        let replies = batched_translations(&work, &[first.clone(), raw.clone(), third.clone()], &source_sha, &batches).unwrap();
        assert_eq!(replies[1].source_sha256, "slot-2");
        for (payload, error) in [(json!([{"slot_id":1,"text":"中文"}]), "Unexpected translation slot 1"),
            (json!([[2,"中文"]]), "Expected translation objects")] {
            std::fs::write(&raw_path, serde_json::to_vec(&payload).unwrap()).unwrap();
            let mut binding = check_ledger::bind_file(&raw_path).unwrap();
            binding["batch_id"] = json!(batches[1].id);
            let actual = batched_translations(&work, &[first.clone(), binding, third.clone()], &source_sha, &batches)
                .err().unwrap().to_string();
            assert!(actual.contains(error), "{actual}");
        }
        assert!(serde_json::from_str::<Vec<BatchRow>>(r#"[{"slot_id":1,"slot_id":2,"text":"中文"}]"#).is_err());
        let misplaced = write_response("misplaced.json", &batches[1], 1);
        assert!(batched_translations(&work, &[first, misplaced, third], &source_sha, &batches).is_err());
    }

    #[test]
    fn slots_insert_subtitle_and_preserve_inline_spans_and_protected_sections() {
        let source = "---\ntype: Journal Article\n---\n# Original title\r\n\n## Authors\n\nA Researcher\n\n## Affiliations\n\n### Institute\n\nAn Institute\n\n## Abstract\n\nWe measured the waves.\r\n\nA result of $2^3$ and 1,234.5e-3 [Smith](#^ref-2).\n\n$$\na + b\n$$\n![[media/fig1.png]]\n\n## References\n\nDo not translate this reference.\n";
        let slots = translation_slots(source).unwrap();
        let requested: Vec<_> = slots.iter().filter(|slot| slot.requires_translation()).collect();
        assert_eq!(requested.len(), 3);
        assert_eq!(requested[2].tokens, ["$2^3$", "1,234.5e-3", "[Smith](#^ref-2)"]);
        assert_eq!(requested[2].request_text, "A result of {{z2o-inline:1}} and {{z2o-inline:2}} {{z2o-inline:3}}.");
        let output = apply(source, &slots, vec![reply(requested[0], "原文题名"), reply(requested[1], "我们测量了这些波。"),
            reply(requested[2], "结果是 {{z2o-inline:1}} 和 {{z2o-inline:2}} {{z2o-inline:3}}。")], None, &[]).unwrap();
        assert_eq!(output, source.replace("# Original title\r\n", "# Original title\r\n原文题名\r\n")
            .replace("## Abstract", "## 摘要").replace("## References", "## 参考文献")
            .replace("We measured the waves.", "我们测量了这些波。")
            .replace("A result of $2^3$ and 1,234.5e-3 [Smith](#^ref-2).", "结果是 $2^3$ 和 1,234.5e-3 [Smith](#^ref-2)。"));
    }

    #[test]
    fn rejects_missing_reordered_duplicate_and_injected_inline_content() {
        let source = "# 原始题名\n\n## 摘要\n\nA result of $a$ and $b$.\n";
        let slots = translation_slots(source).unwrap();
        assert_eq!(slots.len(), 1);
        for text in [
            "结果是 {{z2o-inline:1}}。", "结果是 {{z2o-inline:2}} 和 {{z2o-inline:1}}。",
            "结果是 {{z2o-inline:1}} {{z2o-inline:2}} {{z2o-inline:1}}。",
            "结果是 {{z2o-inline:1}}{{z2o-inline:2}}。", "1. 结果是 {{z2o-inline:1}} 和 {{z2o-inline:2}}。",
            "%%结果是 {{z2o-inline:1}} 和 {{z2o-inline:2}}。%%",
            "结果是 {{z2o-inline:1}} 和 {{z2o-inline:2}}。![[other.png]]",
        ] {
            assert!(apply(source, &slots, vec![reply(&slots[0], text)], None, &[]).is_err(), "{text}");
        }
        let mut stale = reply(&slots[0], "结果是 {{z2o-inline:1}} 和 {{z2o-inline:2}}。");
        stale.source_sha256 = "wrong".into();
        assert!(apply(source, &slots, vec![stale], None, &[]).is_err());
    }

    #[test]
    fn crlf_fence_does_not_hide_later_prose() {
        let source = "# Original\r\n\r\n## 引言\r\n\r\n```text\r\nCode text.\r\n```\r\n\r\nOrdinary prose.\r\n";
        let slots = translation_slots(source).unwrap();
        assert_eq!(slots.len(), 2);
        assert_eq!(&source[slots[1].start..slots[1].end], "Ordinary prose.");
    }

    #[test]
    fn tex_prose_markers_stay_outside_translation_edits() {
        let source = "# 原始题名\r\n\r\n## 引言\r\n\r\n<!-- main-tex-b7 --> We measured $x$.\r\n<!-- note --> Keep this.\r\n<!-- ordinary comment-tex-b0 --> Keep this too.\r\n";
        let slots = translation_slots(source).unwrap();
        assert_eq!(slots.len(), 1);
        let draft = apply(source, &slots, vec![reply(&slots[0], "我们测得 {{z2o-inline:1}}。")], None, &[]).unwrap();
        assert_eq!(draft, source.replace("We measured $x$.", "我们测得 $x$。"));
    }

    #[test]
    fn subtitle_preserves_existing_chinese_and_handles_title_without_final_newline() {
        for source in ["# 原始题名\n\n## 摘要\n\n现有中文含有 GPS 和 2 km。\n",
            "# Original title\n已有中文题名\n\n## 摘要\n\n现有中文。\n"]
        {
            assert!(translation_slots(source).unwrap().is_empty());
        }
        assert!(translation_slots("## Abstract\n\nAn abstract").is_err());
        assert!(translation_slots("# First title\n\n# Second title").is_err());
        let source = "# Original title";
        let slots = translation_slots(source).unwrap();
        assert_eq!(slots.len(), 1);
        assert_eq!(apply(source, &slots, vec![reply(&slots[0], "原文题名")], None, &[]).unwrap(), "# Original title\n原文题名");
    }

    #[test]
    fn localized_sections_preserve_numbering_and_rebind_each_repeated_heading() {
        let source = concat!("# 原始题名\r\n\r\n## 1 Methods <!-- main-tex-b2 -->\r\n\r\n### 1.1 Details\r\n\r\n",
            "See [[#1 Methods#1.1 Details|methods]] and [results](<#2 Results#1.1 Details>) [ref](#%5Eref-2).\r\n\r\n",
            "## 2 Results\r\n\r\n### 1.1 Details\r\n\r\n<!-- [[#1.1 Details]] -->\r\n");
        let slots = translation_slots(source).unwrap();
        let texts = ["方法", "细节", "见 {{z2o-inline:1}} 和 {{z2o-inline:2}} {{z2o-inline:3}}。", "结果", "细节"];
        assert_eq!(slots.len(), texts.len());
        let replies = slots.iter().zip(texts).map(|(slot, text)| reply(slot, text)).collect();
        let draft = apply(source, &slots, replies, None, &[]).unwrap();
        assert!(draft.contains("## 1 方法 <!-- main-tex-b2 -->\r\n\r\n### 1.1 细节\r\n"));
        assert!(draft.contains("[[#1 方法#1.1 细节|methods]]"));
        assert!(draft.contains("[ref](#%5Eref-2)"));
        assert!(draft.contains("<!-- [[#1.1 Details]] -->\r\n"));
        let targets: Vec<_> = inventory::inspect(&draft).unwrap().targets.into_iter().map(|(_, name, _)| name).collect();
        assert_eq!(targets, ["1 方法#1.1 细节", "2 结果#1.1 细节", "ref-2"]);
        let ambiguous = source.replace("1 Methods#1.1 Details", "1.1 Details");
        assert!(retarget_sections(&ambiguous, &ambiguous).unwrap_err().to_string().contains("Unresolved source section target"));
    }

    #[test]
    fn alphabetic_and_roman_section_prefixes_are_outside_slot_edits() {
        assert_eq!(section_number_prefix("I Introduction"), "I ");
        assert_eq!(section_number_prefix("V Discussion"), "V ");
        let source = "# 原始题名\n\n## IV. Methods\n\n### A.1 Results\n\n## References\n\n### Bibliography\n";
        let slots = translation_slots(source).unwrap();
        let requested: Vec<_> = slots.iter().filter(|slot| slot.requires_translation()).collect();
        assert_eq!(requested.iter().map(|slot| slot.text).collect::<Vec<_>>(), ["Methods", "Results"]);
        let draft = apply(source, &slots, vec![reply(requested[0], "方法"), reply(requested[1], "结果")], None, &[]).unwrap();
        assert_eq!(draft, "# 原始题名\n\n## IV. 方法\n\n### A.1 结果\n\n## 参考文献\n\n### Bibliography\n");
    }

    #[test]
    fn localizes_managed_properties_without_rewriting_custom_yaml_or_body() {
        let source = concat!("---\r\ntype: Journal Article\r\nyear: 2026\r\nkeywords: [mountain waves, 3D imaging, 重力波, AIRS]\r\n",
            "journal: Example Journal\r\n# keep this comment\r\ncustom:\r\n  nested: true\r\n---\r\n\r\n# 原始题名\r\n");
        let words = properties::source_keywords(source.as_bytes()).unwrap().unwrap();
        let (slots, pending) = keyword_slots(&words, source.lines().count()).unwrap();
        assert!(pending.is_empty());
        assert_eq!(slots.len(), 2);
        let draft = apply(source, &slots, vec![reply(&slots[0], "山地波"), reply(&slots[1], "{{z2o-inline:1}}维成像")], Some(&words), &[]).unwrap();
        assert_eq!(draft, concat!("---\r\n类型: \"期刊论文\"\r\n年份: 2026\r\n关键词: [\"山地波\", \"3维成像\", \"重力波\", \"AIRS\"]\r\n",
            "期刊名: \"Example Journal\"\r\n# keep this comment\r\ncustom:\r\n  nested: true\r\n---\r\n\r\n# 原始题名\r\n"));
        let ambiguous = source.replace("year: 2026", "year: 2026 # inline note");
        assert!(properties::translate_managed(ambiguous.as_bytes(), &words).is_err());
        let conflict = source.replace("year: 2026", "year: 2026\r\n年份: 2024");
        assert!(properties::translate_managed(conflict.as_bytes(), &words).is_err());
        let unsupported = ["air_sea interaction".to_owned(), "water [quality]".to_owned()];
        let (slots, pending) = keyword_slots(&unsupported, 10).unwrap();
        assert!(slots.is_empty());
        assert_eq!(pending, [1, 2]);
        let bom = "\u{feff}---\n\"type\": Preprint\nyear: 2026\nkeywords: []\ncustom: |\n  ---\n## Keep this comment\n---\n\n# 原始题名\n";
        let slots = translation_slots(bom).unwrap();
        assert!(slots.is_empty());
        let draft = apply(bom, &slots, Vec::new(), Some(&[]), &[]).unwrap();
        assert_eq!(draft, "\u{feff}---\n类型: \"预印本\"\n年份: 2026\n关键词: []\ncustom: |\n  ---\n## Keep this comment\n---\n\n# 原始题名\n");
    }

    #[test]
    fn rich_table_text_round_trips_without_mutating_other_fields() {
        let sheet = json!({"title":"Results","locked":true,"theme":"grid",
            "columns":[{"id":"c~1/x","name":"Sample"},{"id":"c2","name":"$e=mc^2$"}],
            "rows":[{"id":"r1","cells":{"c~1/x":"Fit at $x$","c2":7}},
                {"id":"r2","cells":{"c~1/x":true,"c2":"=SUM(A1:A2)"}}],
            "merges":[]});
        let workbook = json!({"version":3,"sheets":[sheet],"unmanaged":"Keep this"});
        let table = crate::yaml_emit::rich_table(&workbook, "tbl-1", true, "\r\n").unwrap();
        let source = format!("# 原始题名\r\n\r\n{table}");
        let parsed = inventory::inspect(&source).unwrap();
        let (plans, slots, pending) = table_slots(&source, &parsed, 100).unwrap();
        assert_eq!(slots.len(), 3);
        assert!(pending.is_empty());
        let replies = slots.iter().zip(["结果", "样本", "在 {{z2o-inline:1}} 处拟合"])
            .map(|(slot, text)| reply(slot, text)).collect();
        let output = apply(&source, &slots, replies, None, &plans).unwrap();
        let mut expected = workbook.clone();
        expected["sheets"][0]["title"] = json!("结果");
        expected["sheets"][0]["columns"][0]["name"] = json!("样本");
        expected["sheets"][0]["rows"][0]["cells"]["c~1/x"] = json!("在 $x$ 处拟合");
        assert_eq!(output, format!("# 原始题名\r\n\r\n{}", crate::yaml_emit::rich_table(&expected, "tbl-1", true, "\r\n").unwrap()));
        assert_eq!(inventory::inspect(&output).unwrap().rich_tables[0].1, expected);
        let injected = slots.iter().zip(["结果", "=SUM(样本)", "在 {{z2o-inline:1}} 处拟合"])
            .map(|(slot, text)| reply(slot, text)).collect();
        assert!(apply(&source, &slots, injected, None, &plans).unwrap_err().to_string().contains("Unsafe formula"));
        let commented = source.replace("version: 3", "version: 3 # keep this");
        let parsed = inventory::inspect(&commented).unwrap();
        let (_, slots, pending) = table_slots(&commented, &parsed, 100).unwrap();
        assert!(slots.is_empty());
        assert_eq!(pending, [json!({"table":1,"reason":"noncanonical_yaml"})]);
    }

    #[test]
    fn rich_table_v2_keeps_bare_math_and_reports_structured_or_unsupported_text() {
        let sheet = json!({"version":2,"locked":true,"theme":"grid","footer":["Ocean waves"],
            "columns":[{"id":"a","name":"Sample"},{"id":"b","name":"x+y"},
                {"id":"c","name":"β"},{"id":"d","name":"sin((x))"}],
            "rows":[{"id":"r1","cells":{"a":"Model a=b fixed","b":false,"c":"Model sin(x) fixed"}}],"merges":[]});
        let table = crate::yaml_emit::rich_table(&sheet, "tbl-2", false, "\n").unwrap();
        let source = format!("# 原始题名\n\n{table}");
        let parsed = inventory::inspect(&source).unwrap();
        let (plans, slots, pending) = table_slots(&source, &parsed, 100).unwrap();
        assert_eq!(slots.len(), 1);
        assert_eq!(pending, [json!({"table":1,"field":"/footer","reason":"structured_text"}),
            json!({"table":1,"field":"/rows/0/cells/a","reason":"unsupported_math"}),
            json!({"table":1,"field":"/rows/0/cells/c","reason":"unsupported_math"})]);
        for injected in ["样本 x+y", "样本sin(x)", "样本sin((x))"] {
            assert!(apply(&source, &slots, vec![reply(&slots[0], injected)], None, &plans)
                .unwrap_err().to_string().contains("Changed math"));
        }
        let output = apply(&source, &slots, vec![reply(&slots[0], "样本")], None, &plans).unwrap();
        let mut expected = sheet;
        expected["columns"][0]["name"] = json!("样本");
        assert_eq!(inventory::inspect(&output).unwrap().rich_tables[0].1, expected);
    }
}
