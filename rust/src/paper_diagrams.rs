//! Stage the exact image a user confirmed for a specific TeX diagram and PDF region.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::{files, pdfcraft_backend::Backend, pipeline, vault_publish};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DiagramConfirmation {
    pub block_id: String,
    pub source_block_sha256: String,
    pub tex_source_sha256: String,
    pub pdf_sha256: String,
    pub page: u64,
    pub coordinate_system: Value,
    pub bbox: [f64; 4],
    pub dpi: u64,
    pub reviewed_png: PathBuf,
    pub reviewed_png_sha256: String,
    pub confirmed: bool,
}

fn sha256(s:&str)->bool {
    s.len()==64 && s.bytes().all(|b|matches!(b,b'0'..=b'9'|b'a'..=b'f'))
}
fn geometry(page:u64,dpi:u64,b:[f64;4])->bool {
    page>0 && (72..=1200).contains(&dpi) && b.iter().all(|v|v.is_finite()) && b[0]<b[2] && b[1]<b[3]
}

fn verify_render_geometry(record:&Value,render:&Value)->Result<()> {
    let page=record["page"].as_u64().context("Missing confirmed page")?;
    let dpi=record["dpi"].as_u64().context("Missing confirmed DPI")?;
    let b:[f64;4]=serde_json::from_value(record["bbox"].clone())?;
    ensure!(geometry(page,dpi,b) && render["requested_bbox"]==record["bbox"] && render["page"]==page && render["dpi"]==dpi,
        "Invalid confirmed PDF region");
    let bounds:[f64;4]=serde_json::from_value(render["page_geometry"]["page_bounds"].clone())?;
    ensure!(geometry(page,dpi,bounds) && bounds[0]<=b[0] && bounds[1]<=b[1] && b[2]<=bounds[2] && b[3]<=bounds[3],"Confirmed region outside page");
    let m:[f64;6]=serde_json::from_value(render["unrotated_page_to_pixel_transform"].clone())?;
    let scale=f64::from(dpi as f32 / 72.);
    ensure!(m.iter().all(|x|x.is_finite()) && (m[0].hypot(m[1])-scale).abs()<1e-6 && (m[2].hypot(m[3])-scale).abs()<1e-6 &&
        (m[0]*m[2]+m[1]*m[3]).abs()<1e-6, "Confirmed region has inconsistent pixel transform");
    let w=render["width"].as_u64().filter(|n|(1..=4096).contains(n)).context("Invalid native render width")? as f64;
    let h=render["height"].as_u64().filter(|n|(1..=4096).contains(n)).context("Invalid native render height")? as f64;
    let mut pixels=[f64::INFINITY,f64::INFINITY,f64::NEG_INFINITY,f64::NEG_INFINITY];
    for (x,y) in [(b[0],b[1]),(b[2],b[1]),(b[0],b[3]),(b[2],b[3])] {
        let px=m[0]*x+m[2]*y+m[4];let py=m[1]*x+m[3]*y+m[5];
        pixels=[pixels[0].min(px),pixels[1].min(py),pixels[2].max(px),pixels[3].max(py)];
    }
    // The tile starts at floor(min) and ends at ceil(max), clamped at the page boundary.
    ensure!([pixels[0],pixels[1],w-pixels[2],h-pixels[3]].iter().all(|n|n.is_finite() && n.abs()<=1.00001),
        "Confirmed PDF region does not map to the delivered native tile"); Ok(())
}

