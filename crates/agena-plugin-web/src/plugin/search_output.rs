use agena_domain::text::truncate_utf8_prefix;
use agena_web::WebSearchResult;
use std::{collections::HashSet, fmt::Write as _};

const SNIPPET_BYTES: usize = 8 * 1024;

pub(super) fn bound_snippets<'a>(results: impl IntoIterator<Item = &'a mut WebSearchResult>) {
    let mut seen = HashSet::new();
    let mut remaining = SNIPPET_BYTES;
    for row in results {
        let prefix = truncate_utf8_prefix(&row.description, 640).text;
        let normalized = prefix
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if normalized.is_empty() || !seen.insert(normalized) {
            row.description.clear();
        } else {
            let bytes = truncate_utf8_prefix(prefix, remaining).text.len();
            row.description.truncate(bytes);
            remaining -= bytes;
        }
    }
}

pub(super) fn ranked_rows<'a>(results: impl IntoIterator<Item = &'a WebSearchResult>) -> String {
    let mut text = String::new();
    for (index, row) in results.into_iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        let _ = write!(text, "{}. {}\n   {}", index + 1, row.title, row.url);
        if !row.description.is_empty() {
            let _ = write!(text, "\n   {}", row.description);
        }
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_snippets_keep_distinct_ranked_urls() {
        let mut rows = (0..50)
            .map(|i| WebSearchResult {
                title: "A result".into(),
                url: format!("https://example.test/{i}"),
                description: if i < 2 {
                    "Same  preview".into()
                } else {
                    format!("{i} {}", "界".repeat(300))
                },
                source: String::new(),
                engine: String::new(),
            })
            .collect::<Vec<_>>();
        bound_snippets(&mut rows);
        assert!(rows[1].description.is_empty());
        assert!(rows.iter().map(|row| row.description.len()).sum::<usize>() <= SNIPPET_BYTES);
        let text = ranked_rows(&rows);
        assert!(text.contains("https://example.test/0\n"));
        assert!(text.contains("https://example.test/1\n"));
        assert_eq!(text.matches("Same  preview").count(), 1);
    }
}
