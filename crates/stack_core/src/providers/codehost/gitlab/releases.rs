//! Releases. GitLab has no draft, prerelease or "latest" mark: the newest
//! `released_at` is the latest, a future one is upcoming.

use serde::Deserialize;
use serde_json::json;

use super::{next_cursor, page_number, username, GitLab, Person, FULL_PAGE};
use crate::providers::codehost::areas::history::HistoryApi;
use crate::providers::codehost::areas::releases::ReleasesApi;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::segment;
use crate::providers::codehost::logic::versions::code_release_notes;
use crate::providers::codehost::model::releases::{
    mark_latest, CodeRelease, CodeReleaseAsset, CodeReleaseDraft, CodeReleaseLinkKind,
    CodeReleaseNotesRequest, CodeReleasePage,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{non_blank, web_url};

const RELEASES_PER_PAGE: &str = "30";

#[async_trait::async_trait]
impl ReleasesApi for GitLab {
    async fn releases(
        &self,
        repository: &CodeHostRepository,
        cursor: Option<&str>,
    ) -> Result<CodeReleasePage> {
        let page = page_number(cursor);
        let url = self.project_url(
            repository,
            "/releases",
            &[
                ("order_by", "released_at"),
                ("sort", "desc"),
                ("per_page", RELEASES_PER_PAGE),
                ("page", &page.to_string()),
            ],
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
        let path = format!("/releases/{}", segment(tag));
        let url = self.project_url(repository, &path, &[])?;
        match self.http.get_json::<ReleaseWire>(url).await {
            Ok(release) => Ok(Some(release.into())),
            Err(CodeHostError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn create_release(
        &self,
        repository: &CodeHostRepository,
        draft: &CodeReleaseDraft,
    ) -> Result<CodeRelease> {
        let mut body = json!({
            "tag_name": draft.tag_name,
            "name": draft.name,
            "description": draft.notes,
        });
        if let Some(target) = non_blank(draft.new_tag_target.as_deref()) {
            body["ref"] = target.into();
            // Of the tag that is created with it only.
            if let Some(message) = non_blank(draft.tag_message.as_deref()) {
                body["tag_message"] = message.into();
            }
        }
        if !draft.milestones.is_empty() {
            body["milestones"] = json!(draft.milestones);
        }
        if let Some(released_at) = draft.released_at_ms {
            body["released_at"] = date::to_iso8601(released_at).into();
        }
        if !draft.links.is_empty() {
            let links: Vec<_> = draft
                .links
                .iter()
                .map(|link| {
                    json!({
                        "name": link.name,
                        "url": link.url,
                        "link_type": link_type(link.kind),
                    })
                })
                .collect();
            body["assets"] = json!({ "links": links });
        }
        let created: ReleaseWire = self
            .post_ref_write(repository, "/releases", &body)
            .await?
            .json()?;
        Ok(CodeRelease {
            // Released now, nothing is newer.
            is_latest: draft.released_at_ms.is_none(),
            ..created.into()
        })
    }

    /// GitLab writes none: the commits since the previous tag.
    async fn release_notes(
        &self,
        repository: &CodeHostRepository,
        request: &CodeReleaseNotesRequest,
    ) -> Result<String> {
        let previous = non_blank(request.previous_tag.as_deref());
        let head = non_blank(request.target.as_deref()).unwrap_or(request.tag_name.clone());
        let commits = self
            .commits_between(repository, previous.as_deref(), Some(&head))
            .await?;
        Ok(code_release_notes(commits, previous))
    }

    /// The titles of the active ones, the first 100.
    async fn release_milestones(&self, repository: &CodeHostRepository) -> Result<Vec<String>> {
        let query = [("state", "active"), ("per_page", FULL_PAGE)];
        let url = self.project_url(repository, "/milestones", &query)?;
        let milestones: Vec<MilestoneWire> = self.http.get_json(url).await?;
        Ok(milestones
            .into_iter()
            .map(|milestone| milestone.title)
            .collect())
    }
}

fn link_type(kind: CodeReleaseLinkKind) -> &'static str {
    match kind {
        CodeReleaseLinkKind::Other => "other",
        CodeReleaseLinkKind::Package => "package",
        CodeReleaseLinkKind::Image => "image",
        CodeReleaseLinkKind::Runbook => "runbook",
    }
}

// MARK: - Wire types

#[derive(Deserialize)]
struct MilestoneWire {
    title: String,
}

#[derive(Deserialize)]
struct ReleaseWire {
    tag_name: String,
    name: Option<String>,
    description: Option<String>,
    created_at: Option<String>,
    released_at: Option<String>,
    upcoming_release: Option<bool>,
    author: Option<Person>,
    commit: Option<ReleasedCommitWire>,
    assets: Option<AssetsWire>,
    #[serde(rename = "_links")]
    links: Option<ReleaseLinksWire>,
}

#[derive(Deserialize)]
struct ReleasedCommitWire {
    id: Option<String>,
}

#[derive(Deserialize)]
struct ReleaseLinksWire {
    #[serde(rename = "self")]
    page: Option<String>,
}

#[derive(Deserialize)]
struct AssetsWire {
    links: Option<Vec<LinkWire>>,
    sources: Option<Vec<SourceWire>>,
}

#[derive(Deserialize)]
struct LinkWire {
    id: Option<i64>,
    name: String,
    url: Option<String>,
    direct_asset_url: Option<String>,
}

#[derive(Deserialize)]
struct SourceWire {
    format: Option<String>,
    url: Option<String>,
}

impl From<LinkWire> for CodeReleaseAsset {
    fn from(wire: LinkWire) -> Self {
        Self {
            id: wire
                .id
                .map_or_else(|| wire.name.clone(), |id| id.to_string()),
            name: wire.name,
            size_bytes: None,
            download_count: None,
            download_url: web_url(wire.direct_asset_url.as_deref().or(wire.url.as_deref())),
            is_source_archive: false,
        }
    }
}

impl SourceWire {
    fn into_asset(self) -> Option<CodeReleaseAsset> {
        let format = self.format?;
        Some(CodeReleaseAsset {
            id: format!("source.{format}"),
            name: format,
            size_bytes: None,
            download_count: None,
            download_url: web_url(self.url.as_deref()),
            is_source_archive: true,
        })
    }
}

impl From<ReleaseWire> for CodeRelease {
    fn from(wire: ReleaseWire) -> Self {
        let (links, sources) = wire
            .assets
            .map_or((None, None), |assets| (assets.links, assets.sources));
        let assets = links
            .unwrap_or_default()
            .into_iter()
            .map(CodeReleaseAsset::from)
            .chain(
                sources
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(SourceWire::into_asset),
            )
            .collect();
        Self {
            // GitLab gives a release no id: the tag stands for it.
            id: wire.tag_name.clone(),
            name: wire
                .name
                .filter(|name| !name.is_empty() && *name != wire.tag_name),
            tag_name: wire.tag_name,
            body: wire.description,
            author: username(wire.author),
            published_at_ms: date::parse_ms(wire.released_at.as_deref())
                .or_else(|| date::parse_ms(wire.created_at.as_deref())),
            is_prerelease: wire.upcoming_release.unwrap_or(false),
            is_draft: false,
            is_latest: false,
            commit_sha: wire.commit.and_then(|commit| commit.id),
            assets,
            web_url: web_url(wire.links.and_then(|links| links.page).as_deref()),
        }
    }
}

#[cfg(test)]
#[path = "releases_tests.rs"]
mod tests;