fn source_block<'a>(tex: &'a Value, id: &str, hash: &str) -> Result<&'a Value> {
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Invalid confirmed diagram ID"
    );
    let mut found = tex["blocks"]
        .as_array()
        .context("Missing TeX blocks")?
        .iter()
        .filter(|b| b["id"] == id);
    let block = found
        .next()
        .context("Missing confirmed diagram source block")?;
    let raw = block["text"]
        .as_str()
        .context("Missing confirmed diagram source")?;
    ensure!(
        found.next().is_none()
            && block["kind"] == "equation"
            && files::digest(raw.as_bytes()) == hash,
        "Confirmed diagram source block changed or is ambiguous"
    );
    let diagram = raw.trim();
    let diagram = diagram
        .strip_prefix(r"\[")
        .and_then(|s| s.strip_suffix(r"\]"))
        .or_else(|| {
            diagram
                .strip_prefix("$$")
                .and_then(|s| s.strip_suffix("$$"))
        })
        .unwrap_or(diagram)
        .trim();
    ensure!(
        diagram.starts_with(r"\begin{tikzcd}")
            && diagram.ends_with(r"\end{tikzcd}")
            && diagram.matches(r"\begin{tikzcd}").count() == 1
            && diagram.matches(r"\end{tikzcd}").count() == 1,
        "Confirmed block must be one complete tikzcd"
    );
    let mut equations = tex["equations"]
        .as_array()
        .context("Missing TeX equations")?
        .iter()
        .filter(|eq| {
            eq["line_start"] == block["locator"]["line_start"]
                && eq["line_end"] == block["locator"]["line_end"]
        });
    let eq = equations.next().context("Missing TeX diagram locator")?;
    ensure!(
        equations.next().is_none()
            && eq["numbering"] == "unnumbered"
            && eq["diagram_tex"] == diagram,
        "Ambiguous, numbered or incomplete diagram source"
    );
    Ok(block)
}

// Pixel hashes from distinct PDF engines need not be identical. The user's
// confirmation covers this exact PNG and PDF/region tuple. Only the reviewed
// PNG is staged. The native render records the independent region readback.
pub(crate) fn stage(
    request: &DiagramConfirmation,
    tex: &Value,
    pdf: &Path,
    pdf_sha: &str,
    root: &Path,
    naming: &Value,
) -> Result<Value> {
    ensure!(
        request.confirmed
            && [pdf_sha,request.tex_source_sha256.as_str(),request.source_block_sha256.as_str(),request.reviewed_png_sha256.as_str()].into_iter().all(sha256)
            && request.pdf_sha256 == pdf_sha
            && tex["source_file"]["sha256"] == request.tex_source_sha256,
        "Diagram confirmation belongs to different sources"
    );
    let block = source_block(tex, &request.block_id, &request.source_block_sha256)?;
    let b = request.bbox;
    ensure!(
        request.coordinate_system == crate::pdf_boundary::coordinates()
            && geometry(request.page,request.dpi,b),
        "Invalid confirmed PDF diagram geometry"
    );
    let (bytes, review) = files::read_bound(&request.reviewed_png)?;
    ensure!(
        review["sha256"] == request.reviewed_png_sha256
            && image::guess_format(&bytes)? == image::ImageFormat::Png,
        "Reviewed diagram PNG changed"
    );
    use image::ImageDecoder;
    let decoder = image::codecs::png::PngDecoder::new(std::io::Cursor::new(&bytes))?;
    let (w, h) = decoder.dimensions();
    ensure!(
        w > 0 && h > 0 && w <= 4096 && h <= 4096,
        "Invalid confirmed diagram image dimensions"
    );
    let reviewed = image::DynamicImage::from_decoder(decoder)?.into_rgba8();
    ensure!(
        reviewed.pixels().all(|p| p[3] == 255)
            && reviewed.pixels().any(|p| p.0[..3].iter().any(|&v| v < 192)),
        "Expected an opaque, nonblank confirmed diagram"
    );
    let mut backend = Backend::open(pdf, Some(pdf_sha))?;
    let (native, render) = backend.raster_pixels(request.page, Some(b), request.dpi, false)?;
    ensure!(
        native.width.abs_diff(w) <= 1
            && native.height.abs_diff(h) <= 1
            && native
                .rgba
                .as_ref()
                .chunks_exact(4)
                .any(|p| p[..3].iter().any(|&v| v < 192)),
        "Confirmed diagram dimensions or contents disagree with its PDF region"
    );
    backend.verify()?;
    let bucket = naming["suggested_asset_bucket_relative"]
        .as_str()
        .context("Missing diagram bucket")?;
    let assets = naming["assets_relative"]
        .as_str()
        .context("Missing diagram media root")?;
    ensure!(
        bucket
            .strip_prefix(assets)
            .is_some_and(|s| s.starts_with('/')),
        "Diagram bucket outside media root"
    );
    let digest = &request.reviewed_png_sha256;
    let relative = format!("{bucket}/diagram-{}-{digest}.png", request.block_id);
    ensure!(
        !relative.contains(['[', ']', '#', '^', '|', '%', '\r', '\n']),
        "Unrepresentable diagram media path"
    );
    let target = vault_publish::target(root, &relative, false)?;
    pipeline::ensure_outside_vault(&target)?;
    std::fs::create_dir_all(target.parent().context("Missing diagram directory")?)?;
    vault_publish::target(root, &relative, false)?;
    pipeline::publish(&target, &bytes)?;
    let actual = crate::check_ledger::bind_file(&target)?;
    ensure!(
        actual["sha256"] == review["sha256"],
        "Staged diagram differs from the confirmed PNG"
    );
    Ok(
        json!({"schema_version":1,"label":format!("diagram-{}",request.block_id),"block_id":request.block_id,
        "locator":block["locator"],"source_block_sha256":request.source_block_sha256,"tex_source_sha256":request.tex_source_sha256,
        "pdf_sha256":pdf_sha,"page":request.page,"bbox":request.bbox,"dpi":request.dpi,"coordinate_system":request.coordinate_system,
        "reviewed_png":review,"native_render":render,"relative_path":relative,"asset":actual,"priority_visual_review":false}),
    )
}

