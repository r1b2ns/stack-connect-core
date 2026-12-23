//! GitHub: REST v3, and GraphQL for the one thing REST does not say. Works on
//! github.com and on GitHub Enterprise Server.

use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION};
use reqwest::Url;
use serde::Deserialize;

use super::adapter::{
    excerpt, is_zero, lossy, next_cursor, page_number, page_url, FULL_PAGE, MAX_COMMENT_CHARS,
};
use super::error::Result;
use super::http::{segments, Answer, CodeHostHttp};
use super::kind::CodeHostKind;
use super::model::repository::CodeHostRepository;
use crate::error::StackError;
use crate::ports::DebugLogger;
use workflow_jobs::WorkflowJobsCache;

mod contents;
mod deployments;
mod feed;
mod history;
mod inbox;
mod issues;
mod merge;
mod pipelines;
mod pull_requests;
mod releases;
mod repositories;
mod settings;
mod webhooks;
mod workflow_jobs;

/// The REST API of github.com.
pub(crate) const DEFAULT_BASE_URL: &str = "https://api.github.com";
const DEFAULT_WEB_URL: &str = "https://github.com";
const ACCEPT_JSON: &str = "application/vnd.github+json";
const API_VERSION: &str = "2022-11-28";
/// The path of the REST API on a GitHub Enterprise Server.
const ENTERPRISE_API_PATH: &str = "/api/v3";

/// The waits between the looks at something GitHub does on its own time.
/// Tests shorten them.
#[derive(Debug, Clone)]
struct Delays {
    /// Before each look for a dispatched run whose id GitHub did not return.
    dispatch: Vec<Duration>,
    /// Before each read of an asynchronous merge: 30 seconds in all.
    merge: Vec<Duration>,
}

impl Default for Delays {
    fn default() -> Self {
        let seconds = |values: &[u64]| values.iter().copied().map(Duration::from_secs).collect();
        Self {
            dispatch: seconds(&[1, 2, 3]),
            merge: seconds(&[1, 1, 2, 2, 3, 3, 3, 4, 4, 4, 4]),
        }
    }
}

/// The GitHub adapter. Implements every area of [`super::areas`].
pub(crate) struct GitHub {
    http: CodeHostHttp,
    /// The workflow files already read, for the jobs a live run has not
    /// created yet.
    workflow_jobs: WorkflowJobsCache,
    delays: Delays,
}

impl GitHub {
    /// A client of the REST API at `base` authorized by `token`.
    ///
    /// # Errors
    /// [`StackError::InvalidCredentials`] for a token that cannot be a header
    /// value, [`StackError::Network`] when the HTTP client cannot be built.
    pub(crate) fn new(
        token: &str,
        base: Url,
        debug_logger: Option<Arc<dyn DebugLogger>>,
    ) -> std::result::Result<Self, StackError> {
        let mut authorization =
            HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
                StackError::invalid_credentials("the token has characters a token cannot have")
            })?;
        authorization.set_sensitive(true);
        let headers = HeaderMap::from_iter([
            (AUTHORIZATION, authorization),
            (ACCEPT, HeaderValue::from_static(ACCEPT_JSON)),
            (
                HeaderName::from_static("x-github-api-version"),
                HeaderValue::from_static(API_VERSION),
            ),
        ]);
        Ok(Self {
            http: CodeHostHttp::new(CodeHostKind::GitHub, base, headers, debug_logger)?,
            workflow_jobs: WorkflowJobsCache::default(),
            delays: Delays::default(),
        })
    }

    /// `/repos/{owner}/{name}{path}`.
    fn repository_url(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Url> {
        let full_path = segments(&repository.full_path);
        self.http.url(&format!("/repos/{full_path}{path}"), query)
    }

    /// Where the pages of this server are: `https://github.com`, or the
    /// Enterprise Server itself (`https://host/api/v3` is at `https://host`).
    fn web_base(&self) -> String {
        let base = self.http.base();
        if base.host_str() == Some("api.github.com") {
            return DEFAULT_WEB_URL.to_string();
        }
        let text = base.as_str();
        text.find(ENTERPRISE_API_PATH)
            .map_or(text, |end| &text[..end])
            .trim_end_matches('/')
            .to_string()
    }
}

/// A person, a team or an app, by login.
#[derive(Debug, Clone, Deserialize)]
struct Account {
    login: Option<String>,
}

fn login(account: Option<Account>) -> Option<String> {
    account?.login
}

#[cfg(test)]
pub(super) mod test_support;

#[cfg(test)]
mod tests;
