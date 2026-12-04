use serde_json::{json, Value};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests {
    use super::*;

    fn page(text: &str) -> Value {
        json!({"blocks":[{"id":"p1", "kind":"paragraph","bbox":[10,10,100,30],"text":text}]})
    }

    #[test]
    fn majority_wins_and_failures_are_reported() {
        let (result, _) = select(vec![
            ("pdfcraft", page("wrong order"), false),
            ("mupdf", page("correct order"), false),
            ("poppler", page("correct order"), false),
        ], json!([]));
        assert_eq!(result["extraction_comparison"]["selected"], "mupdf");
        assert_eq!(result["blocks"][0]["text"], "correct order");

        let failure = json!([{"engine":"poppler","error":"load failed"}]);
        let (result, _) = select(vec![
            ("pdfcraft", page("one"), false), ("mupdf", page("two"), false),
        ], failure.clone());
        assert_eq!(result["extraction_comparison"]["selected"], "pdfcraft");
        assert_eq!(result["extraction_comparison"]["requires_review"], true);
        assert_eq!(result["extraction_comparison"]["failures"], failure);
    }

    #[test]
    fn aligned_region_repairs_text_without_replacing_anchor() {
        let base = page("incorrect");
        let mut repaired = base.clone();
        let first = page("correct");
        let second = page("correct");
        let decisions = reconcile_blocks(&mut repaired, &base, &[("mupdf", &first), ("poppler", &second)]);
        assert_eq!(decisions.len(), 1);
        assert_eq!(repaired["blocks"][0]["id"], "p1");
        assert_eq!(repaired["blocks"][0]["text"], "correct");
    }

    #[test]
    fn summary_distinguishes_failures_from_engines_that_could_not_start() {
        let pages = [json!({"extraction_comparison":{
            "selected":"pdfcraft", "candidates":[{"engine":"pdfcraft"}],
            "failures":[{"engine":"mupdf"},{"engine":"poppler","attempted":false}],
            "region_decisions":[]
        }})];
        let summary = summarize(&pages, &[json!({"page":1,"id":"p1"})]);
        assert_eq!(summary["engines"]["pdfcraft"]["selected_pages"], 1);
        assert_eq!(summary["engines"]["mupdf"]["failed_pages"], 1);
        assert_eq!(summary["engines"]["poppler"]["unavailable_pages"], 1);
        assert_eq!(summary["engines"]["poppler"]["attempted_pages"], 0);
        assert_eq!(summary["review_pages"][0]["visual_region_count"], 1);
    }
}

fn words(page: &Value) -> Vec<String> {
    let mut result = Vec::new();
    for block in page["blocks"].as_array().into_iter().flatten() {
        result.extend(block["text"].as_str().unwrap_or("").split_whitespace().map(str::to_owned));
    }
    result
}

fn bad_blocks(page: &Value) -> usize {
    page["blocks"].as_array().into_iter().flatten()
        .filter(|block| block["garbled"] == true).count()
}

fn multiset(words: &[String]) -> BTreeMap<&str, usize> {
    let mut result = BTreeMap::new();
    for word in words {
        *result.entry(word.as_str()).or_default() += 1;
    }
    result
}


fn bbox(block: &Value) -> Option<[f64; 4]> {
    let coords = block["bbox"].as_array()?;
    if coords.len() != 4 {
        return None;
    }
    let b = [coords[0].as_f64()?, coords[1].as_f64()?, coords[2].as_f64()?, coords[3].as_f64()?];
    (b.iter().all(|v| v.is_finite()) && b[2] > b[0] && b[3] > b[1]).then_some(b)
}

fn same_region(a: &Value, b: &Value) -> bool {
    if a["kind"] != b["kind"] {
        return false;
    }
    let (Some(a), Some(b)) = (bbox(a), bbox(b)) else { return false };
    let overlap = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0)
        * (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let area = |r: [f64; 4]| (r[2] - r[0]) * (r[3] - r[1]);
    overlap >= 0.70 * area(a).max(area(b))
}

