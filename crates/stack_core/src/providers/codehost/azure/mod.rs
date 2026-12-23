//! Azure DevOps Services: REST 7.1 in one organization.
//!
//! The token goes as the password of `Authorization: Basic`. Reading takes the
//! Read scopes of Code, Build, Work Items and Project and Team; what each
//! write takes is on its file. Azure DevOps tells no scope up front: a token
//! without one gets the answer of a bad token, so on a write that answer is
//! [`CodeHostError::MissingScope`].

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Method, Url};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;

use super::adapter::{commit_message, excerpt, is_zero, lossy, page_url, MAX_COMMENT_CHARS};
use super::error::{CodeHostError, Result};
use super::http::{segment, Answer, CodeHostHttp, Refusals};
use super::kind::CodeHostKind;
use super::model::history::{CodeRef, CodeRefKind};
use super::model::repository::CodeHostRepository;
use super::model::{non_blank, web_url};
use crate::error::StackError;
use crate::ports::DebugLogger;

mod builds;
mod contents;
mod deployments;
mod feed;
mod history;
mod hooks;
mod inbox;
mod pipelines;
mod policies;
mod project_hooks;
mod pull_requests;
mod releases;
mod repositories;
mod review_writes;
mod settings;
mod threads;
mod timeline;
mod webhooks;
mod work_items;

/// Every organization is under it.
pub(crate) const SITE: &str = "https://dev.azure.com";
const API_VERSION: &str = "7.1";
const API_VERSION_KEY: &str = "api-version";
const CONTINUATION_HEADER: &str = "x-ms-continuationtoken";
/// Of a branch and of a tag, in the API and in a page's address.
const BRANCH_REF: &str = "refs/heads/";
const TAG_REF: &str = "refs/tags/";

/// What stays as is in a value of a page's query.
const QUERY_VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'/');

/// The Azure DevOps adapter. Implements every area of [`super::areas`].
pub(crate) struct AzureDevOps {
    http: CodeHostHttp,
    /// Every repository's path starts with it.
    organization: String,
    /// The waits before each look at a merge the host took and has not
    /// finished. Tests shorten them.
    merge_delays: Vec<Duration>,
}

impl AzureDevOps {
    /// A client of `organization` at `site` ([`SITE`]) authorized by `token`.
    ///
    /// # Errors
    /// [`StackError::InvalidCredentials`] when the organization cannot be in
    /// an address, [`StackError::Network`] when the HTTP client cannot be
    /// built.
    pub(crate) fn new(
        token: &str,
        organization: String,
        site: &Url,
        debug_logger: Option<Arc<dyn DebugLogger>>,
    ) -> std::result::Result<Self, StackError> {
        let mut base = site.clone();
        base.path_segments_mut()
            .map_err(|()| StackError::invalid_credentials("the organization is not valid"))?
            .pop_if_empty()
            .push(&organization);
        let mut authorization =
            HeaderValue::from_str(&format!("Basic {}", STANDARD.encode(format!(":{token}"))))
                .map_err(|_| StackError::invalid_credentials("the token is not valid"))?;
        authorization.set_sensitive(true);
        let headers = HeaderMap::from_iter([
            (AUTHORIZATION, authorization),
            (ACCEPT, HeaderValue::from_static("application/json")),
            // Without it a refused token gets the sign-in page, not a 401.
            (
                HeaderName::from_static("x-tfs-fedauthredirect"),
                HeaderValue::from_static("Suppress"),
            ),
        ]);
        Ok(Self {
            http: CodeHostHttp::new(CodeHostKind::AzureDevOps, base, headers, debug_logger)?,
            organization,
            merge_delays: [1, 1, 2, 2, 3].map(Duration::from_secs).to_vec(),
        })
    }

    // MARK: - Addresses

    /// `{organization}{path}`, version 7.1 unless `query` names another.
    fn url(&self, path: &str, query: &[(&str, &str)]) -> Result<Url> {
        let mut query = query.to_vec();
        if !query.iter().any(|(name, _)| *name == API_VERSION_KEY) {
            query.push((API_VERSION_KEY, API_VERSION));
        }
        self.http.url(path, &query)
    }

