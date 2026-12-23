//! Releases.
//!
//! Creating one (or a tag) takes "Contents: Read and write" on a fine-grained
//! token, `repo` (or `public_repo`) on a classic one.

use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{login, next_cursor, page_number, Account, GitHub};
use crate::providers::codehost::areas::releases::ReleasesApi;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{host_message, segment, Answer, CodeHostHttp, Refusals};
use crate::providers::codehost::model::releases::{
    mark_latest, CodeRelease, CodeReleaseAsset, CodeReleaseDraft, CodeReleaseNotesRequest,
    CodeReleasePage,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{non_blank, web_url};

const RELEASES_PER_PAGE: &str = "30";

#[async_trait::async_trait]
impl ReleasesApi for GitHub {
    async fn releases(
        &self,
        repository: &CodeHostRepository,
        cursor: Option<&str>,
    ) -> Result<CodeReleasePage> {
        let page = page_number(cursor);
        let url = self.repository_url(
            repository,
            "/releases",
            &[("per_page", RELEASES_PER_PAGE), ("page", &page.to_string())],
        )?;
        let answer = self.http.get(url).await?;
        let releases: Vec<ReleaseWire> = answer.json()?;
        let mut items: Vec<CodeRelease> = releases.into_iter().map(Into::into).collect();
        if page == 1 {
            mark_latest(&mut items);
        }
        Ok(CodeReleasePage {
            items,
            next_cursor: next_cursor(&answer, page),
        })
    }

    async fn release_by_tag(
        &self,
        repository: &CodeHostRepository,
        tag: &str,
    ) -> Result<Option<CodeRelease>> {
        let path = format!("/releases/tags/{}", segment(tag));
        self.release(self.repository_url(repository, &path, &[])?)
            .await
    }

    async fn release_by_id(
        &self,
        repository: &CodeHostRepository,
        id: &str,
    ) -> Result<Option<CodeRelease>> {
        let path = format!("/releases/{}", segment(id));
        self.release(self.repository_url(repository, &path, &[])?)
            .await
    }

    async fn create_release(
        &self,
        repository: &CodeHostRepository,
        draft: &CodeReleaseDraft,
    ) -> Result<CodeRelease> {
        let is_latest = draft.make_latest && !draft.is_draft && !draft.is_prerelease;
        let mut body = json!({
            "tag_name": draft.tag_name,
            "name": draft.name,
            "body": draft.notes,
            "draft": draft.is_draft,
            "prerelease": draft.is_prerelease,
            // A text, not a boolean.
            "make_latest": is_latest.to_string(),
        });
        if let Some(target) = non_blank(draft.new_tag_target.as_deref()) {
            body["target_commitish"] = target.into();
        }
        let created: ReleaseWire = self
            .post_ref_write(repository, "/releases", &body)
            .await?
            .json()?;
        Ok(CodeRelease {
            is_latest,
            ..created.into()
        })
    }

    async fn release_notes(
        &self,
        repository: &CodeHostRepository,
        request: &CodeReleaseNotesRequest,
    ) -> Result<String> {
        let mut body = json!({ "tag_name": request.tag_name });
        if let Some(target) = non_blank(request.target.as_deref()) {
            body["target_commitish"] = target.into();
        }
        if let Some(previous) = non_blank(request.previous_tag.as_deref()) {
            body["previous_tag_name"] = previous.into();
        }
        let notes: NotesWire = self
            .post_ref_write(repository, "/releases/generate-notes", &body)
            .await?
            .json()?;
        Ok(notes.body)
    }
}

impl GitHub {
    /// `None` when there is none.
    async fn release(&self, url: Url) -> Result<Option<CodeRelease>> {
        match self.http.get_json::<ReleaseWire>(url).await {
            Ok(release) => Ok(Some(release.into())),
            Err(CodeHostError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// A write that creates a tag or a release.
    pub(super) async fn post_ref_write(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        body: &Value,
    ) -> Result<Answer> {
        let url = self.repository_url(repository, path, &[])?;
        let answer = self
            .http
            .send_unchecked(Method::POST, url, Some(body))
            .await?;
        ref_refusal(&self.http, answer)
    }
}

/// `answer` when it is a success, else what GitHub refused. A rule and a taken
/// name come with the status of any other refusal: only the text tells.
fn ref_refusal(http: &CodeHostHttp, answer: Answer) -> Result<Answer> {
    if matches!(answer.status.as_u16(), 403 | 409 | 422) {
        let message = host_message(&answer.body);
        let text = message.as_deref().unwrap_or_default().to_lowercase();
        let says = |phrases: &[&str]| phrases.iter().any(|phrase| text.contains(phrase));
        if says(&["rule violation", "ruleset", "repository rule", "protected"]) {
            return Err(CodeHostError::BlockedByRule {
                host_message: message,
            });
        }
        // `errors[].code` has no message.
        let has_taken_code = answer
            .json::<Value>()
            .ok()
            .and_then(|body| {
                let errors = body.get("errors")?.as_array()?;
                Some(errors.iter().any(|error| {
                    error.get("code").and_then(Value::as_str) == Some("already_exists")
                }))
            })
            .unwrap_or(false);
        if has_taken_code || says(&["already exists", "already_exists"]) {
            return Err(CodeHostError::AlreadyExists);
        }
    }
    http.check_write(answer, Refusals::default())
}

// MARK: - Wire types

#[derive(Deserialize)]
struct NotesWire {
    body: String,
}

#[derive(Deserialize)]
struct ReleaseWire {
    id: i64,
    tag_name: String,
    name: Option<String>,
    body: Option<String>,
    draft: Option<bool>,
    prerelease: Option<bool>,
    created_at: Option<String>,
    published_at: Option<String>,
    author: Option<Account>,
    assets: Option<Vec<AssetWire>>,
    html_url: Option<String>,
    zipball_url: Option<String>,
    tarball_url: Option<String>,
}

#[derive(Deserialize)]
struct AssetWire {
    id: i64,
    name: String,
    size: Option<i64>,
    download_count: Option<i64>,
    browser_download_url: Option<String>,
}

impl From<ReleaseWire> for CodeRelease {
    fn from(wire: ReleaseWire) -> Self {
        let source = |format: &str, url: Option<String>| {
            Some(CodeReleaseAsset {
                id: format!("source.{format}"),
                name: format.to_string(),
                size_bytes: None,
                download_count: None,
                download_url: Some(web_url(url.as_deref())?),
                is_source_archive: true,
            })
        };
        let mut assets: Vec<CodeReleaseAsset> = wire
            .assets
            .unwrap_or_default()
            .into_iter()
            .map(|asset| CodeReleaseAsset {
                id: asset.id.to_string(),
                name: asset.name,
                size_bytes: asset.size,
                download_count: asset.download_count,
                download_url: web_url(asset.browser_download_url.as_deref()),
                is_source_archive: false,
            })
            .collect();
        assets.extend(source("zip", wire.zipball_url));
        assets.extend(source("tar.gz", wire.tarball_url));
        Self {
            id: wire.id.to_string(),
            tag_name: wire.tag_name,
            name: wire.name.filter(|name| !name.is_empty()),
            body: wire.body,
            author: login(wire.author),
            published_at_ms: date::parse_ms(wire.published_at.as_deref())
                .or_else(|| date::parse_ms(wire.created_at.as_deref())),
            is_prerelease: wire.prerelease.unwrap_or(false),
            is_draft: wire.draft.unwrap_or(false),
            is_latest: false,
            commit_sha: None,
            assets,
            web_url: web_url(wire.html_url.as_deref()),
        }
    }
}

#[cfg(test)]
#[path = "releases_tests.rs"]
mod tests;