fn anchor(record: &Value) -> Result<String> {
    let id = record["block_id"]
        .as_str()
        .context("Missing confirmed diagram block ID")?;
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Invalid diagram anchor"
    );
    Ok(format!("diagram-{id}"))
}

/// Replace only the unchanged, source-marked raw diagram in this scaffold.
pub(crate) fn embed(scaffold: &str, tex: &Value, record: &Value) -> Result<String> {
    let id = record["block_id"]
        .as_str()
        .context("Missing confirmed diagram block ID")?;
    let block = source_block(
        tex,
        id,
        record["source_block_sha256"]
            .as_str()
            .context("Missing source diagram digest")?,
    )?;
    let path = record["relative_path"]
        .as_str()
        .context("Missing staged diagram path")?;
    let anchor = anchor(record)?;
    let marker = format!("<!-- {id} (equation) -->");
    let original = format!(
        "{marker}\n{}\n\n",
        block["text"]
            .as_str()
            .context("Missing source diagram text")?
            .trim()
    );
    ensure!(
        scaffold.matches(&marker).count() == 1
            && scaffold.matches(&original).count() == 1
            && !scaffold.contains(&format!("^{anchor}"))
            && !scaffold.contains(&format!("![[{path}]]")),
        "Diagram no longer has a unique original scaffold block"
    );
    let replacement = format!("{marker}\n![[{path}]] ^{anchor}\n\n");
    let candidate = scaffold.replacen(&original, &replacement, 1);
    verify_placement(&candidate, &crate::inventory::inspect(&candidate)?, record)?;
    Ok(candidate)
}

fn verify_placement(
    raw: &str,
    inventory: &crate::inventory::Inventory,
    record: &Value,
) -> Result<()> {
    let id = record["block_id"]
        .as_str()
        .context("Missing confirmed diagram block ID")?;
    let path = record["relative_path"]
        .as_str()
        .context("Missing confirmed diagram path")?;
    let anchor = anchor(record)?;
    let normalized = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r',"\n");
    let marker = format!("<!-- {id} (equation) -->");
    let embed = format!("![[{path}]] ^{anchor}");
    let mut matches = normalized
        .lines()
        .enumerate()
        .filter(|(_, line)| *line == marker);
    let (index, _) = matches.next().context("Missing diagram source marker")?;
    ensure!(
        matches.next().is_none() && normalized.lines().nth(index + 1) == Some(embed.as_str()),
        "Diagram is outside its confirmed block"
    );
    let line = index + 2;
    ensure!(
        inventory.anchors.get(&anchor) == Some(&line)
            && inventory
                .resources
                .iter()
                .filter(|(p, _, _)| p == path)
                .count()
                == 1
            && inventory
                .resources
                .iter()
                .any(|(p, n, kind)| p == path && *n == line && *kind == "wiki"),
        "Confirmed diagram is absent, duplicated or hidden"
    );
    Ok(())
}

