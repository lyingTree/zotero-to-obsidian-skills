use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::{check_ledger, path, pdf_layout, pipeline, user_profile};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema_version: u64,
    project_root: PathBuf,
    skill_root: PathBuf,
    run_id: String,
    item_key: Option<String>,
    query: Option<String>,
    attachment_key: Option<String>,
    storage_root: Option<PathBuf>,
    local_tex: Option<PathBuf>,
    local_tex_sha256: Option<String>,
    #[serde(default)]
    diagram_confirmations: Vec<crate::paper_diagrams::DiagramConfirmation>,
    video_attachment_key: Option<String>,
    #[serde(default)]
    require_staged_media: bool,
}

fn is_pdf_attachment(attachment: &Value) -> bool {
    attachment["local"]["detected_signature"] == "pdf"
        || attachment["declared_mime"].as_str().is_some_and(|mime| mime.eq_ignore_ascii_case("application/pdf"))
        || attachment["filename"].as_str().is_some_and(|name| {
            name.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("pdf"))
        })
}

fn resource_directory(work: &Path) -> Result<PathBuf> {
    let resource_root = work.join("output").join("assets");
    pipeline::ensure_outside_vault(&resource_root.join("probe"))?;
    std::fs::create_dir_all(&resource_root)?;
    ensure!(crate::files::canonical(&resource_root)? == resource_root, "Linked paper resource root");
    Ok(resource_root)
}

// Stage only crops from this run's PDF and immutable preparation receipt.
fn stage_crops(work: &Path, root: &Path, naming: &Value, pdf: &Value, report: &Value) -> Result<Vec<Value>> {
    ensure!(report["work_dir"] == crate::path_text(work)?, "Crop receipt belongs to a different run");
    let bucket = naming["suggested_asset_bucket_relative"].as_str().context("Missing crop bucket")?;
    let assets = naming["assets_relative"].as_str().context("Missing media root")?;
    ensure!(bucket.strip_prefix(assets).is_some_and(|tail| tail.starts_with('/')),
        "Crop bucket is outside the selected media root");
    let mut staged = Vec::new();
    for batch in report["crops"].as_array().context("Missing crop batches in preparation receipt")? {
        ensure!(batch["status"] == "ok" && batch["source_file"]["sha256"] == pdf["sha256"],
            "Crop batch does not match the selected PDF");
        for item in batch["items"].as_array().context("Missing crop items")? {
            let binding = &item["asset"];
            let source = crate::files::canonical(&path(&binding["path"])?)?;
            ensure!(source.starts_with(work.join("crops")), "Crop source is outside the run's crop directory");
            let name = source.file_name().and_then(|name| name.to_str()).context("Invalid crop filename")?;
            ensure!(name.ends_with(".png"), "Expected a rendered PNG");
            let relative = format!("{bucket}/{name}");
            let destination = crate::vault_publish::target(root, &relative, false)?;
            let (bytes, actual) = crate::files::read_bound(&source)?;
            ensure!(actual["sha256"] == binding["sha256"], "Rendered crop changed before staging");
            std::fs::create_dir_all(destination.parent().context("Missing crop destination parent")?)?;
            crate::vault_publish::target(root, &relative, false)?;
            pipeline::publish(&destination, &bytes)?;
            let staged_binding = check_ledger::bind_file(&destination)?;
            ensure!(staged_binding["sha256"] == binding["sha256"], "Staged crop differs from its PDF crop receipt");
            let priority = batch["priority_visual_review"].as_array().into_iter().flatten()
                .any(|entry| entry["index"] == item["index"]);
            staged.push(json!({"label":item["label"], "page":item["page"], "relative_path":relative,
                "asset":staged_binding, "priority_visual_review":priority}));
        }
    }
    Ok(staged)
}

fn pdf_video_placement(lines: &[&str], visible: &[String], math_lines: &[bool], asset: &Value, declarations: &Value, review: &Value) -> Result<(usize, String, String, String)> {
    let title = asset["source_title"].as_str().context("missing_video_source_title")?;
    let title_pattern = regex::Regex::new(r"(?i)^video supplement s([1-9][0-9]*)$")?;
    let number = title_pattern.captures(title.trim()).and_then(|hit| hit.get(1)).context("missing_video_source_number")?.as_str();
    let ordinal = number.parse::<u64>().context("invalid_video_source_number")?;
    let token = regex::Regex::new(r"(?i)^video supplement s[1-9][0-9]*\b")?;
    let ids = regex::Regex::new(r"(?i)\bs([1-9][0-9]*)\b")?;
    let range = regex::Regex::new(r"(?i)\bs([1-9][0-9]*)\s*[-–—]\s*s?([1-9][0-9]*)\b")?;
    let mut matches = declarations.as_array().context("missing_supplementary_declarations")?.iter()
        .filter(|declaration| declaration["kind"] == "video" && declaration["statement"].as_str()
            .is_some_and(|statement| ids.captures_iter(statement).any(|hit| &hit[1] == number)
                || range.captures_iter(statement).any(|hit| {
                    hit[1].parse::<u64>().ok().zip(hit[2].parse::<u64>().ok()).is_some_and(|(first, last)|
                        (first.min(last)..=first.max(last)).contains(&ordinal))
                })));
    let declaration = matches.next().context("missing_video_declaration")?;
    ensure!(matches.next().is_none(), "ambiguous_video_declaration");
    let id = declaration["source_block"].as_str().filter(|id| !id.is_empty()).context("missing_video_source_block")?;
    let page = id.rsplit_once("-p").and_then(|(_, tail)| tail.split_once("-b"))
        .and_then(|(page, _)| page.parse::<u64>().ok()).context("missing_video_source_page")?;
    ensure!(!pdf_review_required(review, page, id)?, "video_declaration_needs_visual_review");
    let statement = declaration["statement"].as_str().context("missing_video_statement")?;
    ensure!(ids.captures_iter(statement).all(|hit| &hit[1] == number) && !range.is_match(statement),
        "ambiguous_video_declaration_number");
    let visible_statement = crate::validate::mask_delimited(statement, '$');
    ensure!(token.find(visible_statement.trim_start()).is_some_and(|hit| hit.as_str().eq_ignore_ascii_case(title.trim())),
        "missing_visible_video_title");
    let marker = format!("<!-- {id} -->");
    let mut matching_lines = lines.iter().enumerate().filter_map(|(index, line)|
        line.strip_prefix(marker.as_str()).map(|body| (index, body.trim())));
    let (index, body) = matching_lines.next().context("missing_video_declaration_line")?;
    ensure!(matching_lines.next().is_none(), "video_declaration_marker_not_unique");
    let (label, original) = body.split_once(['.', ':', '：']).context("missing_video_label_separator")?;
    ensure!(label.eq_ignore_ascii_case("Video supplement") && original.trim() == statement
        && visible.get(index).is_some_and(|line| line.trim() == body), "video_declaration_text_changed");
    ensure!(!math_lines[index], "video_declaration_in_math");
    let target = asset["relative_path"].as_str().context("missing_video_target")?;
    ensure!(target.ends_with(".mp4") && !target.contains(['[', ']', '|', '#', '%', '\r', '\n']), "unsupported_video_target");
    let line = lines[index];
    let newline = if line.ends_with("\r\n") { "\r\n" } else { "\n" };
    let anchor = format!("mov-s{number}");
    let text = format!("{}{newline}{newline}![[{target}]] ^{anchor}{newline}", line.trim_end_matches(['\r','\n']));
    Ok((index, text, id.to_owned(), anchor))
}

fn pdf_review_required(review: &Value, page: u64, id: &str) -> Result<bool> {
    let regions = review["regions"].as_array().context("Missing PDF visual regions")?;
    let items = review["visual_required_items"].as_array().context("Missing PDF visual review items")?;
    let affects = |source_page: &Value, block: &Value| source_page.as_u64() == Some(page)
        && block.as_str().is_some_and(|block| block == id || block.ends_with("-page"));
    Ok(regions.iter().any(|region| region["visual_required"] == true && affects(&region["page"], &region["block_id"]))
        || items.iter().any(|item| affects(&item["page"], &item["id"])))
}

