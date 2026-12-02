use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Instant,
};

use agena_domain::text::{truncate_scalars_prefix, truncate_utf8_prefix};
use axum::{Json, extract::Query, http::HeaderMap};
use ignore::{WalkBuilder, WalkState};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

mod replacement;
pub use replacement::fs_content_replace;

use super::fs_core::{ProjectDirQuery, resolve_project_directory};
use super::fs_search::{default_respect_gitignore, normalize_relative_search_path};
use super::{
    ApiResult, AppError, DEFAULT_CONTENT_SEARCH_CONTEXT_CHARS,
    DEFAULT_CONTENT_SEARCH_MAX_MATCHES_PER_FILE, DEFAULT_CONTENT_SEARCH_MAX_RESULTS,
    FILE_SEARCH_EXCLUDED_DIRS, MAX_CONTENT_REPLACE_PATHS, MAX_CONTENT_SEARCH_CONTEXT_CHARS,
    MAX_CONTENT_SEARCH_FILE_BYTES, MAX_CONTENT_SEARCH_MATCH_BYTES,
    MAX_CONTENT_SEARCH_MAX_MATCHES_PER_FILE, MAX_CONTENT_SEARCH_MAX_RESULTS,
    MAX_CONTENT_SEARCH_RESPONSE_MATCH_BYTES, ensure_within_base, has_parent_dir_component,
    normalize_directory_path, to_api_path,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentSearchBody {
    pub query: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub include_hidden: bool,
    #[serde(default = "default_respect_gitignore")]
    pub respect_gitignore: bool,
    #[serde(default)]
    pub is_regex: bool,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default)]
    pub whole_word: bool,
    pub max_results: Option<usize>,
    pub max_matches_per_file: Option<usize>,
    pub context_chars: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentSearchMatch {
    /// One-based start line and scalar column.
    pub line: usize,
    pub start_column: usize,
    /// One-based line and scalar column of the exclusive end.
    #[serde(default)]
    pub end_line: usize,
    pub end_column: usize,
    pub start_offset: usize,
    pub end_offset: usize,
    pub before: String,
    pub matched: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub matched_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_digest: Option<String>,
    pub after: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentSearchFileResult {
    pub path: String,
    pub relative_path: String,
    pub revision: String,
    pub match_count: usize,
    pub matches: Vec<ContentSearchMatch>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentSearchResponse {
    pub root: String,
    pub query: String,
    pub file_count: usize,
    pub match_count: usize,
    pub files: Vec<ContentSearchFileResult>,
    pub truncated: bool,
    /// Counts cover the files examined within the discovery and result limits.
    #[serde(default)]
    pub skipped_oversized_files: usize,
    /// Non-text, non-regular, or disappeared files.
    #[serde(default)]
    pub skipped_other_files: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContentReplaceMatchRef {
    pub path: Option<String>,
    pub start_offset: Option<usize>,
    pub end_offset: Option<usize>,
    pub expected: Option<String>,
    pub expected_digest: Option<String>,
    pub expected_revision: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContentReplaceBody {
    pub query: Option<String>,
    pub replace: Option<String>,
    #[serde(default)]
    pub include_hidden: bool,
    #[serde(default = "default_respect_gitignore")]
    pub respect_gitignore: bool,
    #[serde(default)]
    pub is_regex: bool,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default)]
    pub whole_word: bool,
    #[serde(default)]
    pub paths: Vec<String>,
    /// Opt out of a bulk replacement when file discovery could admit only part of the scope.
    #[serde(default)]
    pub allow_truncated: Option<bool>,
    pub expected_revisions: Option<HashMap<String, String>>,
    pub r#match: Option<ContentReplaceMatchRef>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentReplaceFileResult {
    pub path: String,
    pub relative_path: String,
    pub replacements: usize,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentReplaceResponse {
    pub root: String,
    pub file_count: usize,
    pub replacement_count: usize,
    pub skipped: usize,
    pub truncated: bool,
    #[serde(default)]
    pub discovery_truncated: bool,
    pub files: Vec<ContentReplaceFileResult>,
}

fn resolve_path_within_workspace(base: &Path, target: &str) -> ApiResult<PathBuf> {
    let target_trimmed = target.trim();
    if target_trimmed.is_empty() {
        return Err(AppError::bad_request("Path is required"));
    }

    let normalized = normalize_directory_path(target_trimmed);
    let mut candidate = PathBuf::from(normalized);
    if !candidate.is_absolute() {
        candidate = base.join(candidate);
    }

    if has_parent_dir_component(&candidate) {
        return Err(AppError::bad_request(
            "Invalid path: path traversal not allowed",
        ));
    }
    ensure_within_base(base, &candidate)?;
    Ok(candidate)
}

fn build_content_regex(
    query: &str,
    is_regex: bool,
    case_sensitive: bool,
    whole_word: bool,
) -> ApiResult<Regex> {
    let q = query.trim();
    if q.is_empty() {
        return Err(AppError::bad_request("Search query is required"));
    }

    let mut pattern = if is_regex {
        q.to_string()
    } else {
        regex::escape(q)
    };

    if whole_word {
        pattern = format!(r"\b(?:{})\b", pattern);
    }

    let mut builder = RegexBuilder::new(&pattern);
    builder.case_insensitive(!case_sensitive);

    let regex = builder
        .build()
        .map_err(|err| AppError::bad_request(format!("Invalid search pattern: {}", err)))?;

    if regex.is_match("") {
        return Err(AppError::bad_request(
            "Search pattern matches empty string; refine the query",
        ));
    }

    Ok(regex)
}

fn visit_workspace_files(
    root: &Path,
    include_hidden: bool,
    respect_gitignore: bool,
    mut visit_file: impl FnMut(&Path) -> WalkState + Send,
) -> bool {
    let excluded: HashSet<&'static str> = FILE_SEARCH_EXCLUDED_DIRS.iter().copied().collect();
    let root_for_filter = root.to_path_buf();

    let mut builder = WalkBuilder::new(root);
    builder.hidden(!include_hidden);
    if !respect_gitignore {
        builder.git_ignore(false);
        builder.git_global(false);
        builder.git_exclude(false);
        builder.parents(false);
    }
    builder.follow_links(false);

    let mut incomplete = false;

    builder.filter_entry(move |entry| {
        let path = entry.path();
        if path == root_for_filter {
            return true;
        }
        if !agena_application::filesystem_discovery::may_descend(&root_for_filter, path) {
            return false;
        }

        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            return true;
        };

        let lower = name.to_ascii_lowercase();
        if excluded.contains(lower.as_str()) {
            return false;
        }
        if !include_hidden && name.starts_with('.') {
            return false;
        }
        true
    });
    agena_application::filesystem_discovery::visit(&mut builder, |result| {
        let entry = match result {
            Ok(entry) => entry,
            Err(error) => {
                incomplete = true;
                tracing::warn!(
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "filesystem content discovery skipped an unreadable workspace entry",
                        &error,
                    ),
                    "filesystem content discovery result is partial"
                );
                return WalkState::Continue;
            }
        };

        if entry.file_type().is_some_and(|ft| ft.is_file()) {
            visit_file(entry.path())
        } else {
            WalkState::Continue
        }
    });

    incomplete
}

struct ContentCandidates {
    paths: Vec<PathBuf>,
    seen: HashSet<PathBuf>,
    limit: usize,
}

impl ContentCandidates {
    fn add(&mut self, path: PathBuf) -> WalkState {
        if self.seen.insert(path.clone()) {
            self.paths.push(path);
        }
        // One extra distinct file proves that the requested scope was clipped.
        if self.paths.len() > self.limit {
            WalkState::Quit
        } else {
            WalkState::Continue
        }
    }
}

async fn discover_content_paths(
    root: &Path,
    paths: &[String],
    include_hidden: bool,
    respect_gitignore: bool,
    max_files: usize,
) -> ApiResult<(Vec<PathBuf>, bool)> {
    let mut candidates = ContentCandidates {
        paths: Vec::new(),
        seen: HashSet::new(),
        limit: max_files,
    };
    let mut incomplete = paths.len() > max_files;
    if paths.is_empty() {
        incomplete |= visit_workspace_files(root, include_hidden, respect_gitignore, |file| {
            candidates.add(file.to_path_buf())
        });
    } else {
        for raw in paths.iter().take(max_files) {
            let resolved = resolve_path_within_workspace(root, raw)?;
            let meta = match tokio::fs::metadata(&resolved).await {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                    return Err(AppError::forbidden_error(
                        "inspect an explicitly selected content-search path",
                        &err,
                    ));
                }
                Err(err) => return Err(AppError::internal_error(&err)),
            };

            if meta.is_file() {
                candidates.add(resolved);
            } else if meta.is_dir() {
                incomplete |=
                    visit_workspace_files(&resolved, include_hidden, respect_gitignore, |file| {
                        if file.starts_with(root) {
                            candidates.add(file.to_path_buf())
                        } else {
                            WalkState::Continue
                        }
                    });
            }
            if candidates.paths.len() > max_files {
                break;
            }
        }
    }
    let truncated = incomplete || candidates.paths.len() > max_files;
    candidates.paths.truncate(max_files);
    Ok((candidates.paths, truncated))
}

