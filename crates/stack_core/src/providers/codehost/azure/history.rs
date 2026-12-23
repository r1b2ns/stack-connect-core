//! Branches, tags, commits, their diffs, pushes and tag creation.
//!
//! Azure DevOps sends no diff: a file's is worked out from its contents
//! before and after. A tag takes Code with Read & write.

use std::collections::HashMap;

use reqwest::Method;
use serde::Deserialize;
use serde_json::json;

use super::{
    full_ref, page_url, short_branch, version_page, version_type, AzureDevOps, API_VERSION_KEY,
    TAG_REF,
};
use crate::logging::{self, target};
use crate::providers::codehost::areas::history::HistoryApi;
use crate::providers::codehost::concurrency::join_all;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{host_message, segment, Refusals};
use crate::providers::codehost::logic::diffs::{code_contents_diff, MAX_BYTES as MAX_DIFF_BYTES};
use crate::providers::codehost::model::history::{
    sort_branches, sort_tags, CodeBranch, CodeCommit, CodeCommitDetail, CodeCommitPage, CodeDiff,
    CodeFileChange, CodeFileChangeKind, CodePushDetail, CodePushReference, CodeRef, CodeRefKind,
    CodeTag, CodeTagDraft,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{count, first_line, non_blank, web_url};

const REFS_PER_PAGE: &str = "100";
const BRANCH_PAGES: usize = 5;
const TAG_PAGES: usize = 3;
/// The tags whose commit is read: the listing says nothing of it.
const TAG_DETAILS: usize = 20;
const COMMITS_PER_PAGE: usize = 30;
/// The commits between two tags.
const COMMITS_BETWEEN: &str = "100";
const MAX_CHANGED_FILES: usize = 1_000;
const MAX_PUSH_COMMITS: &str = "100";
/// What a new ref points to before it exists.
const NO_OBJECT: &str = "0000000000000000000000000000000000000000";
const ANNOTATED_TAG_VERSION: &str = "7.1-preview.1";

#[async_trait::async_trait]
impl HistoryApi for AzureDevOps {
    /// The refs, then the last commit of each and how far it is from the
    /// default branch, best effort.
    async fn branches(&self, repository: &CodeHostRepository) -> Result<Vec<CodeBranch>> {
        let refs = self
            .refs(repository, &[("filter", "heads/")], BRANCH_PAGES)
            .await?;
        let url = self.repository_url(repository, "/stats/branches", &[])?;
        let stats: Vec<BranchStatsWire> = self.get_list(url).await.unwrap_or_else(|error| {
            logging::debug(target::CODE_HOST, || {
                format!("azureDevOps: the last commits of the branches could not be read: {error}")
            });
            Vec::new()
        });
        let mut stats: HashMap<String, BranchStatsWire> = stats
            .into_iter()
            .map(|stat| (stat.name.clone(), stat))
            .collect();
        let mut branches: Vec<CodeBranch> = refs
            .into_iter()
            .map(|branch| {
                let name = short_branch(&branch.name).to_string();
                let stat = stats.remove(&name);
                branch.into_branch(name, stat, repository)
            })
            .collect();
        sort_branches(&mut branches);
        Ok(branches)
    }

    /// With details, the first 20 (the highest versions) come with their
    /// commit.
    async fn tags(
        &self,
        repository: &CodeHostRepository,
        with_details: bool,
    ) -> Result<Vec<CodeTag>> {
        let query = [("filter", "tags/"), ("peelTags", "true")];
        let refs = self.refs(repository, &query, TAG_PAGES).await?;
        let mut tags: Vec<CodeTag> = refs
            .into_iter()
            .map(|tag| tag.into_tag(repository))
            .collect();
        sort_tags(&mut tags);
        if with_details {
            let details = tags.iter().take(TAG_DETAILS).map(|tag| async {
                let sha = tag.commit_sha.as_deref()?;
                self.commit_wire(repository, sha).await.ok()
            });
            let details = join_all(details).await;
            for (tag, commit) in tags.iter_mut().zip(details) {
                let Some(commit) = commit else { continue };
                let commit = commit.into_commit();
                tag.commit_title = non_blank(Some(&commit.title));
                tag.commit_author = commit.author;
                tag.date_ms = commit.date_ms;
            }
            sort_tags(&mut tags);
        }
        Ok(tags)
    }

    async fn commits(
        &self,
        repository: &CodeHostRepository,
        reference: &CodeRef,
        cursor: Option<&str>,
    ) -> Result<CodeCommitPage> {
        let skip = offset(cursor);
        let query = [
            ("searchCriteria.itemVersion.version", &*reference.name),
            (
                "searchCriteria.itemVersion.versionType",
                version_type(reference),
            ),
            ("searchCriteria.$top", &COMMITS_PER_PAGE.to_string()),
            ("searchCriteria.$skip", &skip.to_string()),
        ];
        let url = self.repository_url(repository, "/commits", &query)?;
        let page: Vec<CommitWire> = self.get_list(url).await?;
        let next = skip.saturating_add(page.len());
        Ok(CodeCommitPage {
            next_cursor: (page.len() >= COMMITS_PER_PAGE).then(|| next.to_string()),
            items: page.into_iter().map(CommitWire::into_commit).collect(),
        })
    }

    async fn commits_between(
        &self,
        repository: &CodeHostRepository,
        since_tag: Option<&str>,
        until_tag: Option<&str>,
    ) -> Result<Vec<CodeCommit>> {
        let last = COMMITS_PER_PAGE.to_string();
        let mut query = vec![(
            "searchCriteria.$top",
            since_tag.map_or(last.as_str(), |_| COMMITS_BETWEEN),
        )];
        if let Some(tag) = until_tag {
            query.extend([
                ("searchCriteria.itemVersion.version", tag),
                ("searchCriteria.itemVersion.versionType", "tag"),
            ]);
        } else if let Some(branch) = &repository.default_branch {
            query.extend([
                ("searchCriteria.itemVersion.version", branch.as_str()),
                ("searchCriteria.itemVersion.versionType", "branch"),
            ]);
        }
        if let Some(tag) = since_tag {
            query.extend([
                ("searchCriteria.compareVersion.version", tag),
                ("searchCriteria.compareVersion.versionType", "tag"),
            ]);
        }
        let url = self.repository_url(repository, "/commits", &query)?;
        let commits: Vec<CommitWire> = self.get_list(url).await?;
        Ok(commits.into_iter().map(CommitWire::into_commit).collect())
    }

    /// The commit, then its files: up to 1,000, without line counts.
    async fn commit(&self, repository: &CodeHostRepository, sha: &str) -> Result<CodeCommitDetail> {
        let path = format!("/commits/{}/changes", segment(sha));
        let top = MAX_CHANGED_FILES.to_string();
        let url = self.repository_url(repository, &path, &[("top", &top)])?;
        let (commit, changes) = tokio::join!(
            self.commit_wire(repository, sha),
            self.get_json::<ChangesWire>(url),
        );
        let (commit, changes) = (commit?, changes?.changes.unwrap_or_default());
        Ok(CodeCommitDetail {
            message: commit
                .comment
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_string(),
            author_login: None,
            author_email: commit
                .author
                .as_ref()
                .and_then(|author| author.email.clone()),
            parent_shas: commit.parents.clone().unwrap_or_default(),
            files_truncated: changes.len() >= MAX_CHANGED_FILES,
            files: changes
                .into_iter()
                .filter_map(ChangeWire::into_file)
                .collect(),
            commit: commit.into_commit(),
        })
    }

    async fn commit_file_diff(
        &self,
        repository: &CodeHostRepository,
        commit: &CodeCommitDetail,
        file: &CodeFileChange,
    ) -> Result<CodeDiff> {
        let parent = commit.parent_shas.first().map(String::as_str);
        self.diff_between(repository, file, parent, &commit.commit.sha)
            .await
    }

    async fn push_detail(
        &self,
        repository: &CodeHostRepository,
        reference: &CodePushReference,
    ) -> Result<CodePushDetail> {
        let id = reference
            .push_id
            .as_deref()
            .ok_or(CodeHostError::NotFound)?;
        let query = [
            ("includeCommits", MAX_PUSH_COMMITS),
            ("includeRefUpdates", "true"),
        ];
        let url = self.repository_url(repository, &format!("/pushes/{}", segment(id)), &query)?;
        let push: PushWire = self.get_json(url).await?;

        let web = repository.web_url.as_deref();
        let commits: Vec<CodeCommit> = push
            .commits
            .unwrap_or_default()
            .into_iter()
            .map(|commit| CodeCommit {
                // Their address is that of the API here.
                web_url: page_url(web, &format!("commit/{}", commit.commit_id)),
                ..commit.into_commit()
            })
            .collect();
        let mut reference = reference.clone();
        let updates = push.ref_updates.unwrap_or_default();
        let update = updates
            .iter()
            .find(|update| update.branch().is_some())
            .or(updates.first());
        if let Some(update) = update {
            if let Some(name) = &update.name {
                reference.branch = short_branch(name).to_string();
            }
            reference.before_sha = update.old_object_id.clone().or(reference.before_sha);
            reference.head_sha = update.new_object_id.clone().or(reference.head_sha);
        }
        reference.actor = super::name_of(push.pushed_by).or(reference.actor);
        reference.date_ms = date::parse_ms(push.date.as_deref()).or(reference.date_ms);
        Ok(CodePushDetail {
            reference,
            total_commits: count(commits.len()),
            commits,
            changed_files: None,
            additions: None,
            deletions: None,
            compare_url: page_url(web, &format!("pushes/{id}")),
        })
    }

    /// A message makes it annotated.
    async fn create_tag(
        &self,
        repository: &CodeHostRepository,
        draft: &CodeTagDraft,
    ) -> Result<CodeTag> {
        let reference = CodeRef {
            name: draft.name.clone(),
            kind: CodeRefKind::Tag,
        };
        if let Some(message) = non_blank(draft.message.as_deref()) {
            let body = json!({
                "name": draft.name,
                "taggedObject": { "objectId": draft.commit_sha },
                "message": message,
            });
            let query = [(API_VERSION_KEY, ANNOTATED_TAG_VERSION)];
            let url = self.repository_url(repository, "/annotatedtags", &query)?;
            self.write_tag(url, &body).await?;
        } else {
            let body = json!([{
                "name": full_ref(&reference),
                "oldObjectId": NO_OBJECT,
                "newObjectId": draft.commit_sha,
            }]);
            let url = self.repository_url(repository, "/refs", &[])?;
            // 200 also when the ref was refused: its own answer says so.
            let results: super::ListWire = self.write_tag(url, &body).await?.json()?;
            let refused = results
                .items::<RefUpdateResultWire>()
                .into_iter()
                .find(|result| result.success == Some(false));
            if let Some(refused) = refused {
                return Err(refused.into_error());
            }
        }
        Ok(CodeTag {
            name: draft.name.clone(),
            commit_sha: Some(draft.commit_sha.clone()),
            date_ms: Some(self.http.now_ms()),
            message: non_blank(draft.message.as_deref()),
            web_url: version_page(repository, &reference),
            ..CodeTag::default()
        })
    }
}

/// The contents of one side of a diff.
enum Contents {
    Bytes(Vec<u8>),
    Missing,
    TooLarge,
}

impl Contents {
    fn of(bytes: Vec<u8>) -> Self {
        if bytes.len() > MAX_DIFF_BYTES {
            Self::TooLarge
        } else {
            Self::Bytes(bytes)
        }
    }

    /// `None` when it is too large.
    fn bytes(self) -> Option<Option<Vec<u8>>> {
        match self {
            Self::Bytes(bytes) => Some(Some(bytes)),
            Self::Missing => Some(None),
            Self::TooLarge => None,
        }
    }
}

impl AzureDevOps {
    async fn refs(
        &self,
        repository: &CodeHostRepository,
        filter: &[(&str, &str)],
        max_pages: usize,
    ) -> Result<Vec<RefWire>> {
        let mut query = filter.to_vec();
        query.push(("$top", REFS_PER_PAGE));
        let url = self.repository_url(repository, "/refs", &query)?;
        self.get_pages(url, max_pages).await
    }

    async fn commit_wire(&self, repository: &CodeHostRepository, sha: &str) -> Result<CommitWire> {
        let path = format!("/commits/{}", segment(sha));
        self.get_json(self.repository_url(repository, &path, &[])?)
            .await
    }

    /// The diff of `file` from `base` to `head`, from its contents: by blob
    /// when the change names it, else by path. Over 1 MiB it is not
    /// downloaded.
    pub(super) async fn diff_between(
        &self,
        repository: &CodeHostRepository,
        file: &CodeFileChange,
        base: Option<&str>,
        head: &str,
    ) -> Result<CodeDiff> {
        if file.is_binary {
            return Ok(CodeDiff::binary());
        }
        let new = match (&file.kind, &file.object_id) {
            (CodeFileChangeKind::Deleted, _) => Contents::Missing,
            (_, Some(blob)) => self.blob(repository, blob).await?,
            (_, None) => self.contents_at(repository, &file.path, head).await?,
        };
        let Some(new) = new.bytes() else {
            return Ok(CodeDiff::too_large());
        };
        let old_path = file.previous_path.as_ref().unwrap_or(&file.path);
        let old = match (&file.kind, &file.previous_object_id, base) {
            (CodeFileChangeKind::Added, ..) | (_, None, None) => Contents::Missing,
            (_, Some(blob), _) => self.blob(repository, blob).await?,
            (_, None, Some(base)) => self.contents_at(repository, old_path, base).await?,
        };
        Ok(match old.bytes() {
            Some(old) => code_contents_diff(old, new),
            None => CodeDiff::too_large(),
        })
    }

    /// The blob `id`; its size is asked first.
    async fn blob(&self, repository: &CodeHostRepository, id: &str) -> Result<Contents> {
        let path = format!("/blobs/{}", segment(id));
        let about: Result<BlobWire> = self
            .get_json(self.repository_url(repository, &path, &[])?)
            .await;
        match about {
            Ok(blob) if blob.size.is_some_and(|size| size > MAX_DIFF_BYTES as u64) => {
                return Ok(Contents::TooLarge)
            }
            Err(CodeHostError::NotFound) => return Ok(Contents::Missing),
            other => other?,
        };
        let url = self.repository_url(repository, &path, &[("$format", "octetstream")])?;
        found(self.get_bytes(url).await)
    }

    /// The file at `path` in the commit `sha`.
    async fn contents_at(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        sha: &str,
    ) -> Result<Contents> {
        let query = [
            ("path", &*format!("/{}", path.trim_start_matches('/'))),
            ("versionDescriptor.version", sha),
            ("versionDescriptor.versionType", "commit"),
            ("$format", "octetStream"),
        ];
        let url = self.repository_url(repository, "/items", &query)?;
        found(self.get_bytes(url).await)
    }

    /// A tag's refusals: a 403 is the repository's Create tag permission, not
    /// the token's scope.
    async fn write_tag(
        &self,
        url: reqwest::Url,
        body: &serde_json::Value,
    ) -> Result<super::Answer> {
        let answer = self
            .http
            .send_unchecked(Method::POST, url, Some(body))
            .await?;
        let message = host_message(&answer.body);
        match answer.status.as_u16() {
            403 => {
                return Err(CodeHostError::BlockedByRule {
                    host_message: message,
                })
            }
            400 | 409 | 422
                if message.as_deref().is_some_and(|text| {
                    text.contains("already exists") || text.contains("TF401035")
                }) =>
            {
                return Err(CodeHostError::AlreadyExists)
            }
            _ => {}
        }
        self.check_write(answer, Refusals::default())
    }
}

/// A file that is not there is one side of a diff, not a failure.
fn found(contents: Result<Vec<u8>>) -> Result<Contents> {
    match contents {
        Ok(bytes) => Ok(Contents::of(bytes)),
        Err(CodeHostError::NotFound) => Ok(Contents::Missing),
        Err(error) => Err(error),
    }
}

/// The offset a cursor stands for: 0 without one.
pub(super) fn offset(cursor: Option<&str>) -> usize {
    cursor.and_then(|cursor| cursor.parse().ok()).unwrap_or(0)
}

/// `path` without its leading slash; `None` when nothing is left.
pub(super) fn relative_path(path: Option<&str>) -> Option<String> {
    non_blank(path.map(|path| path.trim_start_matches('/')))
}

// MARK: - Wire types

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefWire {
    name: String,
    object_id: Option<String>,
    /// The commit an annotated tag points to.
    peeled_object_id: Option<String>,
    is_locked: Option<bool>,
}

impl RefWire {
    fn into_branch(
        self,
        name: String,
        stats: Option<BranchStatsWire>,
        repository: &CodeHostRepository,
    ) -> CodeBranch {
        let reference = CodeRef {
            name,
            kind: CodeRefKind::Branch,
        };
        let is_base = stats.as_ref().and_then(|stats| stats.is_base_version);
        let (ahead_count, behind_count) = stats.as_ref().map_or((None, None), |stats| {
            (stats.ahead_count, stats.behind_count)
        });
        let commit = stats.and_then(|stats| stats.commit);
        let author = commit.as_ref().and_then(|commit| commit.author.clone());
        CodeBranch {
            commit_sha: commit
                .as_ref()
                .and_then(|commit| commit.commit_id.clone())
                .or(self.object_id),
            is_default: repository.default_branch.as_ref() == Some(&reference.name)
                || is_base == Some(true),
            is_protected: self.is_locked.unwrap_or(false),
            last_commit_at_ms: author
                .as_ref()
                .and_then(|author| date::parse_ms(author.date.as_deref())),
            last_commit_author_login: author.as_ref().and_then(|author| author.email.clone()),
            last_commit_author: author.and_then(|author| author.name),
            last_commit_title: commit
                .and_then(|commit| commit.comment)
                .map(|comment| first_line(&comment)),
            ahead_count,
            behind_count,
            web_url: version_page(repository, &reference),
            name: reference.name,
        }
    }

    fn into_tag(self, repository: &CodeHostRepository) -> CodeTag {
        let reference = CodeRef {
            name: self
                .name
                .strip_prefix(TAG_REF)
                .unwrap_or(&self.name)
                .to_string(),
            kind: CodeRefKind::Tag,
        };
        CodeTag {
            commit_sha: self.peeled_object_id.or(self.object_id),
            web_url: version_page(repository, &reference),
            name: reference.name,
            ..CodeTag::default()
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BranchStatsWire {
    name: String,
    ahead_count: Option<u32>,
    behind_count: Option<u32>,
    is_base_version: Option<bool>,
    commit: Option<TipWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TipWire {
    commit_id: Option<String>,
    author: Option<AuthorWire>,
    comment: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct AuthorWire {
    name: Option<String>,
    email: Option<String>,
    date: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitWire {
    commit_id: String,
    comment: Option<String>,
    parents: Option<Vec<String>>,
    author: Option<AuthorWire>,
    remote_url: Option<String>,
}

impl CommitWire {
    fn into_commit(self) -> CodeCommit {
        let author = self.author;
        CodeCommit {
            sha: self.commit_id,
            title: first_line(self.comment.as_deref().unwrap_or_default()),
            date_ms: author
                .as_ref()
                .and_then(|author| date::parse_ms(author.date.as_deref())),
            author: author.and_then(|author| author.name),
            web_url: web_url(self.remote_url.as_deref()),
        }
    }
}

#[derive(Deserialize)]
struct ChangesWire {
    changes: Option<Vec<ChangeWire>>,
}

/// A change of a commit or of a pull request's iteration.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ChangeWire {
    item: Option<ItemWire>,
    /// `add`, `edit`, `delete`, `rename`, or some of them (`edit, rename`).
    change_type: Option<String>,
    source_server_item: Option<String>,
    original_path: Option<String>,
    change_tracking_id: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemWire {
    object_id: Option<String>,
    original_object_id: Option<String>,
    git_object_type: Option<String>,
    path: Option<String>,
    is_folder: Option<bool>,
}

impl ChangeWire {
    /// `None` for a folder.
    pub(super) fn into_file(self) -> Option<CodeFileChange> {
        let item = self.item?;
        let is_blob = item
            .git_object_type
            .as_deref()
            .is_none_or(|kind| kind == "blob");
        if item.is_folder == Some(true) || !is_blob {
            return None;
        }
        let change = self.change_type.unwrap_or_default().to_lowercase();
        let kind = if change.contains("rename") {
            CodeFileChangeKind::Renamed
        } else if change.contains("add") {
            CodeFileChangeKind::Added
        } else if change.contains("delete") {
            CodeFileChangeKind::Deleted
        } else {
            CodeFileChangeKind::Modified
        };
        let previous_path = self.source_server_item.or(self.original_path);
        let (object_id, previous_object_id) = match kind {
            CodeFileChangeKind::Added => (item.object_id, None),
            CodeFileChangeKind::Deleted => (None, item.original_object_id.or(item.object_id)),
            CodeFileChangeKind::Modified | CodeFileChangeKind::Renamed => {
                (item.object_id, item.original_object_id)
            }
        };
        Some(CodeFileChange {
            path: relative_path(item.path.as_deref())?,
            previous_path: relative_path(previous_path.as_deref())
                .filter(|_| kind == CodeFileChangeKind::Renamed),
            kind,
            additions: None,
            deletions: None,
            patch: None,
            is_binary: false,
            is_too_large: false,
            object_id,
            previous_object_id,
            change_tracking_id: self.change_tracking_id,
        })
    }
}

#[derive(Deserialize)]
struct BlobWire {
    size: Option<u64>,
}

/// A push. A listing leaves its commits out.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PushWire {
    pub(super) push_id: Option<i64>,
    pub(super) date: Option<String>,
    pub(super) pushed_by: Option<super::Identity>,
    pub(super) ref_updates: Option<Vec<RefUpdateWire>>,
    commits: Option<Vec<CommitWire>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RefUpdateWire {
    pub(super) name: Option<String>,
    old_object_id: Option<String>,
    pub(super) new_object_id: Option<String>,
}

impl RefUpdateWire {
    pub(super) fn branch(&self) -> Option<&str> {
        self.name.as_deref()?.strip_prefix(super::BRANCH_REF)
    }

    pub(super) fn tag(&self) -> Option<&str> {
        self.name.as_deref()?.strip_prefix(TAG_REF)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefUpdateResultWire {
    success: Option<bool>,
    update_status: Option<String>,
    custom_message: Option<String>,
}

impl RefUpdateResultWire {
    fn into_error(self) -> CodeHostError {
        let host_message = non_blank(self.custom_message.as_deref());
        match self.update_status.as_deref().unwrap_or_default() {
            "staleOldObjectId" | "refNameConflict" => CodeHostError::AlreadyExists,
            "createTagPermissionRequired"
            | "createBranchPermissionRequired"
            | "manageNotePermissionRequired"
            | "writePermissionRequired"
            | "rejectedByPolicy"
            | "rejectedByPlugin"
            | "locked" => CodeHostError::BlockedByRule { host_message },
            _ => CodeHostError::Rejected { host_message },
        }
    }
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
