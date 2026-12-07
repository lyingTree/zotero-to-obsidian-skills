//! Named intra-document link evidence, with the same coordinate system as layout.
use super::{array, deref, number, ordered, point, Pdf};
use anyhow::{ensure, Context, Result};
use lopdf::{Document, Object, ObjectId};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

const MAX_DESTINATIONS: usize = 20_000;
const MAX_ANNOTATIONS: usize = 100_000;

fn destination_name(object: &Object) -> Option<&str> {
    let bytes = match object {
        Object::Name(bytes) | Object::String(bytes, _) => bytes,
        _ => return None,
    };
    let name = std::str::from_utf8(bytes).ok()?;
    (!name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)).then_some(name)
}

type Targets<'a> = BTreeMap<&'a str, Option<&'a Object>>;

fn insert_target<'a>(targets: &mut Targets<'a>, name: &'a str, target: &'a Object) {
    targets.entry(name).and_modify(|entry| *entry = None).or_insert(Some(target));
}

fn name_tree<'a>(doc: &'a Document, node: &'a Object, depth: usize, seen: &mut HashSet<ObjectId>,
    targets: &mut Targets<'a>, budget: &mut usize) -> Result<()> {
    ensure!(depth <= 64 && *budget > 0, "PDF named destination tree exceeds evidence budget");
    *budget -= 1;
    if let Object::Reference(id) = node { ensure!(seen.insert(*id), "Repeated PDF destination tree node"); }
    let node = deref(doc, node)?.as_dict()?;
    if let Ok(names) = node.get(b"Names") {
        let pairs = deref(doc, names)?.as_array()?;
        ensure!(pairs.len() % 2 == 0 && pairs.len() / 2 <= *budget, "Invalid or oversized PDF destination pairs");
        *budget -= pairs.len() / 2;
        for pair in pairs.chunks_exact(2) {
            if let Some(name) = destination_name(deref(doc, &pair[0])?) {
                insert_target(targets, name, &pair[1]);
            }
        }
    }
    if let Ok(kids) = node.get(b"Kids") {
        for kid in deref(doc, kids)?.as_array()? {
            name_tree(doc, kid, depth + 1, seen, targets, budget)?;
        }
    }
    Ok(())
}

impl Pdf {
    pub(crate) fn named_link_evidence(&self) -> Result<Value> {
        let doc = &self.doc;
        let catalog = doc.catalog()?;
        let mut targets = BTreeMap::new();
        let mut budget = MAX_DESTINATIONS;
        if let Ok(old) = catalog.get(b"Dests") {
            let dictionary = deref(doc, old)?.as_dict()?;
            for (name, target) in dictionary.iter() {
                ensure!(budget > 0, "PDF direct destinations exceed evidence budget");
                budget -= 1;
                if let Ok(name) = std::str::from_utf8(name) {
                    if !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control) {
                        insert_target(&mut targets, name, target);
                    }
                }
            }
        }
        if let Ok(names) = catalog.get(b"Names") {
            if let Ok(root) = deref(doc, names)?.as_dict()?.get(b"Dests") {
                name_tree(doc, root, 0, &mut HashSet::new(), &mut targets, &mut budget)?;
            }
        }

        let pages: BTreeMap<_, _> = self.pages.iter().map(|(&page, &object)| (object, page)).collect();
        let mut destinations = BTreeMap::new();
        let mut unresolved = Vec::new();
        for (name, target) in targets {
            let location = target.and_then(|value| self.named_target(value, &pages).ok());
            if let Some(location) = location { destinations.insert(name, location); }
            else { unresolved.push(name); }
        }
        let mut annotations = Vec::new();
        let mut budget = MAX_ANNOTATIONS;
        for (&page, &id) in &self.pages {
            let page_dict = doc.get_object(id)?.as_dict()?;
            let Ok(raw) = page_dict.get(b"Annots") else { continue };
            let entries = deref(doc, raw)?.as_array()?;
            ensure!(entries.len() <= budget, "PDF annotations exceed evidence budget");
            budget -= entries.len();
            let matrix = self.geometry(u64::from(page))?.matrix;
            for raw in entries {
                let Ok(annotation) = deref(doc, raw).and_then(|value| Ok(value.as_dict()?)) else { continue };
                if !annotation.get(b"Subtype").and_then(Object::as_name).is_ok_and(|kind| kind == b"Link") { continue; }
                let target = match (annotation.get(b"Dest"), annotation.get(b"A")) {
                    (Ok(value), Err(_)) => Some(value),
                    (Err(_), Ok(action)) => deref(doc, action).ok().and_then(|action| action.as_dict().ok()).and_then(|action| {
                        (action.get(b"S").and_then(Object::as_name).ok()? == b"GoTo")
                            .then(|| action.get(b"D").ok()).flatten()
                    }),
                    _ => None,
                };
                let Some(name) = target.and_then(|value| deref(doc, value).ok()).and_then(destination_name) else { continue };
                if !destinations.contains_key(name) { continue; }
                let Ok(rect) = annotation.get(b"Rect").ok().context("Missing link rectangle").and_then(|value| array::<4>(doc, value)) else { continue };
                let from = point(matrix, rect[0], rect[1]);
                let to = point(matrix, rect[2], rect[3]);
                let box_points = ordered([from[0], from[1], to[0], to[1]]);
                if !box_points.iter().all(|n| n.is_finite()) || box_points[0] == box_points[2] || box_points[1] == box_points[3] { continue; }
                annotations.push(json!({"page":page,"bbox":box_points,"destination":name}));
            }
        }
        Ok(json!({"schema_version":1,"coordinate_system":"unrotated_top_left_pt",
            "destinations":destinations,"annotations":annotations,"unresolved_destinations":unresolved}))
    }

    fn named_target(&self, value: &Object, pages: &BTreeMap<ObjectId, u32>) -> Result<Value> {
        let doc = &self.doc;
        let value = deref(doc, value)?;
        let value = if let Object::Dictionary(dict) = value { deref(doc, dict.get(b"D")?)? } else { value };
        let arguments = value.as_array()?;
        let [page_ref, kind, x, y, _zoom] = arguments.as_slice() else { anyhow::bail!("Unsupported PDF destination arguments") };
        ensure!(deref(doc, kind)?.as_name()? == b"XYZ", "Unsupported PDF destination type");
        let page = pages.get(&page_ref.as_reference()?).context("PDF destination page is outside the page tree")?;
        let matrix = self.geometry(u64::from(*page))?.matrix;
        let xy = point(matrix, number(deref(doc, x)?)?, number(deref(doc, y)?)?);
        ensure!(xy.iter().all(|n| n.is_finite()), "Non-finite PDF destination coordinates");
        Ok(json!({"page":page,"point":xy}))
    }
}
