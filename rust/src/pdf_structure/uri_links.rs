//! Page-one URI annotations use the native layout coordinate system.
//! Cache this field with a new PDF layout key so older receipts stay intact.
use super::{array, deref, ordered, point, Pdf};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

impl Pdf {
    pub(crate) fn first_page_uri_links(&self) -> Result<Value> {
        let id = self.pages.get(&1).context("Missing PDF first page")?;
        let page = self.doc.get_object(*id)?.as_dict()?;
        let mut links = Vec::new();
        if let Ok(raw) = page.get(b"Annots") {
            let entries = deref(&self.doc, raw)?.as_array()?;
            ensure!(
                entries.len() <= 4096,
                "First-page annotation budget exceeded"
            );
            let geometry = self.geometry(1)?;
            let transform = geometry.matrix;
            for entry in entries {
                let annot = deref(&self.doc, entry)?.as_dict()?;
                if deref(&self.doc,annot.get(b"Subtype")?)?.as_name()? != b"Link" {
                    continue;
                }
                let Ok(action) = annot.get(b"A") else {
                    continue;
                };
                let action = deref(&self.doc, action)?.as_dict()?;
                if deref(&self.doc,action.get(b"S")?)?.as_name()? != b"URI" {
                    continue;
                }
                ensure!(
                    annot.get(b"Dest").is_err() && action.get(b"Next").is_err(),
                    "Ambiguous PDF URI action"
                );
                let uri = deref(&self.doc, action.get(b"URI")?)?.as_str()?;
                let uri = std::str::from_utf8(uri)?;
                ensure!(
                    uri.len() <= 4096 && !uri.chars().any(char::is_control),
                    "Invalid PDF URI"
                );
                let rect = array::<4>(&self.doc, annot.get(b"Rect")?)?;
                ensure!(
                    rect[0] < rect[2] && rect[1] < rect[3],
                    "Unordered PDF URI rectangle"
                );
                let a = point(transform, rect[0], rect[1]);
                let b = point(transform, rect[2], rect[3]);
                let bbox = ordered([a[0], a[1], b[0], b[1]]);
                ensure!(
                    bbox.iter().all(|x| x.is_finite())
                        && bbox[0] < bbox[2]
                        && bbox[1] < bbox[3]
                        && super::inside(geometry.bounds, bbox),
                    "Invalid PDF URI rectangle"
                );
                // Flags, when present, must parse. Invisible, hidden and no-view links cannot prove a byline.
                let flags = match annot.get(b"F") {
                    Ok(value) => deref(&self.doc, value)?.as_i64()?,
                    Err(_) => 0,
                };
                ensure!(
                    flags >= 0 && flags & (1 | 2 | 32) == 0,
                    "Hidden first-page URI link"
                );
                links.push(json!({"page":1,"uri":uri,"bbox":bbox}));
            }
        }
        Ok(
            json!({"schema_version":1,"page":1,"coordinate_system":"unrotated_top_left_pt","links":links}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object};

    fn first_page(flags: i64, extra_dest: bool, chain: bool, rect: [i64; 4]) -> Result<Value> {
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();
        let uri_kind=doc.add_object(Object::Name(b"URI".to_vec()));
        let link_kind=doc.add_object(Object::Name(b"Link".to_vec()));
        let mut action = dictionary! {"S"=>uri_kind,"URI"=>Object::string_literal("https://orcid.org/0000-0002-4632-337X")};
        if chain {
            action.set("Next",dictionary!{"S"=>"URI","URI"=>Object::string_literal("mailto:someone@example.org")});
        }
        let action = doc.add_object(action);
        let mut annot = dictionary! {"Type"=>"Annot","Subtype"=>link_kind,"F"=>flags,"A"=>action,
        "Rect"=>Object::Array(rect.into_iter().map(Object::Integer).collect())};
        if extra_dest {
            annot.set("Dest", Object::Name(b"another".to_vec()));
        }
        let annot = doc.add_object(annot);
        let unrelated=doc.add_object(dictionary!{"Subtype"=>link_kind,"Dest"=>"local","A"=>dictionary!{"S"=>"GoTo","D"=>"local","Next"=>dictionary!{"S"=>"GoTo","D"=>"another"}}});
        let page=doc.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"Annots"=>vec![Object::Reference(unrelated),Object::Reference(annot)],"Rotate"=>90,"UserUnit"=>2,
            "CropBox"=>vec![10.into(),20.into(),190.into(),170.into()]});
        doc.objects.insert(
            pages,
            Object::Dictionary(
                dictionary! {"Type"=>"Pages","Count"=>1,"Kids"=>vec![Object::Reference(page)],
                "MediaBox"=>vec![0.into(),0.into(),200.into(),200.into()]},
            ),
        );
        let catalog = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes)?;
        Pdf::from_bytes(&bytes)?.first_page_uri_links()
    }
    #[test]
    fn uri_annotations_require_visible_unambiguous_original_page_geometry() {
        let rect = [20, 120, 30, 140];
        let data = first_page(4, false, false, rect).unwrap();
        assert_eq!(data["coordinate_system"], "unrotated_top_left_pt");
        let links = data["links"].as_array().unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0]["page"], 1);
        assert_eq!(links[0]["uri"], "https://orcid.org/0000-0002-4632-337X");
        assert_eq!(links[0]["bbox"], json!([20., 60., 40., 100.]));
        for flags in [1, 2, 32, 36] {
            assert!(first_page(flags, false, false, rect).is_err());
        }
        assert!(first_page(0, true, false, rect).is_err());
        assert!(first_page(0, false, true, rect).is_err());
        for invalid in [[20, 120, 20, 140], [30, 120, 20, 140], [1, 120, 30, 140]] {
            assert!(first_page(0, false, false, invalid).is_err());
        }
    }
}
