use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};

const PREFIX: &str = "{{z2o-math:";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_math_once_and_rejects_hidden_or_missing_ids() {
        let source = "# Title $a$\n\nText $$b$$ and $c$.\n\n$$\nd = 4\n$$\n";
        let protected = protect(source).unwrap();
        assert_eq!(protected.restore(&protected.text).unwrap(), source);
        let id = "{{z2o-math:2}}";
        for replacement in ["", "{{z2o-math:1}}", "${{z2o-math:2}}$", "`{{z2o-math:2}}`"] {
            assert!(protected.restore(&protected.text.replace(id, replacement)).is_err());
        }
    }
}

pub(crate) fn inline_regex() -> Result<fancy_regex::Regex> {
    Ok(fancy_regex::Regex::new(r"(?<![\\$])(?:\$\$(?!\$)(?:\\.|[^$\\\r\n])+(?<!\\)\$\$(?!\$)|\$(?!\$)(?:\\.|[^$\\\r\n])+(?<!\\)\$(?!\$))")?)
}

pub(crate) struct MathTemplate {
    pub(crate) text: String,
    formulas: Vec<(String, bool)>,
}

pub(crate) fn protect(source: &str) -> Result<MathTemplate> {
    ensure!(!source.contains(PREFIX), "Source uses the reserved math placeholder prefix");
    let normalized = source.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<_> = normalized.split('\n').collect();
    let visible = crate::inventory::visible(&normalized, false);
    let inventory = crate::inventory::inspect(&normalized)?;
    let ranges: BTreeMap<_, _> = inventory.events.iter().flat_map(|(end, events)| {
        events.iter().filter_map(move |(kind, start)| (*kind == "formula").then_some((*start, *end)))
    }).collect();
    let inline = inline_regex()?;
    let mut output = Vec::new();
    let mut formulas = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        if let Some(&end) = ranges.get(&(index + 1)) {
            let math = lines.get(index..end).context("Invalid display math range")?.join("\n");
            formulas.push((math, true));
            output.push(format!("{PREFIX}{}}}}}", formulas.len()));
            index = end;
            continue;
        }
        let original = lines[index];
        let safe = &visible[index];
        let offsets: Vec<_> = original.char_indices().map(|(at, _)| at)
            .chain([original.len()]).collect();
        let mut result = String::new();
        let mut cursor = 0;
        for found in inline.find_iter(safe) {
            let found = found?;
            let start = *offsets.get(safe[..found.start()].chars().count()).context("Math start column")?;
            let end = *offsets.get(safe[..found.end()].chars().count()).context("Math end column")?;
            let math = &original[start..end];
            ensure!(math == found.as_str(), "Masked inline math does not map to the original line");
            result.push_str(&original[cursor..start]);
            formulas.push((math.to_owned(), false));
            result.push_str(&format!("{PREFIX}{}}}}}", formulas.len()));
            cursor = end;
        }
        result.push_str(&original[cursor..]);
        output.push(result);
        index += 1;
    }
    Ok(MathTemplate { text: output.join("\n"), formulas })
}

pub(crate) fn uses_placeholders(note: &str) -> bool {
    note.contains(PREFIX)
}

impl MathTemplate {
    pub(crate) fn restore(&self, draft: &str) -> Result<String> {
        let matcher = regex::Regex::new(r"\{\{z2o-math:([1-9][0-9]*)\}\}")?;
        let mut used = BTreeSet::new();
        let mut output = String::new();
        let visible = crate::inventory::visible(draft, false);
        for (index, line) in draft.split('\n').enumerate() {
            if index > 0 {
                output.push('\n');
            }
            let mut cursor = 0;
            let mut line_out = String::new();
            let safe = crate::validate::mask_delimited(&visible[index], '$');
            let mut visible_tokens = matcher.find_iter(&safe).map(|m| m.as_str());
            for hit in matcher.captures_iter(line) {
                let span = hit.get(0).unwrap();
                ensure!(visible_tokens.next() == Some(span.as_str()),
                    "Formula placeholder occurs inside hidden Markdown");
                let id: usize = hit[1].parse()?;
                ensure!(used.insert(id), "Repeated formula placeholder {id}");
                let (value, display) = self.formulas.get(id - 1).context("Unknown formula placeholder")?;
                ensure!(!display || line.trim() == span.as_str(),
                    "Display formula placeholder must occupy a standalone line");
                line_out.push_str(&line[cursor..span.start()]);
                line_out.push_str(value);
                cursor = span.end();
            }
            line_out.push_str(&line[cursor..]);
            ensure!(!line_out.contains(PREFIX), "Malformed formula placeholder");
            output.push_str(&line_out);
        }
        ensure!(used.len() == self.formulas.len(), "Missing protected formula placeholders");
        Ok(output)
    }
}