fn pdf_source_scaffold(source: &str, candidates: &Value, staged: &Value, review: &Value, declarations: &Value) -> Result<(String, Value)> {
    let lines: Vec<_> = source.split_inclusive('\n').collect();
    let mut markers = BTreeMap::<&str, Vec<usize>>::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(id) = line.trim_end_matches(['\r', '\n']).strip_prefix("<!-- ").and_then(|line| line.strip_suffix(" (caption) -->")) {
            markers.entry(id).or_default().push(index);
        }
    }
    let inventory = crate::inventory::inspect(source)?;
    let visible = crate::inventory::visible(&source.replace("\r\n", "\n"), false);
    let mut open_math = false;
    let math_lines: Vec<_> = visible.iter().map(|line| {
        let opening = line.trim() == "$$" || crate::validate::math_environment_open(line);
        let closing = line.trim() == "$$" || crate::validate::math_environment_close(line);
        let inside = open_math || opening;
        open_math = if open_math { !closing } else { opening };
        inside
    }).collect();
    let mut replacements = BTreeMap::new();
    let mut pending = Vec::new();
    let mut placed = Vec::new();
    let candidates = candidates.as_array().context("Missing PDF figure candidates")?;
    let staged = staged.as_array().context("Missing staged PDF media")?;
    for asset in staged {
        let label = asset["label"].as_str().context("Missing staged media label")?;
        let target = asset["relative_path"].as_str().context("Missing staged media path")?;
        let outcome = (|| -> Result<(usize, String, String, String, usize)> {
            if label == "video" {
                ensure!(staged.iter().filter(|row| row["label"] == "video").count() == 1, "ambiguous_staged_video");
                let (index, text, id, anchor) = pdf_video_placement(&lines, &visible, &math_lines, asset, declarations, review)?;
                ensure!(!inventory.anchors.keys().any(|existing| existing.eq_ignore_ascii_case(&anchor))
                    && !replacements.contains_key(&index), "duplicate_video_anchor");
                return Ok((index, text, id, anchor, 0));
            }
            let number = label.strip_prefix("fig").filter(|number| !number.is_empty()
                && number.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
                .context("no_pdf_caption_binding")?;
            ensure!(asset["priority_visual_review"] == false, "crop_needs_visual_review");
            let count = staged.iter().filter(|row| row["label"].as_str().is_some_and(|other| other.eq_ignore_ascii_case(label))).count();
            ensure!(count == 1, "ambiguous_staged_label");
            let mut matching = candidates.iter().filter(|row| row["suggested_fig_id"] == label);
            let candidate = matching.next().context("missing_caption_candidate")?;
            ensure!(matching.next().is_none() && candidate["page"] == asset["page"], "ambiguous_caption_candidate");
            ensure!(candidate["confidence"] == "high", "caption_needs_visual_review");
            let id = candidate["block_id"].as_str().context("missing_caption_block_id")?;
            let page = candidate["page"].as_u64().context("missing_caption_page")?;
            ensure!(!pdf_review_required(review, page, id)?, "caption_needs_visual_review");
            let indices = markers.get(id).filter(|indices| indices.len() == 1).context("caption_marker_not_unique")?;
            let visual_marker = format!("<!-- VISUAL_REQUIRED: {id} |");
            ensure!(!indices[0].checked_sub(1).and_then(|index| lines.get(index)).is_some_and(|line| line.starts_with(&visual_marker)),
                "caption_needs_visual_review");
            let caption = candidate["caption_text"].as_str().context("missing_caption_text")?.trim();
            let expected = format!("**{caption}**");
            let index = indices[0] + 1;
            let line = lines.get(index).context("missing_caption_line")?;
            ensure!(line.trim_end_matches(['\r', '\n']) == expected, "caption_text_changed");
            ensure!(visible.get(index).is_some_and(|line| line == &expected) && !math_lines[index], "caption_not_visible");
            let anchor = format!("fig-{number}");
            ensure!(!inventory.anchors.keys().any(|existing| existing.eq_ignore_ascii_case(&anchor))
                && !replacements.contains_key(&index), "duplicate_caption_anchor");
            let newline = if line.ends_with("\r\n") { "\r\n" } else { "\n" };
            let text = crate::figures::build(&json!([{"target":target,"alt":""}]), &expected, &anchor, newline)?;
            Ok((index, text, id.to_owned(), anchor, 2))
        })();
        match outcome {
            Ok((index, text, id, anchor, embed_offset)) => {
                replacements.insert(index, text);
                placed.push((embed_offset, json!({"label":label,"block_id":id,"anchor":anchor,"asset":asset["asset"],"relative_path":target})));
            }
            Err(error) => pending.push(json!({"label":label,"relative_path":target,"reason":error.to_string()})),
        }
    }
    for candidate in candidates {
        if !candidate["suggested_fig_id"].is_string() || !staged.iter().any(|asset|
            asset["label"] == candidate["suggested_fig_id"] && asset["page"] == candidate["page"])
        {
            pending.push(json!({"label":candidate["suggested_fig_id"],"block_id":candidate["block_id"],
                "page":candidate["page"],"reason":"no_staged_crop"}));
        }
    }
    let mut scaffold = String::with_capacity(source.len());
    for (index, line) in lines.iter().enumerate() {
        if let Some(replacement) = replacements.get(&index) {
            scaffold.push_str(replacement);
        } else {
            scaffold.push_str(line);
        }
    }
    if !placed.is_empty() {
        let observed = crate::inventory::inspect(&scaffold)?;
        let complete = placed.iter().all(|(offset, row)| {
            let anchor = row["anchor"].as_str().and_then(|anchor| observed.anchors.get(anchor));
            anchor.and_then(|line| line.checked_sub(*offset)).is_some_and(|image_line|
                observed.resources.iter().any(|(href, line, _)| *line == image_line &&
                    percent_encoding::percent_decode_str(href).decode_utf8().is_ok_and(|href| row["relative_path"] == href.as_ref())))
        });
        if !complete {
            for (_, mut row) in placed.drain(..) {
                row["reason"] = json!("placement_not_visible");
                pending.push(row);
            }
            scaffold = source.to_owned();
        }
    }
    Ok((scaffold, json!({"source":"pdf","placed_media":placed.into_iter().map(|(_, row)| row).collect::<Vec<_>>(),"pending_media":pending})))
}

fn mp4_box(bytes: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let length = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?);
    let kind = bytes.get(4..8)?;
    let (header, size) = match length {
        0 => (8, bytes.len()),
        1 => (16, usize::try_from(u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?)).ok()?),
        n => (8, n as usize),
    };
    Some((kind, bytes.get(header..size)?, bytes.get(size..)?))
}

fn mp4_boxes(mut bytes: &[u8]) -> Option<Vec<(&[u8], &[u8])>> {
    let mut boxes = Vec::new();
    while !bytes.is_empty() {
        let (kind, payload, remaining) = mp4_box(bytes)?;
        boxes.push((kind, payload));
        bytes = remaining;
    }
    Some(boxes)
}

fn has_mp4_video(bytes: &[u8]) -> Option<()> {
    let boxes = mp4_boxes(bytes)?;
    let (kind, brands) = *boxes.first()?;
    if kind != b"ftyp" || brands.len() < 8 || brands.len() % 4 != 0
        || !brands[..4].chunks_exact(4).chain(brands[8..].chunks_exact(4))
            .any(|brand| [b"isom", b"iso2", b"mp41", b"mp42", b"avc1"]
                .iter().any(|known| brand == known.as_slice()))
        || !boxes.iter().any(|(kind, data)| *kind == b"mdat" && !data.is_empty())
    { return None; }
    let movie = boxes.iter().find(|(kind, _)| *kind == b"moov")?.1;
    for (_, track) in mp4_boxes(movie)?.into_iter().filter(|(kind, _)| *kind == b"trak") {
        for (_, media) in mp4_boxes(track)?.into_iter().filter(|(kind, _)| *kind == b"mdia") {
            if mp4_boxes(media)?.into_iter().any(|(kind, handler)| kind == b"hdlr" && handler.get(8..12) == Some(b"vide".as_slice())) {
                return Some(());
            }
        }
    }
    None
}

fn stage_video(root: &Path, naming: &Value, attachment: &Value) -> Result<Value> {
    let bucket = naming["suggested_asset_bucket_relative"].as_str().context("Missing video bucket")?;
    let assets = naming["assets_relative"].as_str().context("Missing media root")?;
    ensure!(bucket.strip_prefix(assets).is_some_and(|tail| tail.starts_with('/')),
        "Video bucket is outside the selected media root");
    let binding = &attachment["local"]["file"];
    let source = path(&binding["path"])?;
    ensure!(source.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("mp4")),
        "Expected a local MP4 attachment");
    let (bytes, actual) = crate::files::read_bound(&source)?;
    ensure!(actual["sha256"] == binding["sha256"], "Video attachment changed during staging");
    ensure!(has_mp4_video(&bytes).is_some(), "Expected an MP4 container with video media");
    let key = attachment["key"].as_str().context("Missing video attachment key")?;
    let relative = format!("{bucket}/video-{key}.mp4");
    let destination = crate::vault_publish::target(root, &relative, false)?;
    std::fs::create_dir_all(destination.parent().context("Missing video destination parent")?)?;
    crate::vault_publish::target(root, &relative, false)?;
    pipeline::publish(&destination, &bytes)?;
    let staged_binding = check_ledger::bind_file(&destination)?;
    ensure!(staged_binding["sha256"] == binding["sha256"], "Staged video differs from its Zotero attachment");
    Ok(json!({"label":"video","attachment_key":key,"relative_path":relative,
        "source_title":attachment["title"],"asset":staged_binding,"priority_visual_review":false}))
}