fn reconcile_blocks(
    page: &mut Value, basis: &Value, alternatives: &[(&'static str, &Value)],
) -> Vec<Value> {
    let Some(base) = basis["blocks"].as_array() else { return Vec::new() };
    if base.len() > 1024 || alternatives.iter().any(|(_, document)| {
        document["blocks"].as_array().is_some_and(|blocks| blocks.len() > 1024)
    }) {
        return Vec::new();
    }
    let mut decisions = Vec::new();
    for (index, block) in base.iter().enumerate() {
        if !matches!(block["kind"].as_str(), Some("paragraph" | "reference" | "caption")) {
            continue;
        }
        let votes = alternatives.iter().filter_map(|(name, document)| {
            let blocks = document["blocks"].as_array()?;
            let mut aligned = blocks.iter().filter(|candidate| same_region(block, candidate));
            let candidate = aligned.next()?;
            if aligned.next().is_some()
                || base.iter().filter(|other| same_region(other, candidate)).take(2).count() != 1
                || candidate["garbled"] == true
            {
                return None;
            }
            let words = candidate["text"].as_str()?.split_whitespace().collect::<Vec<_>>();
            (!words.is_empty()).then_some((*name, candidate, words))
        }).collect::<Vec<_>>();
        let [first, second] = votes.as_slice() else { continue };
        if first.2 != second.2 || block["text"].as_str().is_some_and(|text| {
            text.split_whitespace().eq(first.2.iter().copied())
        }) {
            continue;
        }

        // Keep the anchor, geometry, figure association and visual review flags
        // owned by the selected layout. Change only the agreed reading.
        let text = first.1["text"].clone();
        page["blocks"][index]["text"] = text.clone();
        if block["kind"] == "caption" {
            for figure in page["figure_candidates"].as_array_mut().into_iter().flatten() {
                if figure["block_id"] == block["id"] {
                    figure["caption_text"] = text.clone();
                }
            }
        }
        decisions.push(json!({"block_id":block["id"], "bbox":block["bbox"],
            "kind":block["kind"], "supporting_engines":[first.0,second.0]}));
    }
    decisions
}

pub(crate) fn select(candidates: Vec<(&'static str, Value, bool)>, failures: Value) -> (Value, bool) {
    let tokens: Vec<_> = candidates.iter().map(|(_, page, _)| words(page)).collect();
    let signatures: Vec<_> = tokens.iter().map(|words| multiset(words)).collect();
    let mut winner = 0;
    let mut best = (false, 0, 0);
    for (i, (_, page, _)) in candidates.iter().enumerate() {
        let ordered_agreement = tokens.iter().enumerate()
            .filter(|(j, other)| i != *j && !other.is_empty() && &tokens[i] == *other).count();
        let content_agreement = signatures.iter().enumerate()
            .filter(|(j, other)| i != *j && !other.is_empty() && &signatures[i] == *other).count();
        let score = (!tokens[i].is_empty() && bad_blocks(page) == 0, ordered_agreement, content_agreement);
        if score > best {
            winner = i;
            best = score;
        }
    }
    let disagreement = tokens.iter().enumerate().any(|(i, words)| {
        i != winner && !words.is_empty() && words != &tokens[winner]
    });
    let summaries = candidates.iter().zip(&tokens).map(|((name, page, _), words)| {
        json!({"engine":name, "words":words.len(), "garbled_blocks":bad_blocks(page),
            "two_column":page["two_column"]})
    }).collect::<Vec<_>>();
    let (name, basis, references) = &candidates[winner];
    let mut page = basis.clone();
    let alternatives = candidates.iter().enumerate().filter(|(i, _)| *i != winner)
        .map(|(_, (name, candidate, _))| (*name, candidate)).collect::<Vec<_>>();
    let region_decisions = reconcile_blocks(&mut page, basis, &alternatives);
    page["extraction_comparison"] = json!({
        "selected":name, "candidates":summaries, "failures":failures,
        "word_order_disagreement":disagreement, "region_decisions":region_decisions,
        "requires_review":disagreement && best.1 == 0,
    });
    (page, *references)
}

pub(crate) fn summarize(pages: &[Value], visual_items: &[Value]) -> Value {
    let mut engines = serde_json::Map::new();
    for name in ["pdfcraft", "mupdf", "poppler"] {
        let mut succeeded = 0;
        let mut failed = 0;
        let mut unavailable = 0;
        let mut selected = 0;
        for page in pages {
            let comparison = &page["extraction_comparison"];
            let page_failed = comparison["failures"].as_array().into_iter().flatten()
                .find(|failure| failure["engine"] == name);
            let page_succeeded = comparison["candidates"].as_array().into_iter().flatten()
                .any(|candidate| candidate["engine"] == name);
            match page_failed {
                Some(failure) if failure["attempted"] == false => unavailable += 1,
                Some(_) => failed += 1,
                None if page_succeeded => succeeded += 1,
                None => {}
            }
            selected += (comparison["selected"] == name) as usize;
        }
        engines.insert(name.into(), json!({
            "attempted_pages":succeeded + failed,
            "succeeded_pages":succeeded,
            "failed_pages":failed,
            "unavailable_pages":unavailable,
            "selected_pages":selected,
        }));
    }
    let mut review_pages = BTreeMap::<u64, Vec<&Value>>::new();
    for item in visual_items {
        if let Some(page) = item["page"].as_u64() {
            review_pages.entry(page).or_default().push(item);
        }
    }
    let mut remaining = Vec::new();
    for (i, page) in pages.iter().enumerate() {
        let number = (i + 1) as u64;
        let comparison = &page["extraction_comparison"];
        let failures = comparison["failures"].as_array().map(Vec::as_slice).unwrap_or_default();
        let regions = review_pages.get(&number).map(Vec::as_slice).unwrap_or_default();
        if !failures.is_empty() || !regions.is_empty() {
            remaining.push(json!({
                "page":number,
                "selected_engine":comparison["selected"],
                "engine_failures":failures,
                "visual_region_count":regions.len(),
            }));
        }
    }
    json!({
        "engines":engines,
        "review_pages":remaining,
        "region_repairs":pages.iter().filter_map(|page| page["extraction_comparison"]["region_decisions"].as_array())
            .map(Vec::len).sum::<usize>(),
    })
}
