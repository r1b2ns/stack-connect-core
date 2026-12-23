//! What the adapters share besides HTTP: cursors that are page numbers, pages
//! of the host, lists read item by item and how comments are cut.

use serde::de::DeserializeOwned;
use serde_json::Value;

use super::http::{segments, Answer};
use super::model;

/// The largest page GitHub and GitLab give.
pub(crate) const FULL_PAGE: &str = "100";
/// A comment in a list is cut to this many characters.
pub(crate) const MAX_COMMENT_CHARS: usize = 1_000;

/// The page number a cursor stands for: 1 without one.
pub(crate) fn page_number(cursor: Option<&str>) -> u32 {
    cursor
        .and_then(|cursor| cursor.parse().ok())
        .unwrap_or(1)
        .max(1)
}

/// The cursor of the page after `page`, when `answer` links to one.
pub(crate) fn next_cursor(answer: &Answer, page: u32) -> Option<String> {
    answer
        .has_next_page()
        .then(|| page.saturating_add(1).to_string())
}

/// `web_url` + `path`, when the repository has a web page. `path` holds names
/// (a branch, a tag): its segments are encoded.
pub(crate) fn page_url(web_url: Option<&str>, path: &str) -> Option<String> {
    model::web_url(web_url).map(|base| format!("{}/{}", base.trim_end_matches('/'), segments(path)))
}

/// The items of `values` that read as `T`: one with a missing field does not
/// cost the others.
pub(crate) fn lossy<T: DeserializeOwned>(values: Vec<Value>) -> Vec<T> {
    values
        .into_iter()
        .filter_map(|value| serde_json::from_value(value).ok())
        .collect()
}

/// The start of a comment, trimmed: at most `max` characters, then "…".
pub(crate) fn excerpt(body: Option<&str>, max: usize) -> String {
    let body = body.unwrap_or_default().trim();
    match body.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", body[..end].trim_end()),
        None => body.to_string(),
    }
}

/// No commit: what a push says came before a new branch.
pub(crate) fn is_zero(sha: &str) -> bool {
    sha.bytes().all(|byte| byte == b'0')
}