/// Resolve one Zotero item and its main PDF, then prepare and crop it in process.
/// Explicitly ambiguous configuration and attachments are returned before creating a run.
pub fn prepare(input: &Value) -> Result<Value> {
    let request: Request = serde_json::from_value(input.clone())?;
    ensure!(request.schema_version == 1, "Unsupported prepare-item request version");
    ensure!(request.item_key.is_some() ^ request.query.is_some(), "Supply exactly one of item_key or query");
    let clock = std::time::Instant::now();
    let preflight = user_profile::preflight(
        Some(&request.skill_root), request.query.as_deref(), request.item_key.as_deref(),
        request.storage_root.as_deref(), false,
    )?;
    let item = &preflight["item_inspection"];
    if item["item_key"].is_null() {
        return Ok(json!({"schema_version":1,"status":"item_required","search":preflight["search"],
            "inspection_error":preflight["item_inspection_error"],"zotero_probe":preflight["zotero_probe"]}));
    }
    let config = &preflight["config_selection"];
    if config["status"] != "selected"
        || preflight["asset_selection"]["requires_user_confirmation"] != false
        || preflight["note_root_selection"]["requires_user_confirmation"] != false
    {
        return Ok(json!({"schema_version":1,"status":"configuration_required","config_selection":config,
            "asset_selection":preflight["asset_selection"],"note_root_selection":preflight["note_root_selection"]}));
    }
    let attachments: Vec<_> = item["attachments"].as_array().into_iter().flatten()
        .filter(|attachment| is_pdf_attachment(attachment)).collect();
    let selected: Vec<_> = attachments.iter().copied().filter(|attachment| {
        request.attachment_key.as_deref().is_none_or(|key| attachment["key"].as_str() == Some(key))
    }).collect();
    let [attachment] = selected.as_slice() else {
        return Ok(json!({"schema_version":1,"status":"pdf_selection_required",
            "requested_attachment_key":request.attachment_key,
            "candidates":attachments.iter().map(|row| json!({
                "key":row["key"],"filename":row["filename"],"title":row["title"],
                "availability":row["local"]["availability"],"format_validity":row["local"]["format_validity"]
            })).collect::<Vec<_>>()}));
    };
    let local = &attachment["local"];
    if local["availability"] != "readable" || local["format_validity"]["status"] != "parsed"
        || local["format_validity"]["format"] != "pdf"
    {
        return Ok(json!({"schema_version":1,"status":"pdf_unavailable",
            "attachment_key":attachment["key"],"local":local}));
    }
    let binding = &attachment["local"]["file"];
    let pdf = path(&binding["path"])?;
    let sha = binding["sha256"].as_str().context("Selected PDF has no recorded SHA-256")?;
    let glossary = path(&config["glossary"]["path"])?;
    let tex = if let Some(local) = &request.local_tex {
        ensure!(local.is_file(), "Specified TeX source is not a local file");
        json!(crate::path_text(local)?)
    } else if user_profile::arxiv_tex_enabled(Some(&preflight["profile"])) {
        item["arxiv_id"].clone()
    } else {
        Value::Null
    };
    let naming = &preflight["naming_plan"];
    let tex_binding = request.local_tex.as_deref().map(check_ledger::bind_file).transpose()?;
    if let Some(expected) = request.local_tex_sha256.as_deref() {
        ensure!(tex_binding.as_ref().and_then(|binding| binding["sha256"].as_str()) == Some(expected),
            "Specified local TeX source does not match the expected SHA-256");
    }
    let video = request.video_attachment_key.as_deref().map(|key| {
        let mut found = item["attachments"].as_array().into_iter().flatten()
            .filter(|row| row["key"] == key);
        let entry = found.next().context("Video key is not attached to the selected paper")?;
        ensure!(found.next().is_none() && entry["local"]["availability"] == "readable",
            "Video attachment is not uniquely readable");
        Ok::<_, anyhow::Error>(entry)
    }).transpose()?;
    let glossary_binding = check_ledger::bind_file(&glossary)?;
    let intent = json!({"schema_version":1,"sha256":crate::render::canonical(&json!([
        input, item, naming, preflight["note_root_selection"],
        preflight["profile"]["paths"]["obsidian_vault_root"], tex, tex_binding, glossary_binding
    ]))});
    let (workspace, _lock) = user_profile::prepare_stage_workspace(
        &request.project_root, &request.run_id,
        naming["year_token"].as_str().context("Missing paper year")?,
        naming["attachment_first_author"].as_str().context("Missing paper author")?,
        naming["title_bucket"].as_str().context("Missing paper bucket")?,
        &intent,
    )?;
    let work = crate::files::canonical(&path(&workspace["work_dir"])?)?;
    let resource_root = resource_directory(&work)?;
    let preflight_ms = clock.elapsed().as_millis();
    let result_path = work.join("prepare-result.json");
    let context_path = work.join("paper-context.json");
    let saved_context = if context_path.try_exists()? {
        ensure!(crate::files::canonical(&context_path)? == context_path, "Linked saved paper context");
        Some(pipeline::read_json(&context_path)?)
    } else { None };
    let prepared = if let Some(saved) = &saved_context {
        ensure!(crate::files::canonical(&result_path)? == result_path, "Linked saved preparation receipt");
        let binding = check_ledger::bind_file(&result_path)?;
        ensure!(saved["prepare_result"] == binding, "Saved preparation receipt changed");
        let prepared = read_bound(&binding)?;
        verify_prepared_file(&work, &prepared["receipt"])?;
        let report = read_bound(&prepared["receipt"])?;
        ensure!(report["work_dir"] == crate::path_text(&work)?
            && report["pdf_layout"]["source_file"]["sha256"] == sha,
            "Saved preparation belongs to a different source");
        for key in ["pdf_clean_markdown","tex_clean_markdown","tex_structure","tex_table_fragments","source_scaffold"] {
            if !prepared[key].is_null() { verify_prepared_file(&work, &prepared[key])?; }
        }
        for media in prepared["staged_media"].as_array().into_iter().flatten() {
            verify_prepared_file(&work, &media["asset"])?;
        }
        for crop in report["crops"].as_array().into_iter().flatten() {
            if !crop["contact_sheet"]["asset"].is_null() {
                verify_prepared_file(&work, &crop["contact_sheet"]["asset"])?;
            }
            for item in crop["items"].as_array().into_iter().flatten() {
                verify_prepared_file(&work, &item["asset"])?;
            }
        }
        let mut prepared = prepared;
        prepared["source_scaffold_assembly"] = scaffold_assembly_status(&prepared);
        prepared
    } else {
        let mut prepared = pdf_layout::prepare_paper_and_crops(pdf_layout::PreparePaperOptions {
            pdf_path: Some(&pdf), tex_target: (!tex.is_null()).then_some(&tex), work_dir: &work,
            glossary_path: Some(&glossary), render_pages: "auto", dpi: 150, expected_pdf_sha256: Some(sha),
            arxiv_timeout_seconds: 15,
        }, true, true)?;
        let report = read_bound(&prepared["receipt"])?;
        let regions_binding = &report["pdf_layout"]["visual_review_regions"];
        verify_prepared_file(&work, regions_binding)?;
        let regions = read_bound(regions_binding)?;
        ensure!(regions["source_file"]["sha256"] == sha && regions["figure_candidates"] == report["figure_candidates"],
            "PDF caption candidates differ from their source regions receipt");
        let mut media = stage_crops(&work, &resource_root, naming, binding, &report)?;
        ensure!(request.diagram_confirmations.is_empty() || !prepared["tex_structure"].is_null(),
            "A confirmed diagram needs a prepared TeX source");
        if let Some(video) = video {
            media.push(stage_video(&resource_root, naming, video)?);
        }
        if request.require_staged_media {
            let mut labels = std::collections::BTreeSet::new();
            for item in &media {
                let label = item["label"].as_str().context("Missing required media label")?;
                ensure!(labels.insert(label), "Ambiguous required media label: {label}");
            }
            prepared["required_media"] = json!(media.iter().map(|item| &item["relative_path"]).collect::<Vec<_>>());
        }
        prepared["staged_media"] = json!(media);
        if !prepared["tex_structure"].is_null() {
            let structure = crate::tex_source::bound_structure(&prepared["tex_structure"], &work)?;
            if let Some(binding) = &tex_binding {
                ensure!(structure["source_file"]["sha256"] == binding["sha256"],
                    "Prepared TeX structure does not match the selected archive");
            }
            let fragments = crate::tex_source::source_table_fragments(&structure);
            let fragment_path = work.join("tex-table-fragments.json");
            pipeline::publish(&fragment_path, &serde_json::to_vec(&fragments)?)?;
            prepared["tex_table_fragments"] = check_ledger::bind_file(&fragment_path)?;
            let scaffold_path = work.join("source-scaffold-v7.md");
            let (mut scaffold, mut assembly) = crate::tex_source::source_assembly_scaffold(&structure, &fragments);
            let mut diagrams = Vec::new();
            let mut ids = std::collections::BTreeSet::new();
            for confirmation in &request.diagram_confirmations {
                ensure!(ids.insert(&confirmation.block_id),"Duplicate diagram confirmation");
                let row = crate::paper_diagrams::stage(confirmation,&structure,&pdf,sha,&resource_root,naming)?;
                scaffold = crate::paper_diagrams::embed(&scaffold,&structure,&row)?;
                media.push(row.clone());
                diagrams.push(row);
            }
            if !diagrams.is_empty() {
                let pending = assembly["pending_display_math"].as_array_mut().context("Missing display math inventory")?;
                for row in &diagrams {
                    ensure!(pending.iter().filter(|entry| entry["id"]==row["block_id"]).count()==1,
                        "Confirmed diagram is not a unique pending equation");
                    pending.retain(|entry| entry["id"]!=row["block_id"]);
                }
                assembly["confirmed_diagram_count"]=json!(diagrams.len());
                prepared["confirmed_diagrams"]=json!(diagrams);
                prepared["staged_media"]=json!(media);
                if request.require_staged_media {
                    prepared["required_media"]=json!(media.iter().map(|item| &item["relative_path"]).collect::<Vec<_>>());
                }
            }
            pipeline::publish(&scaffold_path, scaffold.as_bytes())?;
            prepared["source_scaffold"] = check_ledger::bind_file(&scaffold_path)?;
            prepared["source_scaffold_assembly"] = assembly;
        } else if !prepared["pdf_clean_markdown"].is_null() {
            let clean = &prepared["pdf_clean_markdown"];
            let source_path = crate::files::canonical(&path(&clean["path"])?)?;
            ensure!(source_path.starts_with(&work), "PDF clean source is outside the run workspace");
            let (bytes, actual) = crate::files::read_bound(&source_path)?;
            ensure!(actual["sha256"] == clean["sha256"], "PDF clean source changed before assembly");
            let (scaffold, assembly) = pdf_source_scaffold(std::str::from_utf8(&bytes)?,
                &report["figure_candidates"], &prepared["staged_media"], &regions, &report["supplementary_sources"])?;
            let scaffold_path = work.join("source-scaffold-pdf-v2.md");
            pipeline::publish(&scaffold_path, scaffold.as_bytes())?;
            prepared["source_scaffold"] = check_ledger::bind_file(&scaffold_path)?;
            prepared["source_scaffold_assembly"] = assembly;
        }
        ensure!(tex_binding.is_none() || !prepared["tex_structure"].is_null(),
            "The selected TeX source did not produce a structure receipt");
        ensure!(check_ledger::bind_file(&glossary)? == glossary_binding, "Glossary changed during preparation");
        if let (Some(tex), Some(binding)) = (request.local_tex.as_deref(), tex_binding.as_ref()) {
            ensure!(&check_ledger::bind_file(tex)? == binding, "Local TeX changed during preparation");
        }
        // The context is the commit record. Before it exists, a prior
        // result may be incomplete and cannot authorize a resumed run.
        pipeline::publish_replace(&result_path, &serde_json::to_vec(&prepared)?)?;
        prepared
    };
    let prepare_result = check_ledger::bind_file(&result_path)?;
    let library = preflight["profile"].get("zotero_library").filter(|value| value.is_object())
        .unwrap_or(&preflight["zotero_probe"]["library"]);
    let mut context = json!({
        "schema_version":1,"run_id":request.run_id,"project_root":crate::path_text(&request.project_root)?,
        "work_dir":workspace["work_dir"],"item_key":item["item_key"],"source_title":item["title"],
        "item_type":item["itemType"],"language":item["declared_language"],"pdf":binding,"library":library,
        "vault_root":preflight["profile"]["paths"]["obsidian_vault_root"],
        "note_roots":preflight["note_root_selection"],"template":config["template"],
        "template_skeleton":item["template_skeleton"],"glossary":config["glossary"],
        "naming_plan":naming,"prepare_result":prepare_result,"resource_root":crate::path_text(&resource_root)?,
        "supplementary_candidates":item["supplementary_candidates"]
    });
    if saved_context.as_ref().is_none_or(|saved| saved.get("source_metadata").is_some()) {
        context["source_metadata"] = json!({"year":naming["year"],"journal":item["raw"]["data"]["publicationTitle"]});
        if saved_context.as_ref().is_none_or(|saved| saved["source_metadata"].get("authors").is_some()) {
            let authors: Option<Vec<String>> = item["raw"]["data"]["creators"].as_array().and_then(|creators| {
                creators.iter().filter(|creator| creator["creatorType"] == "author").map(|creator| {
                    if let Some(name) = creator["name"].as_str() { return Some(name.to_owned()); }
                    Some(format!("{} {}", creator["firstName"].as_str()?, creator["lastName"].as_str()?).trim().to_owned())
                }).collect::<Option<_>>()
            });
            context["source_metadata"]["authors"] = json!(authors);
        }
    }
    pipeline::publish(&context_path, &serde_json::to_vec(&context)?)?;
    Ok(json!({"schema_version":1,"status":"prepared","work_dir":workspace["work_dir"],
        "item_key":item["item_key"],"attachment_key":attachment["key"],"naming_plan":naming,
        "supplementary_candidates":item["supplementary_candidates"],"language":item["declared_language"],
        "pdf":binding,"prepare_result":prepare_result,"context":check_ledger::bind_file(&context_path)?,
        "resource_root":crate::path_text(&resource_root)?,
        "clean_pdf":prepared["pdf_clean_markdown"],"clean_tex":prepared["tex_clean_markdown"],
        "crops":prepared["crops"],"staged_media":prepared["staged_media"],"tex_table_fragments":prepared["tex_table_fragments"],
        "required_media":prepared["required_media"],
        "source_scaffold":prepared["source_scaffold"],"source_scaffold_assembly":prepared["source_scaffold_assembly"],
        "preflight_ms":preflight_ms,"elapsed_ms":clock.elapsed().as_millis()}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FinishRequest {
    schema_version: u64,
    context: Value,
    candidate_path: PathBuf,
    authorized: bool,
    source_publication: Option<Value>,
    previous_publication: Option<Value>,
    expected_existing_sha256: Option<String>,
    section_delivery: Option<Value>,
    table_delivery: Option<Value>,
}

fn read_bound(binding: &Value) -> Result<Value> {
    let file = path(&binding["path"])?;
    let (bytes, actual) = crate::files::read_bound(&file)?;
    ensure!(binding["sha256"] == actual["sha256"], "Paper evidence SHA-256 mismatch");
    crate::parse_json(std::str::from_utf8(&bytes)?)
}

fn verify_prepared_file(work: &Path, binding: &Value) -> Result<()> {
    let file = crate::files::canonical(&path(&binding["path"])?)?;
    ensure!(file.starts_with(work) && check_ledger::bind_file(&file)?["sha256"] == binding["sha256"],
        "Saved preparation artifact changed: {}", file.display());
    Ok(())
}

pub(crate) fn verified_diagram_lines(context_binding: &Value, tex_binding: &Value, source: &Value, root: &Path,
    raw: &str, inventory: &crate::inventory::Inventory) -> Result<std::collections::BTreeSet<u64>> {
    let (context,work) = bound_context(context_binding)?;
    verify_prepared_file(&work, &context["prepare_result"])?;
    let prepared = read_bound(&context["prepare_result"])?;
    ensure!(prepared["tex_structure"]==*tex_binding, "Diagram proof belongs to another TeX structure");
    verify_prepared_file(&work, tex_binding)?;
    let pdf_sha = context["pdf"]["sha256"].as_str().context("Missing diagram PDF identity")?;
    ensure!(check_ledger::bind_file(&path(&context["pdf"]["path"])?)?["sha256"]==pdf_sha,
        "Diagram PDF changed after confirmation");
    let mut verified=std::collections::BTreeSet::new();
    for row in prepared["confirmed_diagrams"].as_array().context("Missing confirmed diagram records")? {
        ensure!(prepared["staged_media"].as_array().is_some_and(|all| all.iter().filter(|asset| *asset==row).count()==1),
            "Diagram evidence is missing from staged media");
        verify_prepared_file(&work,&row["asset"])?;
        crate::paper_diagrams::verify_delivery(source,row,pdf_sha,root,raw,inventory)?;
        ensure!(verified.insert(row["locator"]["line_start"].as_u64().context("Missing diagram source location")?),
            "Duplicate confirmed diagram locator");
    }
    Ok(verified)
}

fn bound_context(binding: &Value) -> Result<(Value, PathBuf)> {
    let context = read_bound(binding)?;
    ensure!(context["schema_version"] == 1, "Unsupported paper context");
    let work = path(&context["work_dir"])?;
    let project = path(&context["project_root"])?;
    let run = context["run_id"].as_str().context("Missing paper run ID")?;
    user_profile::stage_workspace(&project, run, Some(&work))?;
    ensure!(check_ledger::bind_file(&work.join("paper-context.json"))?["sha256"] == binding["sha256"],
        "Paper context does not belong to this workspace");
    Ok((context, crate::files::canonical(&work)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssemblyRequest {
    schema_version: u64,
    context: Value,
    #[serde(default)]
    visual_confirmations: Vec<VisualConfirmation>,
}

fn scaffold_assembly_status(preparation: &Value) -> Value {
    let mut status = preparation["source_scaffold_assembly"].clone();
    let older = preparation["source_scaffold"]["path"].as_str().is_some_and(|path|
        Path::new(path).file_name().and_then(|name| name.to_str())
            .is_some_and(|name| matches!(name, "source-scaffold-pdf-v1.md" | "source-scaffold-v2.md" | "source-scaffold-v3.md" | "source-scaffold-v4.md" | "source-scaffold-v5.md" | "source-scaffold-v6.md")));
    if older || (status.is_null() && (!preparation["source_scaffold"].is_null() || !preparation["pdf_clean_markdown"].is_null())) {
        status["status"] = json!("legacy_scaffold");
        status["action"] = json!("Use a new run_id for current source assembly");
    }
    status
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VisualConfirmation {
    block_id: String,
    page_sha256: String,
    scaffold_sha256: String,
}

fn confirm_pdf_header(source: &str, scaffold: &Value, layout: &Value, work: &Path,
    confirmations: &[VisualConfirmation]) -> Result<(String, Value)> {
    let mut confirmed = std::collections::BTreeSet::new();
    for confirmation in confirmations {
        ensure!(scaffold["sha256"] == confirmation.scaffold_sha256, "Visual confirmation is for another scaffold");
        let duplicate = !confirmed.insert(confirmation.block_id.as_str());
        ensure!(!duplicate, "Duplicate visual confirmation");
        let matches: Vec<_> = layout["visual_required_items"].as_array().into_iter().flatten()
            .filter(|row| row["id"] == confirmation.block_id && row["page"] == 1 && row["reason"] == "page1_affiliation").collect();
        ensure!(matches.len() == 1, "Visual confirmation must name a unique first-page affiliation or correspondence block");
    }
    let pages: Vec<_> = layout["rendered_pages"].as_array().into_iter().flatten().filter(|row| row["page"] == 1).collect();
    let [page] = pages.as_slice() else { anyhow::bail!("Missing unique first-page image for visual confirmation") };
    ensure!(confirmations.iter().all(|entry| page["sha256"] == entry.page_sha256), "Visual confirmation is for another page image");
    verify_prepared_file(work, page)?;
    let mut output = String::with_capacity(source.len());
    let mut lines = source.split_inclusive('\n').peekable();
    let mut consumed = std::collections::BTreeSet::new();
    while let Some(line) = lines.next() {
        let marker = line.strip_prefix("<!-- VISUAL_REQUIRED: ").and_then(|tail| tail.split_once(" | reason=page1_affiliation | page=1 | bbox="));
        if let Some((id, _)) = marker.filter(|(id, _)| confirmed.contains(id)) {
            let valid = lines.peek().and_then(|line| pdf_scaffold_line(line)).is_some_and(|(mark, text)| mark == id && !text.is_empty());
            ensure!(valid && consumed.insert(id), "Visual confirmation cannot clear a missing or ambiguous text block");
            continue;
        }
        output.push_str(line);
    }
    ensure!(confirmed == consumed, "Visual confirmation has no matching scaffold marker");
    Ok((output, json!({"block_ids":confirmed,"page":page,"scaffold_sha256":scaffold["sha256"]})))
}

fn pdf_scaffold_line(line: &str) -> Option<(&str, &str)> {
    let (mark, text) = line.trim().strip_prefix("<!-- ")?.split_once(" -->")?;
    let (page, block) = mark.strip_prefix("main-p")?.split_once("-b")?;
    (page == "1" && !block.is_empty() && block.bytes().all(|value| value.is_ascii_digit()))
        .then_some((mark, text.trim()))
}

fn assemble_title(source: &str, title: &str) -> Result<String> {
    ensure!(!title.trim().is_empty() && !title.chars().any(char::is_control), "Invalid confirmed source title");
    let match_title = |value: &str| {
        let mut expected = title.split_whitespace();
        value.split_whitespace().all(|word| expected.next().is_some_and(|part| word.eq_ignore_ascii_case(part)))
            && expected.next().is_none()
    };
    let lines: Vec<_> = source.lines().collect();
    let pdf_abstracts: Vec<_> = lines.iter().enumerate().filter_map(|(index, line)| {
        let (mark, text) = pdf_scaffold_line(line)?;
        Some((index, mark, text.strip_prefix("Abstract. ")?))
    }).collect();
    ensure!(pdf_abstracts.len() <= 1, "Ambiguous abstract in prepared PDF scaffold");
    let mut matches = Vec::new();
    for (index, line) in lines.iter().take(48).enumerate() {
        if line.starts_with("## Abstract") || pdf_scaffold_line(line).is_some_and(|(_, text)| text.starts_with("Abstract. ")) {
            break;
        }
        if let Some(display) = line.strip_prefix("# ") {
            if match_title(display) { matches.push((index, index, Vec::new())); }
        } else if let Some((marker, raw)) = line.strip_prefix("<!-- main-tex-")
            .and_then(|value| value.split_once(" --> "))
        {
            if marker.strip_prefix('b').is_some_and(|value| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
                && raw.strip_prefix("\\title{").and_then(|value| value.strip_suffix('}')).is_some_and(match_title)
            {
                matches.push((index, index, vec![format!("main-tex-{marker}")]));
            }
        } else if let Some((display, marker)) = line.strip_prefix("## ").and_then(|value| value.split_once(" <!-- ")) {
            let marker_line = format!("<!-- {marker}");
            if let Some((mark, "")) = pdf_scaffold_line(&marker_line) {
                if match_title(display) {
                    matches.push((index, index, vec![mark.to_owned()]));
                } else if let Some((next, (next_mark, suffix))) = lines.iter().enumerate().skip(index + 1)
                    .find(|(_, value)| !value.trim().is_empty()).and_then(|(i, value)| Some((i, pdf_scaffold_line(value)?)))
                {
                    if match_title(&format!("{display} {suffix}")) {
                        matches.push((index, next, vec![mark.to_owned(), next_mark.to_owned()]));
                    }
                }
            }
        }
    }
    let [(first, last, marks)] = matches.as_slice() else { anyhow::bail!("Could not uniquely bind the original title to the prepared scaffold") };
    let mut output = format!("# {}\n\n", crate::render::literal(title.trim()));
    for marker in marks { output.push_str(&format!("<!-- {marker} -->\n")); }
    if !marks.is_empty() { output.push('\n'); }
    for (index, line) in lines.iter().enumerate() {
        if (*first..=*last).contains(&index) { continue; }
        if let [(abstract_index, mark, abstract_text)] = pdf_abstracts.as_slice() {
            if *abstract_index == index {
                output.push_str(&format!("## Abstract <!-- {mark} -->\n\n{abstract_text}\n"));
                continue;
            }
        }
        output.push_str(line);
        output.push('\n');
    }
    Ok(output)
}

fn assemble_pdf_authors(source: &str, authors: &Value) -> Option<String> {
    let names: Vec<_> = authors.as_array()?.iter().map(Value::as_str).collect::<Option<_>>()?;
    let (last, preceding) = names.split_last()?;
    if names.iter().any(|name| name.is_empty() || name.trim() != *name || name.chars().any(char::is_control)) {
        return None;
    }
    let plain = names.join(", ");
    let conjunction = format!("{} and {last}", preceding.join(", "));
    let serial_comma = format!("{}, and {last}", preceding.join(", "));
    let mut lines: Vec<_> = source.lines().collect();
    let boundary = lines.iter().enumerate().skip(1).find(|(_, line)| crate::validate::heading(line).is_some())?.0;
    let mut matches = lines[..boundary].iter().enumerate().skip(1)
        .filter_map(|(index, line)| {
            let (mark, text) = pdf_scaffold_line(line)?;
            (text == plain || (!preceding.is_empty() && (text == conjunction || text == serial_comma))).then_some((index, mark))
        });
    let (index, mark) = matches.next()?;
    if matches.next().is_some() { return None; }
    let rendered = format!("<!-- {mark} -->\n{}", names.into_iter().map(crate::render::literal).collect::<Vec<_>>().join("; "));
    lines[index] = &rendered;
    Some(format!("{}\n", lines.join("\n")))
}

fn assemble_staged_embeds(source: &str, media: &Value) -> Result<String> {
    let staged: std::collections::BTreeSet<_> = media.as_array().into_iter().flatten()
        .filter_map(|entry| entry["relative_path"].as_str()).collect();
    let visible: std::collections::BTreeSet<_> = crate::inventory::inspect(source)?.resources.into_iter()
        .filter(|(_, _, syntax)| *syntax != "wiki").map(|(_, line, _)| line).collect();
    let mut output = String::with_capacity(source.len());
    for (index, line) in source.lines().enumerate() {
        if let Some((href, suffix)) = visible.contains(&(index + 1)).then(|| line.strip_prefix("![](<")?.split_once(">)")).flatten() {
            if let Some(decoded) = percent_encoding::percent_decode_str(href).decode_utf8().ok()
                .filter(|decoded| suffix.trim().is_empty() && staged.contains(decoded.as_ref())) {
                ensure!(!decoded.contains(['[', ']', '#', '^', '|']) && !decoded.contains("%%"), "Staged media path cannot be represented as a wiki embed");
                output.push_str(&format!("![[{decoded}]]{suffix}\n"));
                continue;
            }
        }
        output.push_str(line);
        output.push('\n');
    }
    Ok(output)
}

fn bound_native_tex(work:&Path,pdf:&Value,tex:&Value)->Result<Option<String>> {
    for binding in [pdf,&tex["source_file"]] {
        ensure!(check_ledger::bind_file(&path(&binding["path"])?)?["sha256"]==binding["sha256"],
            "Original paper source changed after preparation");
    }
    let Some(saved)=tex.get("native_document").filter(|v|!v.is_null()) else {return Ok(None)};
    let file=crate::files::canonical(&path(&saved["path"])?)?;
    ensure!(file.starts_with(work),"Native TeX text is outside the preparation workspace");
    let (bytes,actual)=crate::files::read_bound(&file)?;
    ensure!(actual["sha256"]==saved["sha256"],"Native TeX text changed after preparation");
    Ok(Some(String::from_utf8(bytes)?))
}

/// Assemble a library-external candidate from the immutable preparation records.
pub fn assemble_source(input: &Value) -> Result<Value> {
    let started = std::time::Instant::now();
    let request: AssemblyRequest = serde_json::from_value(input.clone())?;
    ensure!(request.schema_version == 1, "Unsupported assemble-source request version");
    let (context, work) = bound_context(&request.context)?;
    let metadata = &context["source_metadata"];
    ensure!(metadata.is_object(), "Prepared run predates native source assembly; use a new run ID");
    let preparation = read_bound(&context["prepare_result"])?;
    let scaffold = &preparation["source_scaffold"];
    let source_path = crate::files::canonical(&path(&scaffold["path"])?)?;
    ensure!(source_path.starts_with(&work), "Prepared scaffold is outside the paper workspace");
    let (bytes, actual) = crate::files::read_bound(&source_path)?;
    ensure!(actual["sha256"] == scaffold["sha256"], "Prepared scaffold changed before assembly");
    let title = context["source_title"].as_str().context("Missing confirmed original title")?;
    let source = std::str::from_utf8(&bytes)?;
    let (confirmed_source, visual_review) = if request.visual_confirmations.is_empty() {
        (std::borrow::Cow::Borrowed(source), Value::Null)
    } else {
        ensure!(preparation["tex_structure"].is_null(), "Visual confirmations apply only to PDF scaffold headers");
        verify_prepared_file(&work, &preparation["receipt"])?;
        let receipt = read_bound(&preparation["receipt"])?;
        let layout = &receipt["pdf_layout"];
        ensure!(layout["source_file"]["sha256"] == context["pdf"]["sha256"], "Visual confirmation layout is for another attachment");
        ensure!(check_ledger::bind_file(&path(&context["pdf"]["path"])?)?["sha256"] == context["pdf"]["sha256"],
            "PDF attachment changed since its visual evidence was prepared");
        let (source, proof) = confirm_pdf_header(source, scaffold, layout, &work, &request.visual_confirmations)?;
        (std::borrow::Cow::Owned(source), proof)
    };
    let mut body = assemble_title(&confirmed_source, title)?;
    body = assemble_staged_embeds(&body, &preparation["staged_media"])?;
    let mut author_line_bound = false;
    if preparation["tex_structure"].is_null() {
        if let Some(assembled) = assemble_pdf_authors(&body, &metadata["authors"]) {
            body = assembled;
            author_line_bound = true;
        }
    }
    let mut bibliography = Value::Null;
    let mut tex_figures = Value::Null;
    let mut tex_metadata=Value::Null;
    let mut tex_sections=Value::Null;
    if !preparation["tex_structure"].is_null() {
        verify_prepared_file(&work,&preparation["tex_structure"])?;
        let tex = crate::tex_source::bound_structure(&preparation["tex_structure"], &work)?;
        verify_prepared_file(&work, &preparation["receipt"])?;
        let receipt = read_bound(&preparation["receipt"])?;
        let binding = &receipt["pdf_layout"]["layout_blocks"];
        verify_prepared_file(&work, binding)?;
        let layout = read_bound(binding)?;
        ensure!(layout["source_file"]["sha256"] == context["pdf"]["sha256"], "Citation layout is for a different attachment");
        // Both mappings require an unchanged source paragraph; bibliography substitution edits those same paragraphs.
        match bound_native_tex(&work,&context["pdf"],&tex)? {
            Some(native)=>{
                let tex_sha=tex["source_file"]["sha256"].as_str().context("Missing TeX source digest")?;
                let pdf_sha=context["pdf"]["sha256"].as_str().context("Missing PDF source digest")?;
                match crate::paper_tex_metadata::assemble(&body,&tex,&layout,&native,tex_sha,pdf_sha,&metadata["authors"]) {
                    Ok((mapped,mut proof))=>{body=mapped;author_line_bound=true;proof["status"]=json!("mapped");tex_metadata=proof;}
                    Err(e)=>tex_metadata=json!({"status":"pending","reason":crate::files::error_text(&e)}),
                }
                match crate::paper_tex_sections::assemble(&body,&tex,&layout,&native,tex_sha,pdf_sha) {
                    Ok((mapped,mut proof))=>{
                        let pending=proof["pending"].as_array().is_some_and(|v|!v.is_empty());
                        let mapped_any=proof["calls"].as_array().is_some_and(|v|!v.is_empty());
                        proof["status"]=json!(if !pending {"mapped"} else if mapped_any {"partial"} else {"pending"});
                        body=mapped;tex_sections=proof;
                    }
                    Err(e)=>tex_sections=json!({"status":"pending","reason":crate::files::error_text(&e)}),
                }
            }
            None=>{
                tex_metadata=json!({"status":"pending","reason":"Legacy TeX receipt has no native_document binding"});
                tex_sections=tex_metadata.clone();
            }
        }
        match crate::paper_references::assemble(&body, &tex, &layout) {
            Ok((with_references, mapping)) => {
                body = with_references;
                bibliography = json!({"status":"mapped","references":mapping});
            }
            Err(error) => bibliography = json!({"status":"pending","reason":crate::files::error_text(&error)}),
        }
        for media in preparation["staged_media"].as_array().into_iter().flatten() {
            let relative = media["relative_path"].as_str().context("Missing staged asset path")?;
            let target = crate::vault_publish::target(&work.join("output").join("assets"), relative, false)?;
            ensure!(crate::files::canonical(&path(&media["asset"]["path"])?)? == target,
                "Staged asset path does not match its paper resource path");
            verify_prepared_file(&work, &media["asset"])?;
        }
        (body, tex_figures) = crate::paper_figures::assemble(&body, &tex, &receipt, &preparation["staged_media"], &layout)?;
    }
    let item_type = context["item_type"].as_str().context("Missing confirmed Zotero item type")?;
    let kind = match item_type {
        "journalArticle" => "Journal Article",
        "thesis" => "Thesis",
        "conferencePaper" => "Conference Paper",
        "preprint" => "Preprint",
        _ => anyhow::bail!("Unsupported item type for source assembly"),
    };
    let year = metadata["year"].as_str().map(str::parse::<u64>).transpose()?;
    let mut properties = json!({"type":kind,"year":year,"keywords":[]});
    if item_type == "journalArticle" {
        let journal = metadata["journal"].as_str().filter(|value| !value.trim().is_empty() && !value.chars().any(char::is_control))
            .context("Journal article has no confirmed journal name")?;
        properties["journal"] = json!(journal);
    }
    let item = context["item_key"].as_str().context("Missing prepared Zotero item key")?;
    ensure!(item.len() == 8 && item.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit()), "Invalid prepared Zotero item key");
    let library = &context["library"];
    let location = match library["type"].as_str() {
        Some("user") => "library".to_owned(),
        Some("group") => format!("groups/{}",library["id"].as_u64().filter(|id| *id > 0).context("Missing prepared Zotero group ID")?),
        _ => anyhow::bail!("Missing prepared Zotero library type"),
    };
    ensure!(!body.lines().any(|line| line.starts_with("## [Zotero Item]")), "Prepared scaffold already has a Zotero footer");
    body = format!("{}\n\n---\n\n## [Zotero Item](zotero://select/{location}/items/{item})\n",body.trim_end());
    let candidate = crate::properties::build(body.as_bytes(), item_type, &properties)?;
    let digest = crate::files::digest(&candidate);
    let destination = work.join(format!("source-candidate-{digest}.md"));
    let table = &preparation["tex_table_fragments"];
    let table_delivery = if table.is_null() { Value::Null } else {
        verify_prepared_file(&work, table)?;
        read_bound(table)?["table_delivery"].clone()
    };
    pipeline::ensure_outside_vault(&destination)?;
    pipeline::publish(&destination, &candidate)?;
    let binding = check_ledger::bind_file(&destination)?;
    ensure!(binding["sha256"] == digest, "Source candidate changed after assembly");
    let mut remaining=Vec::new();
    if tex_metadata["status"]=="mapped" {
        if tex_metadata["affiliation_visual_required"]==true {remaining.push("affiliation_visual_review");}
    } else {
        remaining.push(if author_line_bound {"affiliation_and_correspondence"} else {"author_affiliation_format"});
    }
    remaining.extend(["bibliography_and_source_links","source_object_coverage"]);
    Ok(json!({"schema_version":1,"status":"source_candidate_needs_review","source_fidelity":"not_assessed",
        "source_scaffold":scaffold,"candidate":binding,"table_delivery":table_delivery,"elapsed_ms":started.elapsed().as_millis(),
        "remaining":remaining,"author_line_bound":author_line_bound,
        "bibliography":bibliography,"tex_figures":tex_figures,"tex_metadata":tex_metadata,"tex_sections":tex_sections,"visual_review":visual_review,
        "scaffold_assembly":scaffold_assembly_status(&preparation)}))
}

fn operation(name: &str, args: Value, kwargs: Value) -> Result<Value> {
    let mut result = crate::invoke(json!({
        "schema_version":1,"operation":name,"args":args,"kwargs":kwargs
    }))?;
    Ok(result["result"].take())
}

// Each finish request has an exclusive backup namespace; a verified transaction
// may be present even if the outer publication record was never saved.
fn recover_publication(backup: &Path, target: &Value, role: &str, source: Option<&Value>) -> Result<Option<Value>> {
    let entries = match std::fs::read_dir(backup) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(crate::files::canonical(backup)? == backup, "Linked finish backup directory");
    let mut publication = None;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || !entry.file_name().to_string_lossy().starts_with("z2o-write-") {
            continue;
        }
        let transaction = entry.path();
        let receipt_path = transaction.join("write-receipt.json");
        if !receipt_path.try_exists()? { continue; }
        let receipt_binding = check_ledger::bind_file(&receipt_path)?;
        let mut receipt = read_bound(&receipt_binding)?;
        let plan_binding = &receipt["transaction"];
        ensure!(path(&plan_binding["path"])? == transaction.join("transaction.json"), "Invalid finish transaction path");
        let plan = read_bound(plan_binding)?;
        ensure!(receipt["status"] == "verified_file_write" && receipt["scope"] == role
            && plan["scope"] == role && &plan["note_relative"] == target
            && plan["source_publication"] == json!(source), "Unexpected finish transaction receipt");
        ensure!(publication.is_none(), "Multiple verified receipts for one finish request");
        receipt["receipt"] = receipt_binding;
        publication = Some(json!({"status":"verified_file_write","commit":receipt,"recovered":true}));
    }
    Ok(publication)
}

/// Link, check, publish and read back a prepared edition in one process.
pub fn finish(input: &Value) -> Result<Value> {
    let request: FinishRequest = serde_json::from_value(input.clone())?;
    ensure!(request.schema_version == 1 && request.authorized, "Explicit finish-item authorization required");
    let (context, work) = bound_context(&request.context)?;
    let project = path(&context["project_root"])?;
    let candidate = crate::files::canonical(&request.candidate_path)?;
    ensure!(candidate.starts_with(&work), "Candidate must belong to the paper workspace");
    let preparation = read_bound(&context["prepare_result"])?;
    let translated = request.source_publication.is_some();
    let role = if translated { "translated_note" } else { "source_note" };
    let edition_root = if translated { "translation_relative" } else { "source_relative" };
    let target_field = if translated { "translation_note_relative" } else { "source_note_relative" };
    let vault = path(&context["vault_root"])?;
    let root = user_profile::edition_root(&vault, role)?;
    ensure!(context["note_roots"][edition_root] == root, "Confirmed note root changed since preparation");
    let profile = user_profile::preflight(None, None, None, None, false)?;
    let assets = &context["naming_plan"]["assets_relative"];
    ensure!(profile["asset_selection"]["requires_user_confirmation"] == false
        && &profile["asset_selection"]["assets_relative"] == assets
        && crate::files::canonical(&path(&profile["profile"]["paths"]["obsidian_vault_root"])?)? == crate::files::canonical(&vault)?,
        "Confirmed vault or attachment root changed since preparation");

    let input_sha = check_ledger::bind_file(&candidate)?;
    let key = crate::render::canonical(&json!([input, input_sha]));
    let direction = work.join("work").join("finish").join(key);
    pipeline::ensure_outside_vault(&direction.join("probe"))?;
    std::fs::create_dir_all(&direction)?;
    ensure!(crate::files::canonical(&direction)? == direction, "Linked finish directory");
    let publication_path = direction.join("publication.json");
    let backup = direction.join("backups");
    let source_publication = request.source_publication.as_ref();
    let publication = if publication_path.is_file() {
        pipeline::read_json(&publication_path)?
    } else if let Some(recovered) = recover_publication(
        &backup, &context["naming_plan"][target_field], role, source_publication
    )? {
        recovered
    } else {
        let linked_path = direction.join("linked.md");
        let links = operation("vault_library.match_zotero_catalogs", json!([null]), json!({
            "candidate_path":crate::path_text(&candidate)?,"linked_output_path":crate::path_text(&linked_path)?,
            "vault_root":context["vault_root"],"publication_role":role,
            "cache_directory":crate::path_text(&project.join(".z2o_work").join("cache").join("zotero"))?
        }))?;
        ensure!(check_ledger::bind_file(&candidate)? == input_sha, "Candidate changed during bibliography linking");
        let linked = &links["linked_candidate"]["path"];
        let resource_root = if translated { vault.clone() } else { resource_directory(&work)? };
        let mut check = json!({
            "resource_root":crate::path_text(&resource_root)?,"preflight_resources":true,
            "convert_markdown_tables":true,"strip_display_trailing_punctuation":true,"force_lf":true,
            "preserve_source_language":!translated
        });
        if translated {
            check["source_publication"] = json!(source_publication);
        } else {
            check["source_title"] = context["source_title"].clone();
        }
        if !preparation["tex_structure"].is_null() {
            let mut contract = json!({"schema_version":1,"tex_structure":preparation["tex_structure"]});
            if !preparation["confirmed_diagrams"].is_null() { contract["diagram_context"] = request.context.clone(); }
            if let Some(delivery) = request.section_delivery { contract["section_delivery"] = delivery; }
            if let Some(delivery) = request.table_delivery { contract["table_delivery"] = delivery; }
            check["contract"] = contract;
        }
        let checked = operation("note_pipeline.process_markdown",
            json!([linked, crate::path_text(&work.join("work").join("check"))?]), check)?;
        if checked["status"] == "needs_resources" {
            return Ok(json!({"schema_version":1,"status":"needs_resources","check":checked}));
        }
        if checked["summary"]["mechanical_status"] != "pass" {
            return Ok(json!({"schema_version":1,"status":"check_blocked",
                "summary":checked["summary"],"directory":checked["directory"]}));
        }
        let normalized = &checked["outputs"]["normalized.md"]["path"];
        let acceptance = path(&checked["directory"])?.join("result.json");
        let normalized_text = std::fs::read_to_string(path(normalized)?)?;
        if let Some(required) = preparation["required_media"].as_array() {
            let inventory = crate::inventory::inspect(&normalized_text)?;
            for entry in required {
                let path = entry.as_str().context("Missing required media path")?;
                ensure!(inventory.resources.iter().any(|(href, _, _)| href == path),
                    "Missing required media embed: {path}");
            }
        }
        let uri = crate::vault_publish::verify_zotero_footer(&normalized_text, translated, false)?;
        let (group, item) = crate::vault_library::parse_uri(uri).context("Invalid Zotero footer identity")?;
        let library = &context["library"];
        let expected_group = if library["type"] == "group" {
            Some(library["id"].as_u64().context("Missing Zotero group identity")?)
        } else {
            None
        };
        ensure!(group == expected_group && context["item_key"] == item,
            "Candidate Zotero footer does not identify the prepared item");
        let mut media = serde_json::Map::new();
        for entry in preparation["staged_media"].as_array().into_iter().flatten() {
            let relative = entry["relative_path"].as_str().context("Missing staged media path")?;
            let sha = entry["asset"]["sha256"].as_str().context("Missing staged media SHA-256")?;
            ensure!(media.insert(relative.to_owned(), json!(sha)).is_none(), "Duplicate staged media path");
        }
        let published = operation("vault_publish.publish_standalone", json!([context["vault_root"]]), json!({
            "backup_root":crate::path_text(&backup)?,
            "literature_relative":root,"assets_relative":assets,"note_relative":context["naming_plan"][target_field],
            "candidate_path":normalized,"resource_root":crate::path_text(&resource_root)?,"authorized":true,
            "disambiguate_conflicts":false,"publication_role":role,"source_publication":source_publication,
            "expected_media_sha256":media,
            "acceptance_receipt":crate::path_text(&acceptance)?,"expected_existing_sha256":request.expected_existing_sha256,
            "previous_publication":request.previous_publication
        }))?;
        ensure!(published["status"] == "verified_file_write" && !published["commit"]["receipt"].is_null(),
            "Publication did not return a verified receipt");
        pipeline::publish(&publication_path, &serde_json::to_vec(&published)?)?;
        published
    };
    let receipt = &publication["commit"]["receipt"];
    if let Some(source) = source_publication {
        let pair = crate::vault_publish::verify_bilingual_pair(&vault, source, receipt);
        return Ok(match pair {
            Ok(pair) => json!({"schema_version":1,"status":pair["status"],"publication":publication,"pair":pair}),
            Err(error) => json!({"schema_version":1,"status":"pair_readback_failed","publication":publication,"error":error.to_string()}),
        });
    }
    let verified = crate::vault_publish::verify_source_publication(&vault, receipt)?;
    Ok(json!({"schema_version":1,"status":"source_published","publication":publication,"readback":verified}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_sources_and_declared_native_bindings_are_hard_requirements()->Result<()> {
        let tmp=tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())?;
        let work=tmp.path().join("run");std::fs::create_dir(&work)?;let work=crate::files::canonical(&work)?;
        let bind=|p:&Path,s:&str|->Result<Value>{std::fs::write(p,s)?;check_ledger::bind_file(p)};
        let pdf=bind(&tmp.path().join("paper.pdf"),"original PDF bytes")?;
        let archive=bind(&tmp.path().join("paper.tex"),"original TeX archive")?;
        let native=bind(&work.join("source.tex"),"expanded text")?;
        let tex=json!({"source_file":archive,"native_document":native});
        assert_eq!(bound_native_tex(&work,&pdf,&tex)?.as_deref(),Some("expanded text"));
        let mut old=tex.clone();old.as_object_mut().unwrap().remove("native_document");
        assert_eq!(bound_native_tex(&work,&pdf,&old)?,None);
        old["native_document"]=Value::Null;assert_eq!(bound_native_tex(&work,&pdf,&old)?,None);
        let mut bad_pdf=pdf.clone();bad_pdf["sha256"]=json!("0".repeat(64));
        assert!(bound_native_tex(&work,&bad_pdf,&old).is_err());
        old["source_file"]["sha256"]=json!("0".repeat(64));assert!(bound_native_tex(&work,&pdf,&old).is_err());
        let outside=bind(&tmp.path().join("other.tex"),"expanded text")?;
        for invalid in [outside,json!({"path":native["path"],"sha256":"0".repeat(64)}),json!({}),json!("invalid")] {
            let mut bad=tex.clone();bad["native_document"]=invalid;
            assert!(bound_native_tex(&work,&pdf,&bad).is_err());
        }
        Ok(())
    }

    #[test]
    fn visual_confirmation_clears_only_the_bound_header_marker() {
        let directory = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()).unwrap();
        let work = crate::files::canonical(directory.path()).unwrap();
        let image = work.join("page.png");
        std::fs::write(&image, b"page evidence fixture").unwrap();
        let mut page = check_ledger::bind_file(&image).unwrap();
        page["page"] = json!(1);
        let layout = json!({"rendered_pages":[page],"visual_required_items":[{
            "page":1,"id":"main-p1-b6","reason":"page1_affiliation"}]});
        let scaffold = json!({"sha256":"scaffold"});
        let confirmation = VisualConfirmation { block_id:"main-p1-b6".into(), scaffold_sha256:"scaffold".into(),
            page_sha256:page["sha256"].as_str().unwrap().to_owned() };
        let source = "<!-- VISUAL_REQUIRED: main-p1-b6 | reason=page1_affiliation | page=1 | bbox=[0,0,1,1] -->\n<!-- main-p1-b6 --> Institute\n";
        let list = [confirmation];
        let (confirmed, _) = confirm_pdf_header(source, &scaffold, &layout, &work, &list).unwrap();
        assert_eq!(confirmed, "<!-- main-p1-b6 --> Institute\n");
        assert!(confirm_pdf_header(&source.replace(" --> Institute", " -->"), &scaffold, &layout, &work, &list).is_err());
        std::fs::write(&image, b"changed").unwrap();
        assert!(confirm_pdf_header(source, &scaffold, &layout, &work, &list).is_err());
    }

    #[test]
    fn assembly_converts_only_visible_staged_embeds() {
        let source = "![](<media/a.png>)  \n![](<media/b.png>)\n\n```md\n![](<media/a.png>)\n```\n";
        let output = assemble_staged_embeds(source, &json!([{"relative_path":"media/a.png"}])).unwrap();
        assert_eq!(output, "![[media/a.png]]  \n![](<media/b.png>)\n\n```md\n![](<media/a.png>)\n```\n");
        let foreign = "![](<media/%FF.png>)\n";
        assert_eq!(assemble_staged_embeds(foreign, &json!([])).unwrap(), foreign);
    }

    #[test]
    fn pdf_author_formatting_requires_exact_order_and_unique_source_line() {
        let source = "# Title\n\n<!-- main-p1-b5 --> Ada Lovelace, Mary Somerville, and Grace Hopper\n\n## Abstract\n";
        let authors = json!(["Ada Lovelace", "Mary Somerville", "Grace Hopper"]);
        let result = assemble_pdf_authors(source, &authors).unwrap();
        assert!(result.contains("<!-- main-p1-b5 -->\nAda Lovelace; Mary Somerville; Grace Hopper\n"));
        assert!(assemble_pdf_authors(source, &json!(["Grace Hopper", "Ada Lovelace", "Mary Somerville"])).is_none());
        let duplicate = source.replace("## Abstract", "<!-- main-p1-b6 --> Ada Lovelace, Mary Somerville, and Grace Hopper\n\n## Abstract");
        assert!(assemble_pdf_authors(&duplicate, &authors).is_none());
        let body_only = "# Title\n\n## 1 Introduction\n\n<!-- main-p1-b8 --> Ada Lovelace, Mary Somerville, and Grace Hopper\n";
        assert!(assemble_pdf_authors(body_only, &authors).is_none());
        assert!(assemble_pdf_authors(&body_only.replace("## 1 Introduction\n", ""), &authors).is_none());
    }

    #[test]
    fn source_assembly_requires_a_unique_title_and_retains_source_markers() {
        let source = "<!-- page 1 -->\n\n## First title <!-- main-p1-b3 -->\n\n<!-- main-p1-b4 --> second half\n\n<!-- main-p1-b5 --> Author\n\n<!-- main-p1-b6 --> Abstract. Original body.\n";
        let assembled = assemble_title(source, "First title second half").unwrap();
        assert!(assembled.starts_with("# First title second half\n\n<!-- main-p1-b3 -->\n<!-- main-p1-b4 -->\n"));
        assert!(assembled.contains("<!-- main-p1-b5 --> Author\n\n## Abstract <!-- main-p1-b6 -->\n\nOriginal body.\n"));
        assert!(assemble_title(source, "First title missing half").is_err());
        assert!(assemble_title(&format!("# First title second half\n{source}"), "First title second half").is_err());
        let tex = "<!-- main-tex-b1 --> \\title{First title}\n\n<!-- main-tex-b2 --> \\author{Original author}\n\n## Abstract\n";
        let assembled = assemble_title(tex, "First title").unwrap();
        assert!(assemble_title(tex, "First Title").unwrap().starts_with("# First Title\n"));
        assert!(assembled.starts_with("# First title\n\n<!-- main-tex-b1 -->\n"));
        assert!(assembled.contains("<!-- main-tex-b2 --> \\author{Original author}"));
    }

    #[test]
    fn pdf_scaffold_places_only_unique_bound_caption_media() {
        let clean = concat!("## Results\r\n\r\n<!-- p2-b1 (caption) -->\r\n**Figure 1. A sample.**\r\n\r\n",
            "<!-- p2-b2 (caption) -->\r\n**Figure 2. Reviewed text.**\r\n\r\n",
            "<!-- VISUAL_REQUIRED: p2-b3 | reason=caption -->\r\n<!-- p2-b3 (caption) -->\r\n**Figure 3. An uncertain caption.**\r\n");
        let candidates = json!([
            {"suggested_fig_id":"fig1","block_id":"p2-b1","page":2,"caption_text":"Figure 1. A sample.","confidence":"high"},
            {"suggested_fig_id":"fig2","block_id":"p2-b2","page":2,"caption_text":"Figure 2. Original text.","confidence":"high"},
            {"suggested_fig_id":"fig3","block_id":"p2-b3","page":2,"caption_text":"Figure 3. An uncertain caption.","confidence":"high"}
        ]);
        let media = json!([
            {"label":"fig1","relative_path":"文献/attachments/fig1.png","page":2,"priority_visual_review":false,"asset":{"sha256":"binding"}},
            {"label":"fig2","relative_path":"文献/attachments/fig2.png","page":2,"priority_visual_review":false},
            {"label":"fig3","relative_path":"文献/attachments/fig3.png","page":2,"priority_visual_review":false},
            {"label":"Video S1","relative_path":"文献/attachments/s1.mp4"}
        ]);
        let no_review = json!({"regions":[],"visual_required_items":[]});
        let no_declarations = json!([]);
        let (scaffold, receipt) = pdf_source_scaffold(clean, &candidates, &media, &no_review, &no_declarations).unwrap();
        assert_eq!(scaffold, clean.replace("**Figure 1. A sample.**\r\n",
            "![](<文献/attachments/fig1.png>)  \r\n**Figure 1. A sample.**\r\n^fig-1\r\n"));
        assert_eq!(receipt["placed_media"][0]["asset"]["sha256"], "binding");
        let pending = receipt["pending_media"].as_array().unwrap();
        assert_eq!(pending.iter().map(|item| item["reason"].as_str().unwrap()).collect::<Vec<_>>(),
            ["caption_text_changed", "caption_needs_visual_review", "no_pdf_caption_binding"]);
        let duplicated = json!([media[0], media[0]]);
        let (unchanged, receipt) = pdf_source_scaffold(clean, &candidates, &duplicated, &no_review, &no_declarations).unwrap();
        assert_eq!(unchanged, clean);
        assert_eq!(receipt["pending_media"][0]["reason"], "ambiguous_staged_label");
        let only_first = json!([media[0]]);
        let article = json!([candidates[0], {"suggested_fig_id":"fig１","block_id":"p2-b4","page":2}]);
        for hidden in [format!("```markdown\r\n{clean}```\r\n"), format!("$$\r\n{clean}$$\r\n")] {
            let (unchanged, receipt) = pdf_source_scaffold(&hidden, &article, &only_first, &no_review, &no_declarations).unwrap();
            assert_eq!(unchanged, hidden);
            assert_eq!(receipt["pending_media"][0]["reason"], "caption_not_visible");
            assert_eq!(receipt["pending_media"][1]["reason"], "no_staged_crop");
            assert_eq!(receipt["pending_media"][1]["block_id"], "p2-b4");
        }
        let unclosed = format!("$$\r\n{clean}");
        let (unchanged, receipt) = pdf_source_scaffold(&unclosed, &candidates, &media, &no_review, &no_declarations).unwrap();
        assert_eq!(unchanged, unclosed);
        assert_eq!(receipt["pending_media"][0]["reason"], "caption_not_visible");
        let (placed, _) = pdf_source_scaffold(clean, &article, &only_first, &no_review, &no_declarations).unwrap();
        let inventory = crate::inventory::inspect(&placed).unwrap();
        assert!(inventory.anchors.contains_key("fig-1"));
        assert_eq!(inventory.resources[0].0, "文献/attachments/fig1.png");
        for review in [
            json!({"regions":[{"page":2,"block_id":"main-p2-page","visual_required":true}],"visual_required_items":[]}),
            json!({"regions":[],"visual_required_items":[{"page":2,"id":"main-p2-page","reason":"pdf_engines_disagree"}]}),
        ] {
            let (unchanged, receipt) = pdf_source_scaffold(clean, &article, &only_first, &review, &no_declarations).unwrap();
            assert_eq!(unchanged, clean);
            assert_eq!(receipt["pending_media"][0]["reason"], "caption_needs_visual_review");
        }
    }

    #[test]
    fn pdf_scaffold_embeds_video_at_its_source_declaration() {
        let statement = "Video Supplement S1 is available on Zenodo.";
        let clean = format!("<!-- main-p6-b3 --> The model is shown in Video Supplement S1.\r\n\r\n<!-- main-p12-b4 --> Video supplement. {statement}\r\n\r\n## References\r\n");
        let declarations = json!([{"kind":"video","source_block":"main-p12-b4","statement":statement}]);
        let media = json!([{"label":"video","source_title":"Video Supplement S1","attachment_key":"MRUWGL4E",
            "relative_path":"文献/attachments/video-MRUWGL4E.mp4","asset":{"sha256":"binding"}}]);
        let no_figures = json!([]);
        let no_review = json!({"regions":[],"visual_required_items":[]});
        let (draft, receipt) = pdf_source_scaffold(&clean, &no_figures, &media, &no_review, &declarations).unwrap();
        assert!(draft.contains(&format!("{statement}\r\n\r\n![[文献/attachments/video-MRUWGL4E.mp4]] ^mov-s1\r\n")));
        assert_eq!(receipt["placed_media"][0]["block_id"], "main-p12-b4");
        assert_eq!(receipt["placed_media"][0]["asset"]["sha256"], "binding");
        assert_eq!(receipt["pending_media"], json!([]));
        let mut wrong = media.clone();
        wrong[0]["source_title"] = json!("Video Supplement S10");
        let (unchanged, receipt) = pdf_source_scaffold(&clean, &no_figures, &wrong, &no_review, &declarations).unwrap();
        assert_eq!(unchanged, clean);
        assert_eq!(receipt["pending_media"][0]["reason"], "missing_video_declaration");
        let ambiguous = json!([declarations[0], declarations[0]]);
        let (_, receipt) = pdf_source_scaffold(&clean, &no_figures, &media, &no_review, &ambiguous).unwrap();
        assert_eq!(receipt["pending_media"][0]["reason"], "ambiguous_video_declaration");
        for shared in ["Video Supplement S1 and S2 are available.", "Video Supplement S1–3 are available."] {
            let declarations = json!([{"kind":"video","source_block":"main-p12-b4","statement":shared}]);
            let clean = clean.replace(statement, shared);
            let (unchanged, receipt) = pdf_source_scaffold(&clean, &no_figures, &media, &no_review, &declarations).unwrap();
            assert_eq!(unchanged, clean);
            assert_eq!(receipt["pending_media"][0]["reason"], "ambiguous_video_declaration_number");
            let mut second = media.clone();
            second[0]["source_title"] = json!("Video Supplement S2");
            let declarations = json!([{"kind":"video","source_block":"main-p12-b3","statement":shared},
                {"kind":"video","source_block":"main-p12-b4","statement":"Video Supplement S2 is available."}]);
            let (_, receipt) = pdf_source_scaffold(&clean, &no_figures, &second, &no_review, &declarations).unwrap();
            assert_eq!(receipt["pending_media"][0]["reason"], "ambiguous_video_declaration");
        }
        for hidden in ["$Video Supplement S1$ is available.", "Download [the file](<Video Supplement S1>)."] {
            let declarations_hidden = json!([{"kind":"video","source_block":"main-p12-b4","statement":hidden}]);
            let (_, receipt) = pdf_source_scaffold(&clean.replace(statement, hidden), &no_figures,
                &media, &no_review, &declarations_hidden).unwrap();
            assert_eq!(receipt["pending_media"][0]["reason"], "missing_visible_video_title");
        }
        let graph = json!([{"suggested_fig_id":"fig1","block_id":"main-p2-b1","page":2,
            "caption_text":"Figure 1. Caption.","confidence":"high"}]);
        let both = json!([{"label":"fig1","relative_path":"fig1.png","page":2,"priority_visual_review":false},media[0]]);
        for close in ["$$\r\n", ""] {
            let source = format!("<!-- main-p2-b1 (caption) -->\r\n**Figure 1. Caption.**\r\n\r\n$$\r\n<!-- main-p12-b4 --> Video supplement. {statement}\r\n{close}");
            let (draft, receipt) = pdf_source_scaffold(&source, &graph, &both, &no_review, &declarations).unwrap();
            assert!(draft.contains("![](<fig1.png>)"));
            assert!(!draft.contains("^mov-s1"));
            assert_eq!(receipt["placed_media"][0]["label"], "fig1");
            assert_eq!(receipt["pending_media"][0]["reason"], "video_declaration_in_math");
        }
    }

    #[test]
    fn staged_video_rejects_truncated_and_audio_only_containers() {
        fn pack(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut bytes = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
            bytes.extend(kind);
            bytes.extend(payload);
            bytes
        }
        let sample = |handler: &[u8]| {
            let mut bytes = pack(b"ftyp", b"isom\0\0\0\0mp41");
            let mut info = vec![0; 8];
            info.extend(handler);
            let media = pack(b"mdia", &pack(b"hdlr", &info));
            bytes.extend(pack(b"moov", &pack(b"trak", &media)));
            bytes.extend(pack(b"mdat", &[1]));
            bytes
        };
        assert!(has_mp4_video(&sample(b"vide")).is_some());
        assert!(has_mp4_video(&sample(b"soun")).is_none());
        assert!(has_mp4_video(&sample(b"vide")[..8]).is_none());
    }

    #[test]
    fn finish_recovers_its_verified_receipt_without_publication_json() {
        let temp = tempfile::tempdir().unwrap();
        let work = crate::files::canonical(temp.path()).unwrap();
        let backup = work.join("backups");
        let target = json!("source/Paper.md");
        assert!(recover_publication(&backup, &target, "source_note", None).unwrap().is_none());
        let tx = backup.join("z2o-write-test");
        std::fs::create_dir_all(&tx).unwrap();
        let plan_path = tx.join("transaction.json");
        let plan = json!({"scope":"source_note","note_relative":target,"source_publication":null});
        pipeline::publish(&plan_path, &serde_json::to_vec(&plan).unwrap()).unwrap();
        let receipt_path = tx.join("write-receipt.json");
        let receipt = json!({"status":"verified_file_write","scope":"source_note",
            "transaction":check_ledger::bind_file(&plan_path).unwrap()});
        pipeline::publish(&receipt_path, &serde_json::to_vec(&receipt).unwrap()).unwrap();
        let recovered = recover_publication(&backup, &target, "source_note", None).unwrap().unwrap();
        assert_eq!(recovered["commit"]["receipt"], check_ledger::bind_file(&receipt_path).unwrap());
        assert!(!work.join("publication.json").exists());
        assert!(recover_publication(&backup, &json!("source/Other.md"), "source_note", None).is_err());
    }
}