/// Recheck the hash-bound prepare receipt against the final inventory and
/// the resource actually used by this note (including a translated note).
pub(crate) fn verify_delivery(
    tex: &Value,
    record: &Value,
    pdf_sha: &str,
    root: &Path,
    raw: &str,
    inventory: &crate::inventory::Inventory,
) -> Result<()> {
    let id = record["block_id"]
        .as_str()
        .context("Missing confirmed diagram ID")?;
    let block = source_block(
        tex,
        id,
        record["source_block_sha256"]
            .as_str()
            .context("Missing source diagram digest")?,
    )?;
    let render = &record["native_render"];
    let sha = record["reviewed_png"]["sha256"]
        .as_str()
        .context("Missing reviewed diagram SHA")?;
    let relative = record["relative_path"]
        .as_str()
        .context("Missing confirmed media path")?;
    verify_render_geometry(record,render)?;
    ensure!(
        sha256(sha) && sha256(pdf_sha) && record["tex_source_sha256"].as_str().is_some_and(sha256)
            && record["source_block_sha256"].as_str().is_some_and(sha256)
            && record["schema_version"] == 1
            && record["pdf_sha256"] == pdf_sha
            && render["source_file"]["sha256"] == pdf_sha
            && render["backend"] == "pdfcraft-render"
            && record["tex_source_sha256"] == tex["source_file"]["sha256"]
            && record["locator"] == block["locator"]
            && render["coordinate_system"] == crate::pdf_boundary::coordinates()
            && record["coordinate_system"] == render["coordinate_system"]
            && render["pixel_sha256"]
                .as_str()
                .is_some_and(sha256)
            && record["asset"]["sha256"] == sha
            && relative.ends_with(&format!("/diagram-{id}-{sha}.png")),
        "Invalid confirmed diagram evidence"
    );
    verify_placement(raw, inventory, record)?;
    let actual = crate::check_ledger::bind_file(&vault_publish::target(root, relative, false)?)?;
    ensure!(
        actual["sha256"] == sha,
        "The delivered diagram differs from the reviewed PNG"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmed_delivery_roundtrips_from_pdf_through_bound_context() -> Result<()> {
        use lopdf::{dictionary,Document,Object,Stream};
        let project=tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())?;
        let project_dir=files::canonical(project.path())?;
        let work=project_dir.join(".z2o_work").join("diagram");
        let root=work.join("output").join("assets");
        std::fs::create_dir_all(&root)?;
        let pdf=work.join("source.pdf");
        let mut doc=Document::with_version("1.5");
        let pages=doc.new_object_id();
        let drawing=doc.add_object(Stream::new(dictionary!{},b"0 g 15 35 10 10 re f".to_vec()));
        let page=doc.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"Contents"=>drawing,"Resources"=>dictionary!{}});
        doc.objects.insert(pages,Object::Dictionary(dictionary!{"Type"=>"Pages","Kids"=>vec![Object::Reference(page)],"Count"=>1,
            "MediaBox"=>vec![0.into(),0.into(),80.into(),80.into()]}));
        let catalog=doc.add_object(dictionary!{"Type"=>"Catalog","Pages"=>pages});doc.trailer.set("Root",catalog);doc.save(&pdf)?;
        let pdf_binding=crate::check_ledger::bind_file(&pdf)?;
        let pdf_sha=pdf_binding["sha256"].as_str().unwrap();
        let bbox=[10.,20.,55.,55.];
        let (bytes,_)=Backend::open(&pdf,Some(pdf_sha))?.raster(1,Some(bbox),144,false)?;
        let reviewed=work.join("reviewed.png");std::fs::write(&reviewed,&bytes)?;
        let raw=r"\begin{tikzcd}A \arrow[r] & B\end{tikzcd}";
        let source_tex=work.join("source.tex");std::fs::write(&source_tex,format!("\n\n{raw}\n"))?;
        let tex_file=crate::check_ledger::bind_file(&source_tex)?;
        let tex=json!({"source_file":tex_file,"blocks":[{"id":"b3","kind":"equation","text":raw,"locator":{"line_start":3,"line_end":3}}],
            "equations":[{"line_start":3,"line_end":3,"numbering":"unnumbered","diagram_tex":raw}]});
        let request=DiagramConfirmation{block_id:"b3".into(),source_block_sha256:files::digest(raw.as_bytes()),
            tex_source_sha256:tex_file["sha256"].as_str().unwrap().into(),pdf_sha256:pdf_sha.into(),page:1,
            coordinate_system:crate::pdf_boundary::coordinates(),bbox,dpi:144,reviewed_png:reviewed,
            reviewed_png_sha256:files::digest(&bytes),confirmed:true};
        let row=stage(&request,&tex,&pdf,pdf_sha,&root,&json!({"suggested_asset_bucket_relative":"media/paper","assets_relative":"media"}))?;
        let source=format!("<!-- b3 (equation) -->\n{raw}\n\n");
        let note=embed(&source,&tex,&row)?;
        let bound_json=|name:&str,value:&Value|->Result<Value>{
            let file=work.join(name);std::fs::write(&file,serde_json::to_vec(value)?)?;crate::check_ledger::bind_file(&file)
        };
        let tex_binding=bound_json("tex.json",&tex)?;
        let prepare=bound_json("prepare.json",&json!({"tex_structure":tex_binding,"confirmed_diagrams":[row],"staged_media":[row]}))?;
        let context=bound_json("paper-context.json",&json!({"schema_version":1,"work_dir":work,"project_root":project_dir,
            "run_id":"diagram","pdf":pdf_binding,"prepare_result":prepare}))?;
        for ending in ["\n","\r\n","\r"] {
            let note=format!("\u{feff}{}",note.replace('\n',ending));
            let inv=crate::inventory::inspect(&note)?;
            verify_delivery(&tex,&row,pdf_sha,&root,&note,&inv)?;
            assert_eq!(crate::paper_item::verified_diagram_lines(&context,&tex_binding,&tex,&root,&note,&inv)?,
                [3u64].into_iter().collect());
        }
        let inv=crate::inventory::inspect(&note)?;
        for (field,value) in [("bbox",Value::Null),("bbox",json!([55,20,10,55])),("bbox",json!([10,20,55])),
            ("bbox",json!([13,20,58,55])),("page",json!(0)),("dpi",json!(71)),("dpi",json!(1201))] {
            let mut bad=row.clone();bad[field]=value.clone();
            bad["native_render"][if field=="bbox" {"requested_bbox"} else {field}]=value;
            assert!(verify_delivery(&tex,&bad,pdf_sha,&root,&note,&inv).is_err(),"{field}");
        }
        let mut bad=row.clone();bad["native_render"]["requested_bbox"]=json!([10,21,55,56]);
        assert!(verify_delivery(&tex,&bad,pdf_sha,&root,&note,&inv).is_err());
        bad=row.clone();bad["native_render"]["pixel_sha256"]=json!("A".repeat(64));
        assert!(verify_delivery(&tex,&bad,pdf_sha,&root,&note,&inv).is_err());
        let upper="F".repeat(64);bad=row.clone();bad["pdf_sha256"]=json!(upper);bad["native_render"]["source_file"]["sha256"]=json!(upper);
        assert!(verify_delivery(&tex,&bad,&upper,&root,&note,&inv).is_err());
        std::fs::write(root.join(row["relative_path"].as_str().unwrap()),b"changed")?;
        assert!(crate::paper_item::verified_diagram_lines(&context,&tex_binding,&tex,&root,&note,&inv).is_err());
        Ok(())
    }

    #[test]
    fn confirmed_image_requires_its_unique_source_and_visible_position() {
        let raw = r"\begin{tikzcd}X \arrow[r] & Y\end{tikzcd}";
        let digest = files::digest(raw.as_bytes());
        let tex = json!({"blocks":[{"id":"main-tex-b2","kind":"equation","text":raw,"locator":{"line_start":3,"line_end":3}}],
            "equations":[{"line_start":3,"line_end":3,"numbering":"unnumbered","diagram_tex":raw}]});
        let record = json!({"block_id":"main-tex-b2","source_block_sha256":digest,"relative_path":"media/confirmed.png"});
        let source = format!("<!-- main-tex-b2 (equation) -->\n{raw}\n\n");
        let candidate = embed(&source, &tex, &record).unwrap();
        assert!(candidate.contains("![[media/confirmed.png]] ^diagram-main-tex-b2"));
        for changed in [
            candidate.replace("media/confirmed.png", "media/other.png"),
            candidate.replace("<!-- main-tex-b2 (equation) -->", ""),
            format!("{candidate}\n![[media/confirmed.png]]\n"),
            format!("\x60\x60\x60text\n{candidate}\x60\x60\x60\n"),
        ] {
            assert!(verify_placement(
                &changed,
                &crate::inventory::inspect(&changed).unwrap(),
                &record
            )
            .is_err());
        }
        assert!(embed(&format!("{source}{source}"), &tex, &record).is_err());
        let mut other = tex.clone();
        other["blocks"][0]["text"] = json!(r"\begin{tikzcd}Y \arrow[r] & X\end{tikzcd}");
        assert!(embed(&source, &other, &record).is_err());
    }
}