enum SearchFile {
    Text(String),
    Oversized,
    Other,
}

async fn read_searchable_text(path: &Path) -> ApiResult<SearchFile> {
    use super::file_write::FileRead;

    let bytes = match super::file_write::read_file_bounded(
        path.to_path_buf(),
        MAX_CONTENT_SEARCH_FILE_BYTES,
    )
    .await
    {
        Ok(FileRead::Contents(bytes)) => bytes,
        Ok(FileRead::TooLarge) => return Ok(SearchFile::Oversized),
        Ok(FileRead::NotFile) => return Ok(SearchFile::Other),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(SearchFile::Other),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(AppError::forbidden_error(
                "read a file for content search",
                &error,
            ));
        }
        Err(error) => return Err(AppError::internal_error(&error)),
    };
    if bytes.contains(&0) {
        return Ok(SearchFile::Other);
    }

    match String::from_utf8(bytes) {
        Ok(content) => Ok(SearchFile::Text(content)),
        Err(error) => {
            tracing::debug!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "decode a content-search candidate as UTF-8",
                    &error,
                ),
                "content-search candidate is not searchable text"
            );
            Ok(SearchFile::Other)
        }
    }
}

fn line_starts(content: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in content.as_bytes().iter().enumerate() {
        if *b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

fn line_index_for_offset(starts: &[usize], offset: usize) -> usize {
    match starts.binary_search(&offset) {
        Ok(i) => i,
        Err(i) => i.saturating_sub(1),
    }
}

fn line_bounds(content: &str, starts: &[usize], line_index: usize) -> (usize, usize) {
    let start = starts.get(line_index).copied().unwrap_or(0);
    let mut end = starts
        .get(line_index + 1)
        .copied()
        .unwrap_or(content.len())
        .min(content.len());

    if end > start && content.as_bytes().get(end.saturating_sub(1)) == Some(&b'\n') {
        end = end.saturating_sub(1);
    }
    if end > start && content.as_bytes().get(end.saturating_sub(1)) == Some(&b'\r') {
        end = end.saturating_sub(1);
    }

    (start, end)
}

fn take_last_chars(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }

    let total = input.chars().count();
    if total <= max_chars {
        return input.to_string();
    }

    let skip = total.saturating_sub(max_chars);
    input.chars().skip(skip).collect()
}

fn collect_content_matches(
    content: &str,
    regex: &Regex,
    max_matches: usize,
    context_chars: usize,
    remaining_match_bytes: &mut usize,
) -> (Vec<ContentSearchMatch>, bool) {
    if max_matches == 0 {
        return (Vec::new(), regex.is_match(content));
    }
    let mut matches = Vec::new();
    let starts = line_starts(content);
    let mut truncated = false;

    for found in regex.find_iter(content) {
        if matches.len() >= max_matches {
            truncated = true;
            break;
        }

        let start_offset = found.start();
        let end_offset = found.end();
        let start_line = line_index_for_offset(&starts, start_offset);
        let end_line = line_index_for_offset(&starts, end_offset);
        let (start_line_start, start_line_end) = line_bounds(content, &starts, start_line);
        let (end_line_start, end_line_end) = line_bounds(content, &starts, end_line);
        let before = &content[start_line_start..start_offset.min(start_line_end)];
        let end_in_line = end_offset.min(end_line_end);
        let after = &content[end_in_line..end_line_end];

        let before_text = take_last_chars(before, context_chars);
        let after_text = truncate_scalars_prefix(after, context_chars)
            .text
            .to_owned();
        let raw_match = found.as_str();
        let clipped = truncate_utf8_prefix(raw_match, MAX_CONTENT_SEARCH_MATCH_BYTES);
        let matched = clipped.text.to_owned();
        let matched_truncated = clipped.truncated;
        let matched_digest =
            matched_truncated.then(|| replacement::content_revision(raw_match.as_bytes()));
        let entry_bytes = before_text.len() + matched.len() + after_text.len();
        if entry_bytes > *remaining_match_bytes {
            truncated = true;
            break;
        }
        *remaining_match_bytes -= entry_bytes;

        matches.push(ContentSearchMatch {
            line: start_line + 1,
            start_column: before.chars().count() + 1,
            end_line: end_line + 1,
            end_column: content[end_line_start..end_in_line].chars().count() + 1,
            start_offset,
            end_offset,
            before: before_text,
            matched,
            matched_truncated,
            matched_digest,
            after: after_text,
        });
    }

    (matches, truncated)
}

pub async fn fs_content_search(
    headers: HeaderMap,
    Query(q): Query<ProjectDirQuery>,
    Json(body): Json<ContentSearchBody>,
) -> ApiResult<Json<ContentSearchResponse>> {
    let root = resolve_project_directory(&headers, q.directory.as_deref()).await?;

    let query = body
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .ok_or_else(|| AppError::bad_request("Search query is required"))?
        .to_string();

    let max_results = body
        .max_results
        .unwrap_or(DEFAULT_CONTENT_SEARCH_MAX_RESULTS)
        .clamp(1, MAX_CONTENT_SEARCH_MAX_RESULTS);
    let max_matches_per_file = body
        .max_matches_per_file
        .unwrap_or(DEFAULT_CONTENT_SEARCH_MAX_MATCHES_PER_FILE)
        .clamp(1, MAX_CONTENT_SEARCH_MAX_MATCHES_PER_FILE);
    let context_chars = body
        .context_chars
        .unwrap_or(DEFAULT_CONTENT_SEARCH_CONTEXT_CHARS)
        .clamp(0, MAX_CONTENT_SEARCH_CONTEXT_CHARS);

    let regex = build_content_regex(&query, body.is_regex, body.case_sensitive, body.whole_word)?;
    let started = Instant::now();

    let (candidates, mut truncated) = discover_content_paths(
        &root,
        &body.paths,
        body.include_hidden,
        body.respect_gitignore,
        MAX_CONTENT_REPLACE_PATHS,
    )
    .await?;

    let mut files = Vec::new();
    let mut total_matches = 0usize;
    let mut remaining_match_bytes = MAX_CONTENT_SEARCH_RESPONSE_MATCH_BYTES;
    let mut response_bytes_exhausted = false;
    let mut skipped_oversized_files = 0;
    let mut skipped_other_files = 0;

    for path in candidates {
        if truncated && (total_matches >= max_results || response_bytes_exhausted) {
            break;
        }
        let content = match read_searchable_text(&path).await? {
            SearchFile::Text(content) => content,
            SearchFile::Oversized => {
                skipped_oversized_files += 1;
                truncated = true;
                continue;
            }
            SearchFile::Other => {
                skipped_other_files += 1;
                continue;
            }
        };

        let remaining = max_results - total_matches;
        let max_for_file = max_matches_per_file.min(remaining);
        let bytes_before = remaining_match_bytes;
        let (matches, file_truncated) = collect_content_matches(
            &content,
            &regex,
            max_for_file,
            context_chars,
            &mut remaining_match_bytes,
        );
        if file_truncated && matches.len() < max_for_file && remaining_match_bytes <= bytes_before {
            response_bytes_exhausted = true;
        }
        truncated |= file_truncated;
        if !matches.is_empty() {
            total_matches += matches.len();
            let relative_path = normalize_relative_search_path(&root, &path);
            files.push(ContentSearchFileResult {
                path: to_api_path(&path),
                relative_path,
                revision: replacement::content_revision(content.as_bytes()),
                match_count: matches.len(),
                matches,
            });
        }

        if truncated && (total_matches >= max_results || response_bytes_exhausted) {
            break;
        }
    }

    files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));

    tracing::debug!(
        "fs_content_search root={} q='{}' files={} matches={} truncated={} elapsed_ms={}",
        root.to_string_lossy(),
        query,
        files.len(),
        total_matches,
        truncated,
        started.elapsed().as_millis()
    );

    Ok(Json(ContentSearchResponse {
        root: to_api_path(&root),
        query,
        file_count: files.len(),
        match_count: total_matches,
        files,
        truncated,
        skipped_oversized_files,
        skipped_other_files,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_match_preserves_the_bytes_required_for_replacement() {
        let content = "前界\r\n🙂end\r\n";
        let regex = Regex::new(r"界\r\n🙂").unwrap();
        let mut budget = MAX_CONTENT_SEARCH_RESPONSE_MATCH_BYTES;
        let (matches, truncated) = collect_content_matches(content, &regex, 1, 2, &mut budget);
        assert!(!truncated);
        let [found] = matches.as_slice() else {
            panic!("expected one multiline match");
        };
        assert_eq!((found.line, found.start_column), (1, 2));
        assert_eq!((found.end_line, found.end_column), (2, 2));
        assert_eq!((found.start_offset, found.end_offset), (3, 12));
        assert_eq!(found.matched, "界\r\n🙂");
        assert!(!found.matched_truncated);
        assert!(found.matched_digest.is_none());
        assert_eq!(
            &content[found.start_offset..found.end_offset],
            found.matched
        );
        assert_eq!(found.before, "前");
        assert_eq!(found.after, "en");
    }

    #[test]
    fn oversized_multiline_matches_are_bounded_with_exact_digest_and_response_budget() {
        let huge = format!("{}🙂tail", "界".repeat(2000));
        let regex = Regex::new(r"(?s).+").unwrap();
        let mut budget = MAX_CONTENT_SEARCH_RESPONSE_MATCH_BYTES;
        let (matches, truncated) = collect_content_matches(&huge, &regex, 10, 0, &mut budget);
        assert!(!truncated);
        let [found] = matches.as_slice() else {
            panic!("expected one huge match");
        };
        assert!(found.matched.len() <= MAX_CONTENT_SEARCH_MATCH_BYTES);
        assert!(found.matched_truncated);
        assert_eq!(
            found.matched_digest.as_deref(),
            Some(replacement::content_revision(huge.as_bytes()).as_str())
        );
        assert_eq!((found.start_offset, found.end_offset), (0, huge.len()));

        let repeated = "needle\nneedle\nneedle\n";
        let needle = Regex::new("needle").unwrap();
        let mut tiny_budget = 12;
        let (matches, truncated) =
            collect_content_matches(repeated, &needle, 10, 0, &mut tiny_budget);
        assert_eq!(matches.len(), 2);
        assert!(truncated);
    }

    #[test]
    fn match_truncation_requires_an_additional_match() {
        let regex = Regex::new("needle").unwrap();
        let mut budget = MAX_CONTENT_SEARCH_RESPONSE_MATCH_BYTES;
        let (matches, truncated) =
            collect_content_matches("needle\nneedle", &regex, 1, 0, &mut budget);
        assert_eq!(matches.len(), 1);
        assert!(truncated);

        for (content, has_match) in [("haystack", false), ("haystack needle", true)] {
            let mut budget = MAX_CONTENT_SEARCH_RESPONSE_MATCH_BYTES;
            let (matches, truncated) = collect_content_matches(content, &regex, 0, 0, &mut budget);
            assert!(matches.is_empty());
            assert_eq!(truncated, has_match);
        }
    }

    #[tokio::test]
    async fn discovery_at_the_limit_requires_an_additional_distinct_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        for name in ["one.txt", "two.txt"] {
            std::fs::write(root.join("docs").join(name), b"needle").unwrap();
        }
        let selected = ["docs/one.txt".to_owned(), "docs".to_owned()];
        for paths in [&[][..], selected.as_slice()] {
            let (files, truncated) = discover_content_paths(root, paths, false, false, 2)
                .await
                .unwrap();
            assert_eq!(
                files.into_iter().collect::<HashSet<_>>(),
                HashSet::from([root.join("docs/one.txt"), root.join("docs/two.txt")])
            );
            assert!(!truncated);
        }

        std::fs::write(root.join("docs/three.txt"), b"needle").unwrap();
        for paths in [&[][..], selected.as_slice()] {
            let (files, truncated) = discover_content_paths(root, paths, false, false, 2)
                .await
                .unwrap();
            assert_eq!(files.len(), 2);
            assert!(truncated);
        }
    }

    #[tokio::test]
    async fn bounded_search_reads_distinguish_oversized_files_from_non_text() {
        let temp = tempfile::tempdir().unwrap();
        let large = temp.path().join("large.txt");
        let binary = temp.path().join("binary");
        std::fs::File::create(&large)
            .unwrap()
            .set_len(MAX_CONTENT_SEARCH_FILE_BYTES + 1)
            .unwrap();
        std::fs::write(&binary, b"invalid\0text").unwrap();

        assert!(matches!(
            read_searchable_text(&large).await.unwrap(),
            SearchFile::Oversized
        ));
        assert!(matches!(
            read_searchable_text(&binary).await.unwrap(),
            SearchFile::Other
        ));
    }
}
