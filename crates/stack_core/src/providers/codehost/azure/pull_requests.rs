//! Reading pull requests: the lists, one in full, its files, reviewers,
//! conversation and checks.

use std::collections::HashSet;

use serde::Deserialize;

use super::history::{offset, ChangeWire};
use super::policies::{allowed_methods, mergeability, verdict, EvaluationWire};
use super::threads::ThreadWire;
use super::{
    commit_id, is_same_id, name_of, page_url, short_branch, AzureDevOps, CommitRefWire, Identity,
    API_VERSION_KEY,
};
use crate::logging::{self, target};
use crate::providers::codehost::areas::pull_requests::PullRequestsApi;
use crate::providers::codehost::concurrency::join_all;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::logic::runs::latest_per_workflow;
use crate::providers::codehost::model::history::{CodeDiff, CodeFileChange, CodeFileChangePage};
use crate::providers::codehost::model::pipelines::CodePipelineRun;
use crate::providers::codehost::model::pull_requests::{
    sort_threads, CodeComment, CodeMergeMethod, CodeMergeOptions, CodePullRequest,
    CodePullRequestClosure, CodePullRequestCount, CodePullRequestDetail, CodePullRequestState,
    CodeReviewComment, CodeReviewLinePosition, CodeReviewSubmission, CodeReviewSummary,
    CodeReviewThread, CodeReviewer,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{count, CodeHostUser};

const PULL_REQUESTS_PER_PAGE: &str = "100";
const CLOSED_PULL_REQUESTS: usize = 30;
const FILES_PER_PAGE: &str = "100";
/// The builds looked at for the checks of a pull request.
const CHECK_BUILDS: &str = "50";
/// The pull requests whose threads a sync reads.
const COMMENT_LOOKUPS: usize = 10;
const POLICY_VERSION: &str = "7.1-preview.1";

#[async_trait::async_trait]
impl PullRequestsApi for AzureDevOps {
    async fn open(&self, repository: &CodeHostRepository) -> Result<Vec<CodePullRequest>> {
        let active = self
            .pull_requests(repository, "active", PULL_REQUESTS_PER_PAGE)
            .await?;
        Ok(active
            .into_iter()
            .map(|pull| pull.into_pull_request(repository))
            .collect())
    }

    async fn open_count(&self, repository: &CodeHostRepository) -> Result<CodePullRequestCount> {
        let active = self
            .pull_requests(repository, "active", PULL_REQUESTS_PER_PAGE)
            .await?;
        Ok(CodePullRequestCount {
            count: count(active.len()),
            is_lower_bound: active.len().to_string() == PULL_REQUESTS_PER_PAGE,
        })
    }

    async fn recently_closed(
        &self,
        repository: &CodeHostRepository,
    ) -> Result<Vec<CodePullRequest>> {
        let top = CLOSED_PULL_REQUESTS.to_string();
        let (completed, abandoned) = tokio::join!(
            self.pull_requests(repository, "completed", &top),
            self.pull_requests(repository, "abandoned", &top),
        );
        let mut closed: Vec<CodePullRequest> = completed?
            .into_iter()
            .chain(abandoned?)
            .map(|pull| {
                let closure = if pull.status.as_deref() == Some("completed") {
                    CodePullRequestClosure::Merged
                } else {
                    CodePullRequestClosure::Closed
                };
                CodePullRequest {
                    closed_at_ms: date::parse_ms(pull.closed_date.as_deref()),
                    closure: Some(closure),
                    requested_reviewers: Vec::new(),
                    ..pull.into_pull_request(repository)
                }
            })
            .collect();
        closed.sort_by_key(|pull| std::cmp::Reverse(pull.closed_at_ms));
        closed.truncate(CLOSED_PULL_REQUESTS);
        Ok(closed)
    }

    /// The pull request, its last push and, best effort, what the policies of
    /// its target say.
    async fn detail(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        viewer: Option<&CodeHostUser>,
    ) -> Result<CodePullRequestDetail> {
        let (pull, iteration) = tokio::join!(
            self.pull_request(repository, number),
            self.latest_iteration(repository, number),
        );
        let (pull, iteration) = (pull?, iteration.ok().flatten());
        let (evaluations, viewer_id) =
            tokio::join!(self.evaluations(repository, &pull), self.viewer_id(viewer),);
        Ok(pull.into_detail(
            repository,
            iteration.as_ref(),
            &evaluations,
            viewer_id.as_deref(),
        ))
    }

    /// Everything since the target, not only the last push. Folders are left
    /// out: a page may be shorter than asked.
    async fn changed_files(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        cursor: Option<&str>,
    ) -> Result<CodeFileChangePage> {
        let number = pull_request.number;
        let iteration = match pull_request.latest_iteration_id {
            Some(id) => Some(id),
            None => self
                .latest_iteration(repository, number)
                .await?
                .map(|iteration| iteration.id),
        };
        let Some(iteration) = iteration else {
            return Ok(CodeFileChangePage {
                items: Vec::new(),
                next_cursor: None,
            });
        };
        let skip = offset(cursor);
        let query = [
            ("$top", FILES_PER_PAGE),
            ("$skip", &*skip.to_string()),
            ("$compareTo", "0"),
        ];
        let path = pull_path(number, &format!("/iterations/{iteration}/changes"));
        let url = self.repository_url(repository, &path, &query)?;
        let page: IterationChangesWire = self.get_json(url).await?;
        Ok(CodeFileChangePage {
            items: page
                .change_entries
                .unwrap_or_default()
                .into_iter()
                .filter_map(ChangeWire::into_file)
                .collect(),
            next_cursor: page
                .next_skip
                .filter(|next| *next > skip)
                .map(|next| next.to_string()),
        })
    }

    /// Worked out from the file's contents at the common commit and at the
    /// head.
    async fn file_diff(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        file: &CodeFileChange,
    ) -> Result<CodeDiff> {
        let head = pull_request.head_sha.as_deref().ok_or_else(|| {
            CodeHostError::invalid_argument("the pull request has no commit to compare")
        })?;
        self.diff_between(repository, file, pull_request.base_sha.as_deref(), head)
            .await
    }

    async fn reviewers(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        viewer: Option<&CodeHostUser>,
    ) -> Result<Vec<CodeReviewer>> {
        let (pull, viewer_id) = tokio::join!(
            self.pull_request(repository, pull_request.number),
            self.viewer_id(viewer),
        );
        Ok(pull?.into_reviewers(viewer_id.as_deref()))
    }

    async fn conversation(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        viewer: Option<&CodeHostUser>,
    ) -> Result<Vec<CodeReviewThread>> {
        let (threads, viewer_id) = tokio::join!(
            self.threads(repository, pull_request.number),
            self.viewer_id(viewer),
        );
        let mut threads: Vec<CodeReviewThread> = threads?
            .into_iter()
            .filter_map(|thread| thread.into_thread(viewer_id.as_deref()))
            .collect();
        sort_threads(&mut threads);
        Ok(threads)
    }

    /// The builds of what the pull request merges to.
    async fn checks(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
    ) -> Result<Vec<CodePipelineRun>> {
        let branch = format!("refs/pull/{}/merge", pull_request.number);
        let query = [("$top", CHECK_BUILDS), ("branchName", branch.as_str())];
        Ok(latest_per_workflow(self.builds(repository, &query).await?))
    }

    /// One listing says it of them all.
    async fn review_summaries(
        &self,
        repository: &CodeHostRepository,
        pull_requests: &[CodePullRequest],
        viewer: Option<&CodeHostUser>,
    ) -> Result<Vec<CodeReviewSummary>> {
        if pull_requests.is_empty() {
            return Ok(Vec::new());
        }
        let (active, viewer_id) = tokio::join!(
            self.pull_requests(repository, "active", PULL_REQUESTS_PER_PAGE),
            self.viewer_id(viewer),
        );
        let wanted: HashSet<i64> = pull_requests.iter().map(|pull| pull.number).collect();
        Ok(active?
            .into_iter()
            .filter(|pull| wanted.contains(&pull.pull_request_id))
            .map(|pull| {
                let (number, has_conflicts) = (pull.pull_request_id, pull.has_conflicts());
                let reviewers = pull.into_reviewers(viewer_id.as_deref());
                CodeReviewSummary::of(number, &reviewers, has_conflicts)
            })
            .collect())
    }

    /// Of the 10 newest of `pull_requests`: none can be asked for by when it
    /// changed.
    async fn comments_since(
        &self,
        repository: &CodeHostRepository,
        since_ms: i64,
        pull_requests: &[CodePullRequest],
    ) -> Result<Vec<CodeComment>> {
        let mut newest: Vec<&CodePullRequest> = pull_requests.iter().collect();
        newest.sort_by_key(|pull| std::cmp::Reverse((pull.created_at_ms, pull.number)));
        newest.truncate(COMMENT_LOOKUPS);
        let lookups = newest
            .iter()
            .map(|pull| self.threads(repository, pull.number));
        let mut comments = Vec::new();
        for (pull, threads) in newest.iter().zip(join_all(lookups).await) {
            match threads {
                Ok(threads) => comments.extend(
                    threads
                        .into_iter()
                        .flat_map(|thread| thread.into_comments(pull, since_ms)),
                ),
                Err(error) if error.is_account_wide() => return Err(error),
                Err(error) => logging::debug(target::CODE_HOST, || {
                    format!("azureDevOps: the threads of a pull request were not read: {error}")
                }),
            }
        }
        comments.sort_by(|a, b| (b.created_at_ms, &b.id).cmp(&(a.created_at_ms, &a.id)));
        Ok(comments)
    }

    async fn submit_review(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        submission: &CodeReviewSubmission,
    ) -> Result<()> {
        self.send_review(repository, pull_request, submission).await
    }

    async fn add_line_comment(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        position: &CodeReviewLinePosition,
        body: &str,
    ) -> Result<CodeReviewThread> {
        self.start_line_thread(repository, pull_request, position, body)
            .await
    }

    async fn reply(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        thread: &CodeReviewThread,
        body: &str,
    ) -> Result<CodeReviewComment> {
        self.reply_to(repository, pull_request, &thread.id, body)
            .await
    }

    async fn add_comment(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        body: &str,
    ) -> Result<CodeReviewComment> {
        self.start_general_thread(repository, pull_request, body)
            .await
    }

    async fn merge(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        options: &CodeMergeOptions,
    ) -> Result<()> {
        self.complete(repository, pull_request, options).await
    }
}

impl AzureDevOps {
    async fn pull_requests(
        &self,
        repository: &CodeHostRepository,
        status: &str,
        top: &str,
    ) -> Result<Vec<PullRequestWire>> {
        let query = [("searchCriteria.status", status), ("$top", top)];
        self.get_list(self.repository_url(repository, "/pullrequests", &query)?)
            .await
    }

    pub(super) async fn pull_request(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> Result<PullRequestWire> {
        self.get_json(self.repository_url(repository, &pull_path(number, ""), &[])?)
            .await
    }

    /// The last push to the pull request.
    async fn latest_iteration(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> Result<Option<IterationWire>> {
        let url = self.repository_url(repository, &pull_path(number, "/iterations"), &[])?;
        let iterations: Vec<IterationWire> = self.get_list(url).await?;
        Ok(iterations.into_iter().max_by_key(|iteration| iteration.id))
    }

    /// Empty when they cannot be read.
    async fn evaluations(
        &self,
        repository: &CodeHostRepository,
        pull: &PullRequestWire,
    ) -> Vec<EvaluationWire> {
        let evaluations = async {
            let project = pull
                .repository
                .as_ref()
                .and_then(|repository| repository.project.as_ref()?.id.as_deref())
                .ok_or(CodeHostError::NotFound)?;
            let artifact = format!(
                "vstfs:///CodeReview/CodeReviewId/{project}/{}",
                pull.pull_request_id
            );
            let query = [
                ("artifactId", artifact.as_str()),
                (API_VERSION_KEY, POLICY_VERSION),
            ];
            self.get_list(self.project_url(repository, "/policy/evaluations", &query)?)
                .await
        };
        evaluations.await.unwrap_or_else(|error| {
            logging::debug(target::CODE_HOST, || {
                format!("azureDevOps: the policies of a pull request were not read: {error}")
            });
            Vec::new()
        })
    }

    async fn threads(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> Result<Vec<ThreadWire>> {
        self.get_list(self.repository_url(repository, &pull_path(number, "/threads"), &[])?)
            .await
    }
}

pub(super) fn pull_path(number: i64, suffix: &str) -> String {
    format!("/pullrequests/{number}{suffix}")
}

/// The page of a pull request, from the repository's.
pub(super) fn pull_page(web_url: Option<&str>, number: i64) -> Option<String> {
    page_url(web_url, &format!("pullrequest/{number}"))
}

// MARK: - Wire types

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PullRequestWire {
    pub(super) pull_request_id: i64,
    pub(super) title: String,
    description: Option<String>,
    /// `active`, `completed`, `abandoned`.
    pub(super) status: Option<String>,
    pub(super) is_draft: Option<bool>,
    pub(super) created_by: Option<Identity>,
    pub(super) closed_by: Option<Identity>,
    pub(super) creation_date: Option<String>,
    pub(super) closed_date: Option<String>,
    source_ref_name: Option<String>,
    pub(super) target_ref_name: Option<String>,
    /// `succeeded`, `conflicts`, `rejectedByPolicy`, `failure`, `queued`,
    /// `notSet`.
    pub(super) merge_status: Option<String>,
    pub(super) merge_failure_message: Option<String>,
    last_merge_source_commit: Option<CommitRefWire>,
    last_merge_target_commit: Option<CommitRefWire>,
    reviewers: Option<Vec<ReviewerWire>>,
    completion_options: Option<CompletionOptionsWire>,
    pub(super) repository: Option<PullRepositoryWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReviewerWire {
    #[serde(flatten)]
    pub(super) identity: Identity,
    pub(super) vote: Option<i64>,
    pub(super) is_required: Option<bool>,
    has_declined: Option<bool>,
    /// A team or a group.
    is_container: Option<bool>,
}

impl ReviewerWire {
    pub(super) fn is_team(&self) -> bool {
        self.is_container == Some(true)
    }

    fn awaits_vote(&self) -> bool {
        self.vote.unwrap_or(0) == 0 && self.has_declined != Some(true) && !self.is_team()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompletionOptionsWire {
    delete_source_branch: Option<bool>,
    merge_strategy: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct PullRepositoryWire {
    pub(super) name: Option<String>,
    project: Option<super::repositories::ProjectWire>,
}

impl PullRequestWire {
    pub(super) fn reviewers(&self) -> impl Iterator<Item = &ReviewerWire> {
        self.reviewers.iter().flatten()
    }

    pub(super) fn has_conflicts(&self) -> Option<bool> {
        self.merge_status
            .as_deref()
            .map(|status| status == "conflicts")
    }

    fn into_pull_request(self, repository: &CodeHostRepository) -> CodePullRequest {
        CodePullRequest {
            number: self.pull_request_id,
            requested_reviewers: self
                .reviewers()
                .filter(|reviewer| reviewer.awaits_vote())
                .filter_map(|reviewer| reviewer.identity.id.clone())
                .collect(),
            title: self.title,
            author: name_of(self.created_by),
            created_at_ms: date::parse_ms(self.creation_date.as_deref()),
            web_url: pull_page(repository.web_url.as_deref(), self.pull_request_id),
            is_draft: self.is_draft.unwrap_or(false),
            source_branch: self
                .source_ref_name
                .map(|name| short_branch(&name).to_string()),
            target_branch: self
                .target_ref_name
                .map(|name| short_branch(&name).to_string()),
            head_sha: commit_id(self.last_merge_source_commit.as_ref()),
            closure: None,
            closed_at_ms: None,
        }
    }

    fn into_detail(
        self,
        repository: &CodeHostRepository,
        iteration: Option<&IterationWire>,
        evaluations: &[EvaluationWire],
        viewer_id: Option<&str>,
    ) -> CodePullRequestDetail {
        let state = match self.status.as_deref() {
            Some("completed") => CodePullRequestState::Merged,
            Some("abandoned") => CodePullRequestState::Closed,
            _ if self.is_draft == Some(true) => CodePullRequestState::Draft,
            _ => CodePullRequestState::Open,
        };
        let methods = allowed_methods(evaluations);
        let options = self.completion_options.as_ref();
        let preferred = options
            .and_then(|options| options.merge_strategy.as_deref())
            .and_then(method_of)
            .filter(|method| methods.contains(method));
        let author_id = self
            .created_by
            .as_ref()
            .and_then(|author| author.id.as_deref());
        let branch =
            |name: &Option<String>| short_branch(name.as_deref().unwrap_or_default()).to_string();
        CodePullRequestDetail {
            number: self.pull_request_id,
            state,
            source_branch: branch(&self.source_ref_name),
            target_branch: branch(&self.target_ref_name),
            head_sha: commit_id(self.last_merge_source_commit.as_ref()).or_else(|| {
                commit_id(iteration.and_then(|iteration| iteration.source_ref_commit.as_ref()))
            }),
            base_sha: commit_id(
                iteration.and_then(|iteration| iteration.common_ref_commit.as_ref()),
            )
            .or_else(|| commit_id(self.last_merge_target_commit.as_ref())),
            start_sha: None,
            latest_iteration_id: iteration.map(|iteration| iteration.id),
            created_at_ms: date::parse_ms(self.creation_date.as_deref()),
            web_url: pull_page(repository.web_url.as_deref(), self.pull_request_id),
            is_viewer_author: is_same_id(author_id, viewer_id),
            mergeability: mergeability(&self, state, evaluations),
            default_merge_method: preferred.or_else(|| methods.first().copied()),
            allowed_merge_methods: methods,
            deletes_source_branch_by_default: options
                .and_then(|options| options.delete_source_branch)
                .unwrap_or(false),
            title: self.title,
            body: self.description.unwrap_or_default(),
            author: name_of(self.created_by),
            author_display_name: None,
            changed_files_count: None,
            additions: None,
            deletions: None,
            is_from_fork: false,
            // The merge tells: the host does not say up front.
            viewer_can_bypass_rules: false,
        }
    }

    /// Those who did not decline, the viewer first.
    fn into_reviewers(self, viewer_id: Option<&str>) -> Vec<CodeReviewer> {
        let mut reviewers: Vec<CodeReviewer> = self
            .reviewers
            .unwrap_or_default()
            .into_iter()
            .filter(|reviewer| reviewer.has_declined != Some(true))
            .filter_map(|reviewer| {
                let is_team = reviewer.is_team();
                let id = reviewer.identity.id?;
                Some(CodeReviewer {
                    is_viewer: is_same_id(Some(&id), viewer_id),
                    id,
                    login: reviewer.identity.unique_name,
                    display_name: reviewer.identity.display_name,
                    verdict: verdict(reviewer.vote),
                    is_required: reviewer.is_required.unwrap_or(false),
                    is_team,
                })
            })
            .collect();
        reviewers.sort_by_key(|reviewer| !reviewer.is_viewer);
        reviewers
    }
}

fn method_of(strategy: &str) -> Option<CodeMergeMethod> {
    Some(match strategy {
        "noFastForward" => CodeMergeMethod::Merge,
        "squash" => CodeMergeMethod::Squash,
        "rebase" => CodeMergeMethod::Rebase,
        "rebaseMerge" => CodeMergeMethod::RebaseMerge,
        _ => return None,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IterationWire {
    id: i64,
    source_ref_commit: Option<CommitRefWire>,
    common_ref_commit: Option<CommitRefWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IterationChangesWire {
    change_entries: Option<Vec<ChangeWire>>,
    next_skip: Option<usize>,
}

#[cfg(test)]
#[path = "pull_requests_tests.rs"]
mod tests;
