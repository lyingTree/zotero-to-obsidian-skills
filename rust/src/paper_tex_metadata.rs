//! Mechanical byline assembly using the original TeX and first PDF page.
//! Call on the source scaffold before citations or section calls are rewritten.
//! Catalog names are positional comparison evidence for the source spelling.
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::BTreeSet, ops::Range, sync::OnceLock};

macro_rules! rx {
    ($s:literal) => {{
        static RE: OnceLock<Regex> = OnceLock::new();
        RE.get_or_init(|| Regex::new($s).unwrap())
    }};
}

pub(super) fn words(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
pub(super) fn native_text_page(page: &Value) -> bool {
    page["page_visual_required"] == false && page["ocr_whole_page"] == false
}
pub(super) fn unique<T>(mut it: impl Iterator<Item = T>, what: &str) -> Result<T> {
    let first = it.next().with_context(|| format!("Missing {what}"))?;
    ensure!(it.next().is_none(), "Ambiguous {what}");
    Ok(first)
}
pub(super) fn rect(v: &Value) -> Result<[f64; 4]> {
    let a = v
        .as_array()
        .filter(|a| a.len() == 4)
        .context("Missing PDF rectangle")?;
    let mut r = [0.; 4];
    for (x, v) in r.iter_mut().zip(a) {
        *x = v
            .as_f64()
            .filter(|n| n.is_finite())
            .context("Invalid PDF coordinate")?;
    }
    ensure!(r[0] < r[2] && r[1] < r[3], "Empty PDF rectangle");
    Ok(r)
}
pub(super) fn centered(inner: [f64; 4], outer: [f64; 4]) -> bool {
    let (x, y) = ((inner[0] + inner[2]) / 2., (inner[1] + inner[3]) / 2.);
    outer[0] <= x && x <= outer[2] && outer[1] <= y && y <= outer[3]
}
pub(super) fn source_binding(
    tex: &Value,
    layout: &Value,
    tex_sha: &str,
    pdf_sha: &str,
) -> Result<()> {
    for (v, s) in [(tex, tex_sha), (layout, pdf_sha)] {
        ensure!(
            s.len() == 64
                && s.bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                && v["source_file"]["sha256"].as_str() == Some(s),
            "Original source digest mismatch"
        );
    }
    Ok(())
}
pub(super) struct Native<'a> {
    pub lines: Vec<&'a str>,
    part: &'a str,
}
impl<'a> Native<'a> {
    pub fn read(tex: &'a Value, native: &'a str) -> Result<Self> {
        ensure!(
            tex["native_document"]["sha256"] == crate::files::digest(native.as_bytes()),
            "Expanded TeX digest mismatch"
        );
        let part = tex["main_file"]
            .as_str()
            .context("Missing TeX main member")?;
        let archive = tex["archive_files"]
            .as_array()
            .context("Missing native TeX member inventory")?;
        let expanded = tex["expanded_inputs"]
            .as_array()
            .context("Missing expanded source inventory")?;
        ensure!(
            expanded.len() == 1 && expanded[0] == part && part.ends_with(".tex"),
            "Multiple executable TeX members"
        );
        let mut members = Vec::new();
        let mut active = false;
        let mut lines = Vec::new();
        for l in native.lines() {
            if let Some(name) = l
                .strip_prefix("%% ==== ")
                .and_then(|s| s.strip_suffix(" ===="))
            {
                ensure!(
                    name == part || name.ends_with(".bib"),
                    "Unverified additional TeX member"
                );
                active = name == part;
                members.push(name);
            } else if active {
                lines.push(l)
            } else {
                ensure!(!members.is_empty(), "Unexpected bytes before native member");
            }
        }
        ensure!(
            members.len() == archive.len()
                && members
                    .iter()
                    .zip(archive)
                    .all(|(s, v)| v.as_str() == Some(*s))
                && members.iter().filter(|s| **s == part).count() == 1,
            "Ambiguous native member framing"
        );
        Ok(Self { lines, part })
    }
    pub fn bind(&self, block: &Value) -> Result<()> {
        let loc = &block["locator"];
        ensure!(loc["part"] == self.part, "Wrong source member");
        let from = loc["line_start"]
            .as_u64()
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| usize::try_from(n).ok())
            .context("Missing TeX start")?;
        let to = loc["line_end"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .context("Missing TeX end")?;
        let text = block["text"].as_str().context("Missing TeX block text")?;
        ensure!(
            from < to
                && self
                    .lines
                    .get(from..to)
                    .is_some_and(|rows| words(&rows.join("\n")) == words(text)),
            "Unbound TeX block span"
        );
        Ok(())
    }
}
pub(super) fn visible_prose(body: &str) -> Vec<String> {
    let mut display: Option<String> = None;
    crate::inventory::visible_lines(body, false)
        .map(|(line, indented)| {
            let t = line.trim();
            if let Some(end) = display.as_deref() {
                if t == end
                    || (end == r"\]" && indented.is_some_and(|s| s.trim() == end))
                    || (end.starts_with(r"\end{")
                        && t.strip_suffix("$$")
                            .is_some_and(|s| s.trim_end().ends_with(end)))
                {
                    display = None;
                }
                return String::new();
            }
            if t == "$$" || t == r"\[" || crate::validate::math_environment_open(t) {
                display = Some(if t == r"\[" {
                    r"\]".into()
                } else if t == "$$" {
                    "$$".into()
                } else {
                    rx!(r"^\$\$\\begin\{([A-Za-z]+\*?)\}")
                        .captures(t)
                        .map_or_else(|| "\0".into(), |c| format!(r"\end{{{}}}", &c[1]))
                });
                return String::new();
            }
            line
        })
        .collect()
}
pub(super) fn paragraph<'a>(
    body: &'a str,
    id: &str,
    source: &str,
    visible: &[String],
) -> Result<(Range<usize>, &'a str)> {
    ensure!(
        rx!(r"^[A-Za-z0-9-]+$").is_match(id),
        "Invalid source block ID"
    );
    let marker = format!("<!-- {id} -->");
    let start = unique(
        body.match_indices(&marker).map(|(i, _)| i),
        "source block marker",
    )?;
    ensure!(
        start == 0 || body.as_bytes()[start - 1] == b'\n',
        "Marker does not start a paragraph"
    );
    let after = body[start..]
        .strip_prefix(&marker)
        .and_then(|s| s.strip_prefix(' '))
        .context("Invalid marker")?;
    let end = after.find("\n\n").unwrap_or(after.len());
    let raw = &after[..end];
    ensure!(
        words(raw) == words(source) && !raw.contains("<!--"),
        "Source paragraph differs from scaffold"
    );
    let first = body[..start].bytes().filter(|&b| b == b'\n').count();
    for (n, s) in raw.lines().enumerate() {
        ensure!(
            visible.get(first + n).is_some_and(|v| v.trim() == s.trim()) && !s.trim().is_empty(),
            "Protected source paragraph"
        );
    }
    let pos = start + marker.len() + 1;
    Ok((pos..pos + end, raw))
}
#[derive(Debug)]
struct Author {
    name: String,
    orcid: String,
    units: Vec<u8>,
    email: Option<String>,
}
#[derive(Debug)]
struct Byline {
    authors: Vec<Author>,
    units: Vec<(u8, String)>,
}
fn valid_orcid(id: &str) -> bool {
    if !rx!(r"^[0-9]{4}-[0-9]{4}-[0-9]{4}-[0-9]{3}[0-9X]$").is_match(id) {
        return false;
    }
    let mut digits = id.bytes().filter(|&c| c != b'-');
    let sum = digits
        .by_ref()
        .take(15)
        .fold(0u32, |n, c| (n + u32::from(c - b'0')) * 2);
    let digit = (12 - sum % 11) % 11;
    digits.next()
        == Some(if digit == 10 {
            b'X'
        } else {
            b'0' + digit as u8
        })
}
fn parse_byline(raw: &str) -> Result<Byline> {
    let raw = words(raw);
    let inner = raw
        .strip_prefix(r"\author{ \large ")
        .and_then(|s| s.strip_suffix(r" } \maketitle"))
        .context("Unsupported TeX author wrapper")?;
    let (mut names, units) = inner
        .split_once(r"\\ \normalsize ")
        .context("Missing TeX affiliation boundary")?;
    let author = rx!(
        r"^([\p{L}][\p{L} .'-]*?)\\,\\orcidlink\{([0-9X-]+)\}\$\^\{([1-9](?:,[1-9])*)\}\$(?:\\footnote\{Corresponding author: \\href\{mailto:([A-Za-z0-9.+_-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,})\}\{([A-Za-z0-9.+_@-]+)\}\})?"
    );
    let mut authors = Vec::new();
    let mut seen_names = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut cited = BTreeSet::new();
    let mut mails = BTreeSet::new();
    loop {
        let c = author
            .captures(names)
            .context("Unsupported TeX author entry")?;
        ensure!(
            valid_orcid(&c[2])
                && seen_names.insert(c[1].to_string())
                && ids.insert(c[2].to_string()),
            "Invalid or duplicate author identity"
        );
        let numbers = c[3]
            .split(',')
            .map(str::parse::<u8>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ensure!(
            numbers.windows(2).all(|w| w[0] < w[1]),
            "Repeated or unordered author affiliation"
        );
        cited.extend(numbers.iter().copied());
        let email = c.get(4).map(|m| m.as_str());
        ensure!(
            email == c.get(5).map(|m| m.as_str())
                && email.is_none_or(|s| mails.insert(s.to_owned())),
            "Ambiguous corresponding email"
        );
        authors.push(Author {
            name: c[1].to_string(),
            orcid: c[2].to_string(),
            units: numbers,
            email: email.map(str::to_owned),
        });
        names = names[c.get(0).unwrap().end()..].trim_start();
        if names.is_empty() {
            break;
        }
        names = names
            .strip_prefix(',')
            .context("Unsupported author separator")?
            .trim_start();
    }
    ensure!(
        mails.len() == 1,
        "Expected a single verified corresponding author"
    );
    let mut affiliations = Vec::new();
    let mut declared = BTreeSet::new();
    for entry in units.split(r"\\") {
        let c = rx!(r"^\$\^([1-9])\$([\p{L}][\p{L}0-9,'.() -]*)$")
            .captures(entry.trim())
            .context("Unsupported affiliation text")?;
        let n = c[1].parse::<u8>()?;
        ensure!(declared.insert(n), "Duplicate affiliation definition");
        affiliations.push((n, c[2].to_owned()));
    }
    ensure!(declared == cited, "Unresolved affiliation numbers");
    Ok(Byline {
        authors,
        units: affiliations,
    })
}
pub(crate) fn assemble(
    body: &str,
    tex: &Value,
    layout: &Value,
    native: &str,
    tex_sha: &str,
    pdf_sha: &str,
    catalog_authors: &Value,
) -> Result<(String, Value)> {
    source_binding(tex, layout, tex_sha, pdf_sha)?;
    let native = Native::read(tex, native)?;
    let blocks = tex["blocks"].as_array().context("Missing TeX blocks")?;
    let source = unique(
        blocks
            .iter()
            .filter(|v| v["text"].as_str().is_some_and(|s| s.contains(r"\author"))),
        "TeX author block",
    )?;
    ensure!(
        source["kind"] == "paragraph",
        "Unexpected TeX author block kind"
    );
    native.bind(source)?;
    let id = source["id"].as_str().context("Missing TeX author ID")?;
    let raw = source["text"].as_str().context("Missing TeX author text")?;
    let byline = parse_byline(raw)?;
    let visible = visible_prose(body);
    let (span, _) = paragraph(body, id, raw, &visible)?;
    let title = unique(
        blocks.iter().filter(|b| {
            b["text"]
                .as_str()
                .is_some_and(|s| s.trim_start().starts_with(r"\title{"))
        }),
        "TeX title",
    )?;
    native.bind(title)?;
    ensure!(
        title["text"].as_str()
            == Some(
                format!(
                    r"\title{{{}}}",
                    title["plain_text"].as_str().context("Missing TeX title")?
                )
                .as_str()
            ),
        "Unsupported TeX title markup"
    );
    let first = body[..span.start].bytes().filter(|&c| c == b'\n').count();
    let h1 = unique(
        visible
            .iter()
            .take(first)
            .filter_map(|l| l.strip_prefix("# ")),
        "visible paper title",
    )?;
    ensure!(
        words(h1).eq_ignore_ascii_case(
            title["plain_text"]
                .as_str()
                .context("Missing original title")?
        ) && visible
            .iter()
            .skip(first + 1)
            .find(|l| l.starts_with('#'))
            .is_some_and(|l| l.trim() == "## Abstract"),
        "Byline outside title and abstract"
    );
    let page = unique(
        layout["pages"]
            .as_array()
            .context("Missing PDF pages")?
            .iter()
            .filter(|p| p["page"] == 1),
        "PDF first page",
    )?;
    ensure!(
        native_text_page(page),
        "PDF first page requires visual or whole-page OCR review"
    );
    let pdf = page["blocks"]
        .as_array()
        .context("Missing PDF first-page blocks")?;
    let find = |s: &str, kind: &str| {
        unique(
            pdf.iter().enumerate().filter(|(_, b)| {
                b["page"] == 1
                    && b["kind"] == kind
                    && b["garbled"] == false
                    && b["text"].as_str().is_some_and(|t| words(t) == s)
            }),
            "PDF byline evidence",
        )
    };
    let byline_text = byline
        .authors
        .iter()
        .map(|a| {
            format!(
                "{} {}{}",
                a.name,
                a.units
                    .iter()
                    .map(u8::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
                if a.email.is_some() { "∗" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let affiliation_text = byline
        .units
        .iter()
        .map(|(n, s)| format!("{n}{s}"))
        .collect::<Vec<_>>()
        .join(" ");
    let (t, title_pdf) = find(
        title["plain_text"].as_str().context("Missing title text")?,
        "heading",
    )?;
    let (n, names) = find(&byline_text, "heading")?;
    let (u, units) = find(&affiliation_text, "paragraph")?;
    let email = byline
        .authors
        .iter()
        .find_map(|a| a.email.as_deref())
        .context("Missing corresponding email")?;
    let (m, note) = find(&format!("∗Corresponding author: {email}"), "paragraph")?;
    ensure!(
        n == t + 1
            && u == n + 1
            && m > u
            && [title_pdf, names, note]
                .iter()
                .all(|b| b["visual_required"] == false),
        "Ambiguous PDF byline order or quality"
    );
    ensure!(
        units["visual_required"] == false
            || (units["visual_required"] == true && units["visual_reason"] == "page1_affiliation"),
        "Unreadable affiliations"
    );
    let uri = &layout["first_page_uri_links"];
    ensure!(
        uri["schema_version"] == 1
            && uri["page"] == 1
            && uri["coordinate_system"] == "unrotated_top_left_pt",
        "Missing original PDF URI evidence"
    );
    let name_box = rect(&names["bbox"])?;
    let note_box = rect(&note["bbox"])?;
    let mut orcids = Vec::new();
    let mut contacts = Vec::new();
    for link in uri["links"]
        .as_array()
        .context("Missing page-one URI annotations")?
    {
        ensure!(link["page"] == 1, "Wrong-page URI evidence");
        let b = rect(&link["bbox"])?;
        let url = link["uri"].as_str().context("Missing URI")?;
        if centered(b, name_box) {
            orcids.push((b, url));
        }
        if centered(b, note_box) {
            contacts.push(url);
        }
    }
    orcids.sort_by(|a, b| a.0[0].total_cmp(&b.0[0]));
    ensure!(
        orcids.len() == byline.authors.len()
            && orcids.windows(2).all(|w| w[0].0[2] < w[1].0[0])
            && orcids
                .iter()
                .zip(&byline.authors)
                .all(|((_, url), a)| *url == format!("https://orcid.org/{}", a.orcid))
            && contacts.len() == 1
            && contacts[0] == format!("mailto:{email}"),
        "First-page URI positions do not prove TeX byline"
    );
    let authors = byline
        .authors
        .iter()
        .map(|a| {
            let name = crate::render::inline_literal(&a.name);
            let name = a
                .email
                .as_ref()
                .map_or_else(|| name.clone(), |e| format!("[{name}](mailto:{e})"));
            let mut indices = a
                .units
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(",");
            if a.email.is_some() {
                indices.push_str(r",\ast");
            }
            format!(
                "{name}${{}}^{{{indices}}}$ [{}](https://orcid.org/{})",
                a.orcid, a.orcid
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let affiliations = byline
        .units
        .iter()
        .map(|(n, s)| format!("${{}}^{{{n}}}${}", crate::render::inline_literal(s)))
        .collect::<Vec<_>>()
        .join("  \n");
    let mut output = body.to_owned();
    // A source marker gets its own line so the correspondence audit can read the author line.
    output.replace_range(
        span.start - 1..span.end,
        &format!("\n{authors}\n\n{affiliations}"),
    );
    let catalog = catalog_authors.as_array();
    let mut comparison = Vec::new();
    for i in 0..byline.authors.len().max(catalog.map_or(0, Vec::len)) {
        let source = byline.authors.get(i).map(|a| a.name.as_str());
        let entry = catalog.and_then(|a| a.get(i));
        let catalog_name = entry.and_then(Value::as_str);
        let status = match (source, catalog_name) {
            (Some(a), Some(b)) if a == b => "same_spelling",
            (Some(_), Some(_)) => "different_spelling",
            (_, None) if entry.is_some() => "unreadable_catalog_entry",
            (None, _) => "catalog_only",
            _ => "missing_catalog_entry",
        };
        let mut evidence=json!({"position":i+1,"source_name":source,"catalog_name":catalog_name,"status":status});
        if let Some(value)=entry.filter(|v|!v.is_string()) {evidence["catalog_value"]=value.clone();}
        comparison.push(evidence);
    }
    Ok((
        output,
        json!({"block_id":id,"tex_sha256":tex_sha,"pdf_sha256":pdf_sha,"author_block":names["id"],"corresponding_block":note["id"],
        "affiliation_block":units["id"],"affiliation_visual_required":units["visual_required"],"affiliation_visual_reason":units["visual_reason"],
        "author_uri_rectangles":orcids.iter().map(|(r,_)|r).collect::<Vec<_>>(),
        "catalog_authors":{"basis":"original_position","catalog_list_available":catalog.is_some(),"entries":comparison}}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    const HEADER: &str = r"\author{ \large Dilan Karaguler\,\orcidlink{0000-0002-4632-337X}$^{1}$\footnote{Corresponding author: \href{mailto:karagule@msu.edu}{karagule@msu.edu}} , Guo-Wei Wei\,\orcidlink{0000-0001-8132-5998}$^{1,2,3}$\\ \normalsize $^1$Math\\ $^2$Science\\ $^3$Engineering } \maketitle";
    #[test]
    fn author_consumes_notes_and_affiliations() {
        let a = parse_byline(HEADER).unwrap();
        assert_eq!(a.authors[0].email.as_deref(), Some("karagule@msu.edu"));
        assert_eq!(a.authors[1].units, vec![1, 2, 3]);
        assert_eq!(a.units.len(), 3);
        for invalid in [
            HEADER.replace("337X", "3371"),
            HEADER.replace("href{mailto:karagule", "href{mailto:other"),
            HEADER.replace("$^2$", "$^3$"),
            HEADER.replace(" ,", " Extra ,"),
        ] {
            assert!(parse_byline(&invalid).is_err())
        }
    }
    #[test]
    fn duplicate_or_hidden_para_is_pending() {
        for body in [
            "~~~\n<!-- x --> Data\n~~~",
            "<!-- x --> Data\n\n<!-- x --> Data",
            "\\[\n<!-- x --> Data\n\\]",
        ] {
            assert!(paragraph(body, "x", "Data", &visible_prose(body)).is_err());
        }
    }
    #[test]
    fn original_first_page_native_ids_and_uri_positions_are_required() {
        let native = format!("%% ==== main.tex ====\n\\title{{Study}}\n{HEADER}\n");
        let source = "a".repeat(64);
        let pdf = "b".repeat(64);
        let row = |id: &str, kind: &str, text: &str, n: usize| {
            json!({"id":id,"kind":kind,"text":text,
            "locator":{"part":"main.tex","line_start":n,"line_end":n}})
        };
        let mut title = row("t", "paragraph", r"\title{Study}", 1);
        title["plain_text"] = json!("Study");
        let tex = json!({"source_file":{"sha256":source},"main_file":"main.tex","archive_files":["main.tex"],"expanded_inputs":["main.tex"],
            "correspondence_notes":[{"text":"Corresponding author: karagule@msu.edu","emails":["karagule@msu.edu"],"line":2}],
            "native_document":{"sha256":crate::files::digest(native.as_bytes())},"blocks":[title,row("a","paragraph",HEADER,2)]});
        let block = |id: &str, k: &str, s: &str, y: u64| json!({"id":id,"page":1,"kind":k,"text":s,"bbox":[10,y,200,y+10],"garbled":false,"visual_required":false});
        let mut units = block("units", "paragraph", "1Math 2Science 3Engineering", 30);
        units["visual_required"] = json!(true);
        units["visual_reason"] = json!("page1_affiliation");
        let uri = |url: &str, x: u64, y: u64| json!({"page":1,"uri":url,"bbox":[x,y,x+6,y+6]});
        let layout = json!({"source_file":{"sha256":pdf},"pages":[{"page":1,"page_visual_required":false,"ocr_whole_page":false,"blocks":[block("title","heading","Study",8),
            block("names","heading","Dilan Karaguler 1∗, Guo-Wei Wei 1,2,3",20),units,block("mail","paragraph","∗Corresponding author: karagule@msu.edu",90)]}],
            "first_page_uri_links":{"schema_version":1,"page":1,"coordinate_system":"unrotated_top_left_pt","links":[
                uri("https://orcid.org/0000-0002-4632-337X",50,21),uri("https://orcid.org/0000-0001-8132-5998",140,21),uri("mailto:karagule@msu.edu",75,91)]}});
        let body = format!("# Study\n\n<!-- a --> {HEADER}\n\n## Abstract\n\nText");
        let catalog = json!(["Dilan Karagüler", "Guo-Wei Wei",{"name":"archive entry"}]);
        let run = |layout: &Value| assemble(&body, &tex, layout, &native, &source, &pdf, &catalog);
        let (md, evidence) = run(&layout).unwrap();
        assert_eq!(evidence["catalog_authors"]["entries"][2]["status"],"unreadable_catalog_entry");
        assert_eq!(evidence["catalog_authors"]["entries"][2]["catalog_value"],catalog[2]);
        assert!(md.contains("<!-- a -->\n[Dilan Karaguler]"));
        assert!(md.contains("); Guo-Wei Wei"));
        assert_eq!(
            evidence["catalog_authors"]["entries"][0]["status"],
            "different_spelling"
        );
        assert_eq!(
            evidence["catalog_authors"]["entries"][0]["source_name"],
            "Dilan Karaguler"
        );
        assert_eq!(
            evidence["catalog_authors"]["entries"][0]["catalog_name"],
            "Dilan Karagüler"
        );
        let (checks, _) = crate::tex_source::check_structure_with_diagrams(
            &tex,
            &md,
            &crate::inventory::inspect(&md).unwrap(),
            &Default::default(),
        );
        assert!(checks
            .iter()
            .any(|c| c["code"] == "CORRESPONDENCE_NOTE" && c["status"] == "pass"));
        assert!(md.contains("[Dilan Karaguler](mailto:karagule@msu.edu)"));
        assert!(md.contains("1,2,3"));
        assert!(md.contains("Engineering"));
        assert_eq!(evidence["affiliation_visual_required"], true);
        let mut swapped = layout.clone();
        swapped["first_page_uri_links"]["links"][0]["bbox"] = json!([165, 21, 171, 27]);
        assert!(run(&swapped).is_err());
        let mut old = layout.clone();
        old.as_object_mut().unwrap().remove("first_page_uri_links");
        assert!(run(&old).is_err());
        for flag in ["ocr_whole_page", "page_visual_required"] {
            let mut bad = layout.clone();
            bad["pages"][0][flag] = json!(true);
            assert!(run(&bad).is_err());
            bad["pages"][0].as_object_mut().unwrap().remove(flag);
            assert!(run(&bad).is_err());
        }
        assert!(assemble(&body, &tex, &layout, &native, &pdf, &source, &catalog).is_err());
    }
}