    /// `{organization}/{project}/_apis{path}`, in the project of `repository`.
    fn project_url(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Url> {
        let project = segment(project_name(repository)?);
        self.url(&format!("/{project}/_apis{path}"), query)
    }

    /// `path` under the repository's own address, by its id or, for one the
    /// app knows by its path only, its name.
    fn repository_url(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Url> {
        let id = if repository.external_id.is_empty() {
            &repository.name
        } else {
            &repository.external_id
        };
        let path = format!("/git/repositories/{}{path}", segment(id));
        self.project_url(repository, &path, query)
    }

    // MARK: - Reads

    async fn get(&self, url: Url) -> Result<Answer> {
        let answer = self.http.send_unchecked(Method::GET, url, None).await?;
        if is_sign_in_page(&answer) {
            return Err(CodeHostError::InvalidToken);
        }
        self.http.check(answer)
    }

    /// The bytes of a file: one of the repository may well be a web page.
    async fn get_bytes(&self, url: Url) -> Result<Vec<u8>> {
        let answer = self.http.send_unchecked(Method::GET, url, None).await?;
        if is_sign_in_status(&answer) {
            return Err(CodeHostError::InvalidToken);
        }
        Ok(self.http.check(answer)?.body)
    }

    async fn get_json<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        self.get(url).await?.json()
    }

    /// The items of a listing's page, and the token of the next one.
    async fn get_page<T: DeserializeOwned>(&self, url: Url) -> Result<(Vec<T>, Option<String>)> {
        let answer = self.get(url).await?;
        let next = non_blank(answer.header(CONTINUATION_HEADER));
        Ok((answer.json::<ListWire>()?.items(), next))
    }

    /// The items of a listing's first page.
    async fn get_list<T: DeserializeOwned>(&self, url: Url) -> Result<Vec<T>> {
        Ok(self.get_page(url).await?.0)
    }

    /// The items of up to `max_pages` pages of a listing.
    async fn get_pages<T: DeserializeOwned>(&self, url: Url, max_pages: usize) -> Result<Vec<T>> {
        let mut items = Vec::new();
        let mut page_url = url.clone();
        for _ in 0..max_pages {
            let (page, next) = self.get_page(page_url).await?;
            items.extend(page);
            let Some(token) = next else { break };
            page_url = url.clone();
            page_url
                .query_pairs_mut()
                .append_pair("continuationToken", &token);
        }
        Ok(items)
    }

    /// `read`, telling a token without the scope it takes from a bad one: both
    /// get the same answer, but only the first still reads the projects.
    async fn read_scoped<T>(&self, read: impl Future<Output = Result<T>>) -> Result<T> {
        let result = read.await;
        if !matches!(result, Err(CodeHostError::InvalidToken)) {
            return result;
        }
        match self.get(self.first_project_url()?).await {
            Ok(_) => Err(CodeHostError::MissingScope),
            Err(_) => result,
        }
    }

    // MARK: - Writes

    async fn write(&self, method: Method, url: Url, body: Option<&Value>) -> Result<Answer> {
        self.write_with(method, url, body, Refusals::default())
            .await
    }

    /// [`Self::write`] with refusals of its own.
    async fn write_with(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        refusals: Refusals,
    ) -> Result<Answer> {
        let answer = self.http.send_unchecked(method, url, body).await?;
        self.check_write(answer, refusals)
    }

    /// `answer` when it is a 2xx, else what a write's refusal means. The token
    /// already read this organization: "not authorized" is a missing scope.
    fn check_write(&self, answer: Answer, refusals: Refusals) -> Result<Answer> {
        if answer.status.as_u16() == 401 || is_sign_in_page(&answer) {
            return Err(CodeHostError::MissingScope);
        }
        self.http.check_write(answer, refusals)
    }
}

/// A status only the sign-in page comes with: 203, or a redirect to it.
fn is_sign_in_status(answer: &Answer) -> bool {
    answer.status.as_u16() == 203 || answer.status.is_redirection()
}

/// Whether the host asks a person to sign in instead of answering: some
/// proxies do so whatever the request says.
fn is_sign_in_page(answer: &Answer) -> bool {
    let is_html = || {
        !answer.body.is_empty()
            && answer
                .header(CONTENT_TYPE.as_str())
                .is_some_and(|kind| kind.to_ascii_lowercase().contains("text/html"))
    };
    is_sign_in_status(answer) || (answer.status.is_success() && is_html())
}

/// `Mobile` of `northwind/Mobile/app`.
fn project_name(repository: &CodeHostRepository) -> Result<&str> {
    let parts: Vec<&str> = repository.full_path.split('/').collect();
    match parts[..] {
        [_, project, _] if !project.is_empty() => Ok(project),
        _ => Err(CodeHostError::invalid_argument(
            "the path of the repository is not organization/project/repository",
        )),
    }
}

/// `northwind/Mobile` of `northwind/Mobile/app`: where what belongs to the
/// whole project is.
fn project_path(repository: &CodeHostRepository) -> String {
    let mut parts = repository.full_path.split('/');
    [parts.next(), parts.next()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("/")
}

/// The page of the project, from the repository's
/// (`…/Mobile/_git/app`).
fn project_page(repository: &CodeHostRepository) -> Option<String> {
    let page = web_url(repository.web_url.as_deref())?;
    page.split_once("/_git/")
        .map(|(project, _)| project.to_string())
}

/// `refs/heads/main`, `refs/tags/v1.0`.
fn full_ref(reference: &CodeRef) -> String {
    let prefix = match reference.kind {
        CodeRefKind::Branch => BRANCH_REF,
        CodeRefKind::Tag => TAG_REF,
    };
    format!("{prefix}{}", reference.name)
}

fn branch_ref(branch: &str) -> String {
    format!("{BRANCH_REF}{branch}")
}

/// `name` without `refs/heads/`.
fn short_branch(name: &str) -> &str {
    name.strip_prefix(BRANCH_REF).unwrap_or(name)
}

/// The `versionType` of `reference`.
fn version_type(reference: &CodeRef) -> &'static str {
    match reference.kind {
        CodeRefKind::Branch => "branch",
        CodeRefKind::Tag => "tag",
    }
}

/// The page of the repository at `reference`: `…?version=GBmain`.
fn version_page(repository: &CodeHostRepository, reference: &CodeRef) -> Option<String> {
    let page = web_url(repository.web_url.as_deref())?;
    Some(format!("{page}?version={}", web_version(reference)))
}

/// `GBmain` for a branch, `GTv1.0` for a tag.
fn web_version(reference: &CodeRef) -> String {
    let prefix = match reference.kind {
        CodeRefKind::Branch => "GB",
        CodeRefKind::Tag => "GT",
    };
    format!("{prefix}{}", query_value(&reference.name))
}

fn query_value(value: &str) -> String {
    utf8_percent_encode(value, QUERY_VALUE).to_string()
}

/// Identity ids are GUIDs, written in either case.
fn is_same_id(first: Option<&str>, second: Option<&str>) -> bool {
    matches!((first, second), (Some(a), Some(b)) if !a.is_empty() && a.eq_ignore_ascii_case(b))
}

// MARK: - Wire types

/// What every listing is. An item that cannot be read does not cost the
/// others.
#[derive(Deserialize)]
struct ListWire {
    value: Vec<Value>,
}

impl ListWire {
    fn items<T: DeserializeOwned>(self) -> Vec<T> {
        lossy(self.value)
    }
}

/// A person, a team or a service.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    id: Option<String>,
    display_name: Option<String>,
    /// An e-mail, mostly.
    unique_name: Option<String>,
}

impl Identity {
    fn name(self) -> Option<String> {
        non_blank(self.display_name.as_deref()).or(self.unique_name)
    }
}

fn name_of(identity: Option<Identity>) -> Option<String> {
    identity.and_then(Identity::name)
}

/// `_links` of a build or a definition.
#[derive(Deserialize)]
struct LinksWire {
    web: Option<LinkWire>,
}

#[derive(Deserialize)]
struct LinkWire {
    href: Option<String>,
}

fn web_link(links: Option<LinksWire>) -> Option<String> {
    web_url(links?.web?.href.as_deref())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitRefWire {
    commit_id: Option<String>,
}

fn commit_id(commit: Option<&CommitRefWire>) -> Option<String> {
    commit?.commit_id.clone()
}

#[cfg(test)]
pub(super) mod test_support;

#[cfg(test)]
mod tests;
