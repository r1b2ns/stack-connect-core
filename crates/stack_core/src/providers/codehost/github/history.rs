//! Branches, tags, commits, pushes and tag creation.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use serde_json::json;

use super::{login, next_cursor, page_number, page_url, Account, GitHub, FULL_PAGE};
use crate::providers::codehost::areas::history::HistoryApi;
use crate::providers::codehost::concurrency::join_all;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::segment;
use crate::providers::codehost::logic::diffs::code_file_diff;
use crate::providers::codehost::model::history::{
    sort_branches, sort_tags, CodeBranch, CodeCommit, CodeCommitDetail, CodeCommitPage, CodeDiff,
    CodeFileChange, CodeFileChangeKind, CodePushDetail, CodePushReference, CodeRef, CodeTag,
    CodeTagDraft,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{count, first_line, web_url};

const BRANCH_PAGES: usize = 5;
const TAG_PAGES: usize = 3;
/// The branches and tags whose last commit is read, one call each.
const DETAIL_LOOKUPS: usize = 20;
const COMMITS_PER_PAGE: &str = "30";
const MAX_PUSH_COMMITS: usize = 100;

#[async_trait::async_trait]
impl HistoryApi for GitHub {
    async fn branches(&self, repository: &CodeHostRepository) -> Result<Vec<CodeBranch>> {
        let url = self.repository_url(repository, "/branches", &[("per_page", FULL_PAGE)])?;
        let listed: Vec<BranchWire> = self.http.get_all(url, BRANCH_PAGES).await?;
        let web = repository.web_url.as_deref();
        let mut branches: Vec<CodeBranch> = listed
            .into_iter()
            .map(|branch| CodeBranch {
                is_default: repository.default_branch.as_ref() == Some(&branch.name),
                is_protected: branch.protected.unwrap_or(false),
                web_url: page_url(web, &format!("tree/{}", branch.name)),
                commit_sha: branch.commit.and_then(|commit| commit.sha),
                name: branch.name,
                last_commit_author: None,
                last_commit_author_login: None,
                last_commit_at_ms: None,
                last_commit_title: None,
                ahead_count: None,
                behind_count: None,
            })
            .collect();

        // The listing has no commit details.
        let tips = self
            .tip_commits(repository, branches_needing_details(&branches))
            .await;
        for branch in &mut branches {
            let Some(tip) = branch.commit_sha.as_ref().and_then(|sha| tips.get(sha)) else {
                continue;
            };
            branch.last_commit_author = tip.author_name();
            branch.last_commit_author_login = login(tip.author.clone());
            branch.last_commit_at_ms = tip.date_ms();
            branch.last_commit_title = Some(first_line(&tip.commit.message));
        }
        sort_branches(&mut branches);
        Ok(branches)
    }

    async fn tags(
        &self,
        repository: &CodeHostRepository,
        with_details: bool,
    ) -> Result<Vec<CodeTag>> {
        let url = self.repository_url(repository, "/tags", &[("per_page", FULL_PAGE)])?;
        let web = repository.web_url.as_deref();
        let listing = async {
            let listed: Vec<TagWire> = self.http.get_all(url, TAG_PAGES).await?;
            let mut tags: Vec<CodeTag> = listed
                .into_iter()
                .map(|tag| CodeTag {
                    web_url: page_url(web, &format!("tree/{}", tag.name)),
                    commit_sha: tag.commit.and_then(|commit| commit.sha),
                    name: tag.name,
                    ..CodeTag::default()
                })
                .collect();
            sort_tags(&mut tags);
            Ok::<_, CodeHostError>(tags)
        };
        if !with_details {
            return listing.await;
        }

        let (tags, released) = tokio::join!(listing, self.released_tag_names(repository));
        let mut tags = tags?;
        let picked = tags
            .iter()
            .take(DETAIL_LOOKUPS)
            .filter_map(|tag| tag.commit_sha.clone())
            .collect();
        let tips = self.tip_commits(repository, picked).await;
        for tag in &mut tags {
            if let Some(tip) = tag.commit_sha.as_ref().and_then(|sha| tips.get(sha)) {
                tag.commit_title = Some(first_line(&tip.commit.message));
                tag.commit_author = tip.author_name();
                tag.date_ms = tip.date_ms();
            }
            let Some(released) = &released else { continue };
            let has_release = released.contains(&tag.name);
            tag.has_release = Some(has_release);
            if has_release {
                tag.web_url = page_url(web, &format!("releases/tag/{}", tag.name));
            }
        }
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
        let url = self.repository_url(
            repository,
            "/commits",
            &[
                ("sha", &reference.name),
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
            let url = self.repository_url(
                repository,
                "/commits",
                &[("sha", head), ("per_page", COMMITS_PER_PAGE)],
            )?;
            let commits: Vec<CommitWire> = self.http.get_json(url).await?;
            return Ok(commits.into_iter().map(Into::into).collect());
        };
        let path = format!("/compare/{}...{}", segment(since), segment(head));
        let url = self.repository_url(repository, &path, &[("per_page", FULL_PAGE)])?;
        let comparison: ComparisonWire = self.http.get_json(url).await?;
        // Oldest first in the answer.
        Ok(comparison
            .commits
            .into_iter()
            .rev()
            .map(Into::into)
            .collect())
    }

    /// The commit and its first page of files: up to 300, with their patches.
    async fn commit(&self, repository: &CodeHostRepository, sha: &str) -> Result<CodeCommitDetail> {
        let url = self.repository_url(repository, &format!("/commits/{}", segment(sha)), &[])?;
        let answer = self.http.get(url).await?;
        let detail: CommitDetailWire = answer.json()?;
        Ok(CodeCommitDetail {
            message: detail.commit.commit.message.clone(),
            author_login: login(detail.commit.author.clone()),
            author_email: detail
                .commit
                .commit
                .author
                .as_ref()
                .and_then(|author| author.email.clone()),
            parent_shas: detail
                .parents
                .unwrap_or_default()
                .into_iter()
                .map(|parent| parent.sha)
                .collect(),
            files: detail
                .files
                .unwrap_or_default()
                .into_iter()
                .map(Into::into)
                .collect(),
            files_truncated: answer.has_next_page(),
            commit: detail.commit.into(),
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
        let Some(before) = before else {
            let wanted = reference
                .commit_count
                .map_or(1, |count| {
                    usize::try_from(count).unwrap_or(MAX_PUSH_COMMITS)
                })
                .clamp(1, MAX_PUSH_COMMITS);
            let url = self.repository_url(
                repository,
                "/commits",
                &[("sha", head), ("per_page", &wanted.to_string())],
            )?;
            let commits: Vec<CommitWire> = self.http.get_json(url).await?;
            return Ok(CodePushDetail {
                reference: reference.clone(),
                total_commits: reference
                    .commit_count
                    .unwrap_or_else(|| count(commits.len())),
                commits: commits.into_iter().map(Into::into).collect(),
                changed_files: None,
                additions: None,
                deletions: None,
                compare_url: page_url(web, &format!("commits/{head}")),
            });
        };

        let path = format!("/compare/{}...{}", segment(before), segment(head));
        let comparison: ComparisonWire = self
            .http
            .get_json(self.repository_url(repository, &path, &[])?)
            .await?;
        let files = comparison.files;
        let sum = |lines: fn(&FileCountsWire) -> Option<u32>| {
            files
                .as_ref()
                .filter(|files| !files.is_empty())
                .map(|files| {
                    files
                        .iter()
                        .filter_map(lines)
                        .fold(0_u32, u32::saturating_add)
                })
        };
        Ok(CodePushDetail {
            reference: reference.clone(),
            total_commits: comparison
                .total_commits
                .unwrap_or_else(|| count(comparison.commits.len())),
            commits: comparison
                .commits
                .into_iter()
                .rev()
                .take(MAX_PUSH_COMMITS)
                .map(Into::into)
                .collect(),
            changed_files: files.as_ref().map(|files| count(files.len())),
            additions: sum(|file| file.additions),
            deletions: sum(|file| file.deletions),
            compare_url: web_url(comparison.html_url.as_deref())
                .or_else(|| page_url(web, &format!("compare/{before}...{head}"))),
        })
    }

    /// A lightweight tag is a ref on the commit. An annotated one is a tag
    /// object first, then a ref on that object. Tags made through the API are
    /// not signed.
    async fn create_tag(
        &self,
        repository: &CodeHostRepository,
        draft: &CodeTagDraft,
    ) -> Result<CodeTag> {
        let mut sha = draft.commit_sha.clone();
        if let Some(message) = &draft.message {
            let body = json!({
                "tag": draft.name,
                "message": message,
                "object": draft.commit_sha,
                "type": "commit",
            });
            let object: GitObjectWire = self
                .post_ref_write(repository, "/git/tags", &body)
                .await?
                .json()?;
            sha = object.sha;
        }
        let body = json!({ "ref": format!("refs/tags/{}", draft.name), "sha": sha });
        self.post_ref_write(repository, "/git/refs", &body).await?;
        Ok(CodeTag {
            name: draft.name.clone(),
            commit_sha: Some(draft.commit_sha.clone()),
            date_ms: Some(self.http.now_ms()),
            commit_title: None,
            commit_author: None,
            message: draft.message.clone(),
            has_release: Some(false),
            web_url: page_url(
                repository.web_url.as_deref(),
                &format!("tree/{}", draft.name),
            ),
        })
    }
}

impl GitHub {
    /// The commits at `shas`, by sha. One that cannot be read is missing.
    async fn tip_commits(
        &self,
        repository: &CodeHostRepository,
        shas: Vec<String>,
    ) -> HashMap<String, CommitWire> {
        let lookups = shas.into_iter().map(|sha| async move {
            // The first of the list that starts at it: without its files.
            let url = self
                .repository_url(repository, "/commits", &[("sha", &sha), ("per_page", "1")])
                .ok()?;
            let commits: Vec<CommitWire> = self.http.get_json(url).await.ok()?;
            Some((sha, commits.into_iter().next()?))
        });
        join_all(lookups).await.into_iter().flatten().collect()
    }

    /// The tags of the latest 100 published releases, unknown when the
    /// listing fails.
    async fn released_tag_names(&self, repository: &CodeHostRepository) -> Option<HashSet<String>> {
        let url = self
            .repository_url(repository, "/releases", &[("per_page", FULL_PAGE)])
            .ok()?;
        let releases: Vec<ReleaseNameWire> = self.http.get_json(url).await.ok()?;
        Some(
            releases
                .into_iter()
                .filter(|release| release.draft != Some(true))
                .filter_map(|release| release.tag_name)
                .collect(),
        )
    }
}

/// The commits of the branches a screen shows first: the default one, the
/// protected ones, then the host's order.
fn branches_needing_details(branches: &[CodeBranch]) -> Vec<String> {
    let rank = |branch: &CodeBranch| match (branch.is_default, branch.is_protected) {
        (true, _) => 0,
        (false, true) => 1,
        (false, false) => 2,
    };
    let mut ordered: Vec<&CodeBranch> = branches.iter().collect();
    ordered.sort_by_key(|branch| rank(branch));
    ordered
        .into_iter()
        .take(DETAIL_LOOKUPS)
        .filter_map(|branch| branch.commit_sha.clone())
        .collect()
}

/// No commit: what a push says came before a new branch.
pub(super) fn is_zero(sha: &str) -> bool {
    sha.bytes().all(|byte| byte == b'0')
}

// MARK: - Wire types

#[derive(Deserialize)]
struct ShaWire {
    sha: Option<String>,
}

#[derive(Deserialize)]
struct BranchWire {
    name: String,
    commit: Option<ShaWire>,
    protected: Option<bool>,
}

#[derive(Deserialize)]
struct TagWire {
    name: String,
    commit: Option<ShaWire>,
}

#[derive(Deserialize)]
struct ReleaseNameWire {
    tag_name: Option<String>,
    draft: Option<bool>,
}

#[derive(Deserialize)]
struct GitObjectWire {
    sha: String,
}

#[derive(Deserialize)]
struct CommitWire {
    sha: String,
    commit: CommitTextWire,
    author: Option<Account>,
    html_url: Option<String>,
}

#[derive(Deserialize)]
struct CommitTextWire {
    message: String,
    author: Option<PersonWire>,
}

#[derive(Deserialize)]
struct PersonWire {
    name: Option<String>,
    email: Option<String>,
    date: Option<String>,
}

impl CommitWire {
    /// The name in the commit, else the account it belongs to.
    fn author_name(&self) -> Option<String> {
        self.commit
            .author
            .as_ref()
            .and_then(|author| author.name.clone())
            .or_else(|| login(self.author.clone()))
    }

    fn date_ms(&self) -> Option<i64> {
        date::parse_ms(self.commit.author.as_ref()?.date.as_deref())
    }
}

impl From<CommitWire> for CodeCommit {
    fn from(wire: CommitWire) -> Self {
        Self {
            title: first_line(&wire.commit.message),
            author: wire.author_name(),
            date_ms: wire.date_ms(),
            web_url: web_url(wire.html_url.as_deref()),
            sha: wire.sha,
        }
    }
}

#[derive(Deserialize)]
struct CommitDetailWire {
    #[serde(flatten)]
    commit: CommitWire,
    parents: Option<Vec<ParentWire>>,
    files: Option<Vec<FileWire>>,
}

#[derive(Deserialize)]
struct ParentWire {
    sha: String,
}

/// A changed file, of a commit or of a pull request.
#[derive(Deserialize)]
pub(super) struct FileWire {
    filename: String,
    previous_filename: Option<String>,
    status: Option<String>,
    additions: Option<u32>,
    deletions: Option<u32>,
    patch: Option<String>,
}

impl From<FileWire> for CodeFileChange {
    /// GitHub sends no patch for a binary file, nor for a diff too large to
    /// show: a file without a patch and without changed lines is binary.
    fn from(wire: FileWire) -> Self {
        let kind = match wire.status.as_deref() {
            Some("added" | "copied") => CodeFileChangeKind::Added,
            Some("removed") => CodeFileChangeKind::Deleted,
            Some("renamed") => CodeFileChangeKind::Renamed,
            _ => CodeFileChangeKind::Modified,
        };
        let is_renamed = kind == CodeFileChangeKind::Renamed;
        let patch = wire.patch.filter(|patch| !patch.is_empty());
        let changes_lines = wire.additions.unwrap_or(0) > 0 || wire.deletions.unwrap_or(0) > 0;
        Self {
            path: wire.filename,
            previous_path: wire.previous_filename.filter(|_| is_renamed),
            kind,
            additions: wire.additions,
            deletions: wire.deletions,
            is_binary: patch.is_none() && !changes_lines && !is_renamed,
            is_too_large: patch.is_none() && changes_lines,
            patch,
            object_id: None,
            previous_object_id: None,
            change_tracking_id: None,
        }
    }
}

#[derive(Deserialize)]
struct ComparisonWire {
    commits: Vec<CommitWire>,
    total_commits: Option<u32>,
    files: Option<Vec<FileCountsWire>>,
    html_url: Option<String>,
}

#[derive(Deserialize)]
struct FileCountsWire {
    additions: Option<u32>,
    deletions: Option<u32>,
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
