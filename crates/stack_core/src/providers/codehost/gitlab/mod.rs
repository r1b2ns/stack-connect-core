//! GitLab REST v4, on gitlab.com and on self-managed servers.
//!
//! Reading takes a personal access token with the `read_api` scope, every
//! write the `api` scope and a role in the project (Developer for most).

use std::sync::Arc;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT};
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::Value;

use super::adapter::{
    commit_message, excerpt, is_zero, lossy, next_cursor, page_number, page_url, FULL_PAGE,
    MAX_COMMENT_CHARS,
};
use super::error::Result;
use super::http::{segment, Answer, CodeHostHttp, Refusals};
use super::kind::CodeHostKind;
use super::model::repository::CodeHostRepository;
use crate::error::StackError;
use crate::ports::DebugLogger;

mod contents;
mod deployments;
mod feed;
mod history;
mod inbox;
mod issues;
mod jobs;
mod pipelines;
mod pull_requests;
mod releases;
mod repositories;
mod review_writes;
mod settings;
mod webhooks;

/// The path of the API on every server.
const API_PATH: &str = "/api/v4";

/// The GitLab adapter. Implements every area of [`super::areas`].
pub(crate) struct GitLab {
    http: CodeHostHttp,
    /// Whether the server is one the person typed, not gitlab.com: when it
    /// does not answer, the address may be wrong.
    is_self_managed: bool,
}

impl GitLab {
    /// A client of the server at `instance` (`https://gitlab.com`) authorized
    /// by `token`.
    ///
    /// # Errors
    /// [`StackError::InvalidCredentials`] for a token that cannot be a header
    /// value, [`StackError::Network`] when the HTTP client cannot be built.
    pub(crate) fn new(
        token: &str,
        instance: &Url,
        debug_logger: Option<Arc<dyn DebugLogger>>,
    ) -> std::result::Result<Self, StackError> {
        let mut private_token = HeaderValue::from_str(token).map_err(|_| {
            StackError::invalid_credentials("the token has characters a token cannot have")
        })?;
        private_token.set_sensitive(true);
        let headers = HeaderMap::from_iter([
            (HeaderName::from_static("private-token"), private_token),
            (ACCEPT, HeaderValue::from_static("application/json")),
        ]);
        let mut api = instance.clone();
        api.set_path(&format!(
            "{}{API_PATH}",
            instance.path().trim_end_matches('/')
        ));
        Ok(Self {
            http: CodeHostHttp::new(CodeHostKind::GitLab, api, headers, debug_logger)?,
            is_self_managed: instance.host_str() != Some("gitlab.com"),
        })
    }

    /// `/projects/{id}{path}`.
    fn project_url(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Url> {
        let project = project_reference(repository);
        self.http.url(&format!("/projects/{project}{path}"), query)
    }

    /// A write on a project, a 2xx answer.
    async fn write(
        &self,
        method: Method,
        repository: &CodeHostRepository,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Answer> {
        self.write_with(method, repository, path, body, Refusals::default())
            .await
    }

    /// [`Self::write`] with refusals of its own.
    async fn write_with(
        &self,
        method: Method,
        repository: &CodeHostRepository,
        path: &str,
        body: Option<&Value>,
        refusals: Refusals,
    ) -> Result<Answer> {
        let url = self.project_url(repository, path, &[])?;
        self.http.write(method, url, body, refusals).await
    }
}

/// How the API names the project: its numeric id, else its encoded path
/// (`group%2Fapp`), for a repository the app knows by its path only.
fn project_reference(repository: &CodeHostRepository) -> String {
    let id = &repository.external_id;
    if !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()) {
        id.clone()
    } else {
        segment(repository.full_path.trim_matches('/'))
    }
}

/// A person, as most answers name one.
#[derive(Debug, Clone, Deserialize)]
struct Person {
    username: Option<String>,
    name: Option<String>,
}

fn username(person: Option<Person>) -> Option<String> {
    person?.username.filter(|username| !username.is_empty())
}

#[cfg(test)]
pub(super) mod test_support;

#[cfg(test)]
mod tests;
