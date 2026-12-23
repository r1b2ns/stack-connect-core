//! Branches, tags, commits, pushes and tag creation.

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{is_zero, next_cursor, page_number, page_url, GitLab, FULL_PAGE};
use crate::providers::codehost::areas::history::HistoryApi;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{host_message, segment, Answer, Refusals};
use crate::providers::codehost::logic::diffs::{code_file_diff, code_unified_diff};
use crate::providers::codehost::model::history::{
    sort_branches, sort_tags, CodeBranch, CodeCommit, CodeCommitDetail, CodeCommitPage, CodeDiff,
    CodeFileChange, CodeFileChangeKind, CodePushDetail, CodePushReference, CodeRef, CodeTag,
    CodeTagDraft,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{count, first_line, non_blank, web_url};

const BRANCH_PAGES: usize = 5;
const TAG_PAGES: usize = 3;
/// Pages of 100 of the files of a commit.
const DIFF_PAGES: usize = 5;
const MAX_DIFF_FILES: usize = DIFF_PAGES * 100;
const COMMITS_PER_PAGE: &str = "30";
const MAX_PUSH_COMMITS: usize = 100;

#[async_trait::async_trait]
impl HistoryApi for GitLab {
    async fn branches(&self, repository: &CodeHostRepository) -> Result<Vec<CodeBranch>> {
        let url = self.project_url(
            repository,
            "/repository/branches",
            &[("per_page", FULL_PAGE)],
        )?;
        let listed: Vec<BranchWire> = self.http.get_all(url, BRANCH_PAGES).await?;
        let mut branches: Vec<CodeBranch> = listed
            .into_iter()
            .map(|branch| branch.into_branch(repository.default_branch.as_deref()))
            .collect();
        sort_branches(&mut branches);
        Ok(branches)
    }

    /// One listing says everything: `with_details` changes nothing.
    async fn tags(
        &self,
        repository: &CodeHostRepository,
        _with_details: bool,
    ) -> Result<Vec<CodeTag>> {
        let url = self.project_url(
            repository,
            "/repository/tags",
            &[
                ("order_by", "updated"),
                ("sort", "desc"),
                ("per_page", FULL_PAGE),
            ],
        )?;
        let listed: Vec<TagWire> = self.http.get_all(url, TAG_PAGES).await?;
        let web = repository.web_url.as_deref();
        let mut tags: Vec<CodeTag> = listed.into_iter().map(|tag| tag.into_tag(web)).collect();
        sort_tags(&mut tags);
        Ok(tags)
    }

    async fn commits(
        &self,
        repository: &CodeHostRepository,
        reference: &CodeRef,
        cursor: Option<&str>,
    ) -> Result<CodeCommitPage> {
        let page = page_number(cursor);
        let url = self.project_url(
            repository,
            "/repository/commits",
            &[
                ("ref_name", &reference.name),
                ("per_page", COMMITS_PER_PAGE),
                ("page", &page.to_string()),
            ],
        )?;
        let answer = self.http.get(url).await?;
        let commits: Vec<CommitWire> = answer.json()?;
        Ok(CodeCommitPage {
            items: commits.into_iter().map(Into::into).collect(),
            next_cursor: next_cursor(&answer, page),
        })
    }

    async fn commits_between(
        &self,
        repository: &CodeHostRepository,
        since_tag: Option<&str>,
        until_tag: Option<&str>,
    ) -> Result<Vec<CodeCommit>> {
        let head = until_tag
            .or(repository.default_branch.as_deref())
            .unwrap_or("HEAD");
        let Some(since) = since_tag else {
            return self.last_commits(repository, head, COMMITS_PER_PAGE).await;
        };
        let comparison = self.comparison(repository, since, head).await?;
        // Oldest first in the answer.
        Ok(comparison
            .commits
            .into_iter()
            .rev()
            .map(Into::into)
            .collect())
    }

    /// The commit, then its files: up to 500, with their diffs.
    async fn commit(&self, repository: &CodeHostRepository, sha: &str) -> Result<CodeCommitDetail> {
        let path = format!("/repository/commits/{}", segment(sha));
        let url = self.project_url(repository, &path, &[])?;
        let diff_url = self.project_url(
            repository,
            &format!("{path}/diff"),
            &[("per_page", FULL_PAGE)],
        )?;
        let (detail, diffs) = tokio::join!(
            self.http.get_json::<CommitWire>(url),
            self.http.get_all::<DiffWire>(diff_url, DIFF_PAGES),
        );
        let (detail, diffs) = (detail?, diffs?);
        let message = detail
            .message
            .as_deref()
            .or(detail.title.as_deref())
            .unwrap_or_default()
            .trim()
            .to_string();
        Ok(CodeCommitDetail {
            message,
            author_login: None,
            author_email: detail.author_email.clone(),
            parent_shas: detail.parent_ids.clone().unwrap_or_default(),
            files_truncated: diffs.len() >= MAX_DIFF_FILES,
            files: diffs.into_iter().map(Into::into).collect(),
            commit: CodeCommit {
                date_ms: date::parse_ms(detail.authored_date.as_deref())
                    .or_else(|| date::parse_ms(detail.committed_date.as_deref())),
                ..detail.into()
            },
        })
    }

    async fn commit_file_diff(
        &self,
        _repository: &CodeHostRepository,
        _commit: &CodeCommitDetail,
        file: &CodeFileChange,
    ) -> Result<CodeDiff> {
        Ok(code_file_diff(file.clone()))
    }

    /// The comparison of the push; a new branch has nothing before it and
    /// lists the last commits of its head.
    async fn push_detail(
        &self,
        repository: &CodeHostRepository,
        reference: &CodePushReference,
    ) -> Result<CodePushDetail> {
        let head = reference
            .head_sha
            .as_deref()
            .ok_or(CodeHostError::NotFound)?;
        let web = repository.web_url.as_deref();
        let before = reference.before_sha.as_deref().filter(|sha| !is_zero(sha));
        let mut detail = CodePushDetail {
            reference: reference.clone(),
            commits: Vec::new(),
            total_commits: 0,
            changed_files: None,
            additions: None,
            deletions: None,
            compare_url: None,
        };
        let Some(before) = before else {
            let wanted = reference
                .commit_count
                .map_or(1, |count| {
                    usize::try_from(count).unwrap_or(MAX_PUSH_COMMITS)
                })
                .clamp(1, MAX_PUSH_COMMITS);
            detail.commits = self
                .last_commits(repository, head, &wanted.to_string())
                .await?;
            detail.total_commits = reference
                .commit_count
                .unwrap_or_else(|| count(detail.commits.len()));
            detail.compare_url = page_url(web, &format!("-/commits/{}", reference.branch));
            return Ok(detail);
        };

        let comparison = self.comparison(repository, before, head).await?;
        detail.total_commits = count(comparison.commits.len());
        detail.changed_files = comparison.diffs.map(|diffs| count(diffs.len()));
        detail.compare_url = web_url(comparison.web_url.as_deref())
            .or_else(|| page_url(web, &format!("-/compare/{before}...{head}")));
        detail.commits = comparison.commits.into_iter().map(Into::into).collect();
        detail
            .commits
            .sort_by_key(|commit| std::cmp::Reverse(commit.date_ms));
        detail.commits.truncate(MAX_PUSH_COMMITS);
        Ok(detail)
    }

    /// A message makes it annotated. Tags made through the API are not signed.
    async fn create_tag(
        &self,
        repository: &CodeHostRepository,
        draft: &CodeTagDraft,
    ) -> Result<CodeTag> {
        let mut body = json!({ "tag_name": draft.name, "ref": draft.commit_sha });
        if let Some(message) = &draft.message {
            body["message"] = message.as_str().into();
        }
        let created: TagWire = self
            .post_ref_write(repository, "/repository/tags", &body)
            .await?
            .json()?;
        let mut tag = created.into_tag(repository.web_url.as_deref());
        tag.commit_sha = tag.commit_sha.or_else(|| Some(draft.commit_sha.clone()));
        tag.date_ms = tag.date_ms.or_else(|| Some(self.http.now_ms()));
        Ok(tag)
    }
}

impl GitLab {
    /// The last commits of `head`, newest first.
    async fn last_commits(
        &self,
        repository: &CodeHostRepository,
        head: &str,
        per_page: &str,
    ) -> Result<Vec<CodeCommit>> {
        let query = [("ref_name", head), ("per_page", per_page)];
        let url = self.project_url(repository, "/repository/commits", &query)?;
        let commits: Vec<CommitWire> = self.http.get_json(url).await?;
        Ok(commits.into_iter().map(Into::into).collect())
    }

    async fn comparison(
        &self,
        repository: &CodeHostRepository,
        from: &str,
        to: &str,
    ) -> Result<ComparisonWire> {
        let query = [("from", from), ("to", to)];
        let url = self.project_url(repository, "/repository/compare", &query)?;
        self.http.get_json(url).await
    }

    /// A write that creates a tag or a release.
    pub(super) async fn post_ref_write(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        body: &Value,
    ) -> Result<Answer> {
        let url = self.project_url(repository, path, &[])?;
        let answer = self
            .http
            .send_unchecked(Method::POST, url, Some(body))
            .await?;
        if let Some(refusal) = ref_refusal(&answer) {
            return Err(refusal);
        }
        self.http.check_write(answer, Refusals::default())
    }
}

/// What GitLab refused when only its text tells: a protected pattern comes
/// with the status of a missing scope, a taken name with that of any mistake.
fn ref_refusal(answer: &Answer) -> Option<CodeHostError> {
    let message = host_message(&answer.body);
    let text = message.as_deref().unwrap_or_default().to_lowercase();
    let says = |phrases: &[&str]| phrases.iter().any(|phrase| text.contains(phrase));
    match answer.status.as_u16() {
        403 if !says(&["insufficient_scope"])
            && says(&["protect", "not allowed", "maintainer"]) =>
        {
            Some(CodeHostError::BlockedByRule {
                host_message: message,
            })
        }
        400 | 409 | 422 if says(&["already exists"]) => Some(CodeHostError::AlreadyExists),
        _ => None,
    }
}

// MARK: - Wire types

#[derive(Deserialize)]
struct BranchWire {
    name: String,
    protected: Option<bool>,
    default: Option<bool>,
    commit: Option<CommitWire>,
    web_url: Option<String>,
}

impl BranchWire {
    fn into_branch(self, default_branch: Option<&str>) -> CodeBranch {
        let is_default = self
            .default
            .unwrap_or_else(|| default_branch == Some(self.name.as_str()));
        let mut branch = CodeBranch {
            name: self.name,
            commit_sha: None,
            is_default,
            is_protected: self.protected.unwrap_or(false),
            last_commit_author: None,
            last_commit_author_login: None,
            last_commit_at_ms: None,
            last_commit_title: None,
            ahead_count: None,
            behind_count: None,
            web_url: web_url(self.web_url.as_deref()),
        };
        if let Some(commit) = self.commit {
            branch.last_commit_at_ms = date::parse_ms(commit.committed_date.as_deref())
                .or_else(|| date::parse_ms(commit.authored_date.as_deref()));
            branch.commit_sha = Some(commit.id);
            branch.last_commit_author = commit.author_name;
            branch.last_commit_author_login = commit.author_email;
            branch.last_commit_title = commit.title;
        }
        branch
    }
}

#[derive(Deserialize)]
struct TagWire {
    name: String,
    /// `null` or empty for a lightweight one.
    message: Option<String>,
    commit: Option<CommitWire>,
    /// There when the tag has a release.
    release: Option<Value>,
}

impl TagWire {
    fn into_tag(self, web: Option<&str>) -> CodeTag {
        let has_release = self.release.is_some();
        let page = if has_release { "releases" } else { "tags" };
        let commit = self.commit.map(CodeCommit::from);
        CodeTag {
            web_url: page_url(web, &format!("-/{page}/{}", self.name)),
            name: self.name,
            message: non_blank(self.message.as_deref()),
            has_release: Some(has_release),
            commit_sha: commit.as_ref().map(|commit| commit.sha.clone()),
            date_ms: commit.as_ref().and_then(|commit| commit.date_ms),
            commit_author: commit.as_ref().and_then(|commit| commit.author.clone()),
            commit_title: commit
                .map(|commit| commit.title)
                .filter(|title| !title.is_empty()),
        }
    }
}

/// A commit, as lists, branches, tags and its own answer give it.
#[derive(Deserialize)]
struct CommitWire {
    id: String,
    title: Option<String>,
    message: Option<String>,
    author_name: Option<String>,
    author_email: Option<String>,
    authored_date: Option<String>,
    committed_date: Option<String>,
    created_at: Option<String>,
    parent_ids: Option<Vec<String>>,
    web_url: Option<String>,
}

impl From<CommitWire> for CodeCommit {
    fn from(wire: CommitWire) -> Self {
        Self {
            sha: wire.id,
            title: wire
                .title
                .or_else(|| wire.message.as_deref().map(first_line))
                .unwrap_or_default(),
            author: wire.author_name,
            date_ms: date::parse_ms(wire.committed_date.as_deref())
                .or_else(|| date::parse_ms(wire.created_at.as_deref())),
            web_url: web_url(wire.web_url.as_deref()),
        }
    }
}

#[derive(Deserialize)]
struct ComparisonWire {
    commits: Vec<CommitWire>,
    diffs: Option<Vec<serde::de::IgnoredAny>>,
    web_url: Option<String>,
}

/// A changed file, of a commit or of a merge request.
#[derive(Deserialize)]
pub(super) struct DiffWire {
    old_path: Option<String>,
    new_path: String,
    new_file: Option<bool>,
    renamed_file: Option<bool>,
    deleted_file: Option<bool>,
    /// The hunks, without the `---` and `+++` lines.
    diff: Option<String>,
    too_large: Option<bool>,
    collapsed: Option<bool>,
}

impl From<DiffWire> for CodeFileChange {
    /// GitLab sends no text for a diff it finds too large or collapsed, and
    /// "Binary files … differ" for a binary one.
    fn from(wire: DiffWire) -> Self {
        let kind = if wire.new_file == Some(true) {
            CodeFileChangeKind::Added
        } else if wire.deleted_file == Some(true) {
            CodeFileChangeKind::Deleted
        } else if wire.renamed_file == Some(true) {
            CodeFileChangeKind::Renamed
        } else {
            CodeFileChangeKind::Modified
        };
        let text = wire.diff.unwrap_or_default();
        let is_binary = text.lines().any(|line| line.starts_with("Binary files "));
        let is_too_large =
            wire.too_large == Some(true) || (wire.collapsed == Some(true) && text.is_empty());
        let patch = (!is_binary && !text.is_empty()).then_some(text);
        let (additions, deletions) = patch.as_ref().map_or((0, 0), |patch| {
            let diff = code_unified_diff(patch.clone());
            (diff.additions, diff.deletions)
        });
        let (path, previous_path) = match kind {
            CodeFileChangeKind::Deleted => (wire.old_path.unwrap_or(wire.new_path), None),
            CodeFileChangeKind::Renamed => (wire.new_path, wire.old_path),
            CodeFileChangeKind::Added | CodeFileChangeKind::Modified => (wire.new_path, None),
        };
        Self {
            path,
            previous_path,
            kind,
            additions: (!is_too_large).then_some(additions),
            deletions: (!is_too_large).then_some(deletions),
            patch,
            is_binary,
            is_too_large,
            object_id: None,
            previous_object_id: None,
            change_tracking_id: None,
        }
    }
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
