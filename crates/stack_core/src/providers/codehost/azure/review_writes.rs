//! Reviewing, commenting on and completing a pull request. All of it takes
//! Code with Read & write.

use std::collections::HashMap;

use reqwest::Method;
use serde_json::{json, Value};

use super::pull_requests::{pull_path, PullRequestWire};
use super::threads::{CommentWire, ThreadWire};
use super::{commit_message, AzureDevOps};
use crate::providers::codehost::areas::pull_requests::PullRequestsApi;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{segment, Refusals};
use crate::providers::codehost::model::non_blank;
use crate::providers::codehost::model::pull_requests::{
    CodeMergeMethod, CodeMergeOptions, CodePullRequestDetail, CodeReviewComment,
    CodeReviewLinePosition, CodeReviewLineSide, CodeReviewSubmission, CodeReviewSubmissionVerdict,
    CodeReviewThread,
};
use crate::providers::codehost::model::repository::CodeHostRepository;

/// Pages of 100 files looked through for those commented on.
const TRACKING_PAGES: usize = 10;

impl AzureDevOps {
    /// Each line comment as a thread, the summary as another, then the vote.
    pub(super) async fn send_review(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        submission: &CodeReviewSubmission,
    ) -> Result<()> {
        // Nothing is sent when one of them has no line, or nobody can vote.
        let positions: Vec<&CodeReviewLinePosition> = submission
            .comments
            .iter()
            .map(|comment| &comment.position)
            .collect();
        for position in &positions {
            check_position(position)?;
        }
        let vote = match vote(submission.verdict) {
            Some(vote) => {
                let viewer = self.connection().await?.user_id().ok_or_else(|| {
                    CodeHostError::invalid_response("the host does not say whose token this is")
                })?;
                Some((viewer, vote))
            }
            None => None,
        };

        if !positions.is_empty() {
            let tracking = self
                .tracking_ids(repository, pull_request, &positions)
                .await;
            for comment in &submission.comments {
                let position = Some(&comment.position);
                let body = thread_body(&comment.body, position, pull_request, &tracking);
                self.post_thread(repository, pull_request, &body).await?;
            }
        }
        if let Some(summary) = non_blank(Some(&submission.summary)) {
            let body = thread_body(&summary, None, pull_request, &HashMap::new());
            self.post_thread(repository, pull_request, &body).await?;
        }
        if let Some((viewer, vote)) = vote {
            let suffix = format!("/reviewers/{}", segment(&viewer));
            let path = pull_path(pull_request.number, &suffix);
            let url = self.repository_url(repository, &path, &[])?;
            self.write(Method::PUT, url, Some(&json!({ "vote": vote })))
                .await?;
        }
        Ok(())
    }

    pub(super) async fn start_line_thread(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        position: &CodeReviewLinePosition,
        body: &str,
    ) -> Result<CodeReviewThread> {
        check_position(position)?;
        let tracking = self
            .tracking_ids(repository, pull_request, &[position])
            .await;
        let body = thread_body(body, Some(position), pull_request, &tracking);
        self.post_thread(repository, pull_request, &body).await
    }

    pub(super) async fn start_general_thread(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        body: &str,
    ) -> Result<CodeReviewComment> {
        let body = thread_body(body, None, pull_request, &HashMap::new());
        let thread = self.post_thread(repository, pull_request, &body).await?;
        // Never empty: see `ThreadWire::into_thread`.
        thread.comments.into_iter().next().ok_or_else(empty_thread)
    }

    /// The thread as it was made: what the viewer wrote.
    async fn post_thread(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        body: &Value,
    ) -> Result<CodeReviewThread> {
        let path = pull_path(pull_request.number, "/threads");
        let url = self.repository_url(repository, &path, &[])?;
        let thread: ThreadWire = self.write(Method::POST, url, Some(body)).await?.json()?;
        let mut thread = thread.into_thread(None).ok_or_else(empty_thread)?;
        for comment in &mut thread.comments {
            comment.is_viewer = true;
        }
        Ok(thread)
    }

    pub(super) async fn reply_to(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        thread_id: &str,
        body: &str,
    ) -> Result<CodeReviewComment> {
        let suffix = format!("/threads/{}/comments", segment(thread_id));
        let path = pull_path(pull_request.number, &suffix);
        let url = self.repository_url(repository, &path, &[])?;
        let comment: CommentWire = self
            .write(Method::POST, url, Some(&comment_body(body, 1)))
            .await?
            .json()?;
        Ok(CodeReviewComment {
            is_viewer: true,
            ..comment.into_comment(thread_id, None)
        })
    }

    /// What each file of `positions` is tracked by in the last push. Best
    /// effort: without it a thread is still on its file and line.
    async fn tracking_ids(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        positions: &[&CodeReviewLinePosition],
    ) -> HashMap<String, i64> {
        let mut ids = HashMap::new();
        let mut cursor: Option<String> = None;
        for _ in 0..TRACKING_PAGES {
            let page = self
                .changed_files(repository, pull_request, cursor.as_deref())
                .await;
            let Ok(page) = page else { break };
            ids.extend(
                page.items
                    .into_iter()
                    .filter_map(|file| Some((file.path, file.change_tracking_id?))),
            );
            cursor = page.next_cursor;
            let has_all = positions
                .iter()
                .all(|position| ids.contains_key(&position.path));
            if has_all || cursor.is_none() {
                break;
            }
        }
        ids
    }

    /// Completes the pull request. Azure DevOps answers at once and merges
    /// after: it is looked at again until it is merged or refused.
    pub(super) async fn complete(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        options: &CodeMergeOptions,
    ) -> Result<()> {
        let head = options
            .expected_head_sha
            .as_ref()
            .or(pull_request.head_sha.as_ref())
            .ok_or_else(|| CodeHostError::invalid_argument("the pull request has no commit"))?;
        let mut completion = json!({
            "mergeStrategy": match options.method {
                CodeMergeMethod::Merge | CodeMergeMethod::FastForward => "noFastForward",
                CodeMergeMethod::Squash => "squash",
                CodeMergeMethod::Rebase => "rebase",
                CodeMergeMethod::RebaseMerge => "rebaseMerge",
            },
            "deleteSourceBranch": options.delete_source_branch,
        });
        if let Some(message) = commit_message(options) {
            completion["mergeCommitMessage"] = message.into();
        }
        if options.bypass_rules {
            let reason = non_blank(options.bypass_reason.as_deref()).ok_or_else(|| {
                CodeHostError::invalid_argument("bypassing the policies needs a reason")
            })?;
            completion["bypassPolicy"] = true.into();
            completion["bypassReason"] = reason.into();
        }
        let body = json!({
            "status": "completed",
            "lastMergeSourceCommit": { "commitId": head },
            "completionOptions": completion,
        });
        let url = self.repository_url(repository, &pull_path(pull_request.number, ""), &[])?;
        let refusals = Refusals {
            conflict_is_head_change: true,
            unauthorized_is_rejection: false,
            // Without the right to bypass, not without the scope.
            forbidden_is_rejection: options.bypass_rules,
        };
        let answer = self
            .write_with(Method::PATCH, url, Some(&body), refusals)
            .await?;
        // One that cannot be read was taken all the same.
        let pull = answer.json::<PullRequestWire>();
        if pull.is_ok_and(|pull| pull.status.as_deref() == Some("completed")) {
            return Ok(());
        }
        for delay in &self.merge_delays {
            tokio::time::sleep(*delay).await;
            // A hiccup while it merges: look again.
            if let Ok(pull) = self.pull_request(repository, pull_request.number).await {
                if pull.is_completed(options.bypass_rules)? {
                    return Ok(());
                }
            }
        }
        Err(CodeHostError::MergeStillProcessing)
    }
}

impl PullRequestWire {
    /// Whether it was merged; an error when it will not be. The policies
    /// `bypassed` still reject it until it is.
    fn is_completed(&self, bypassed: bool) -> Result<bool> {
        let is_refused = match self.merge_status.as_deref() {
            Some("conflicts" | "failure") => true,
            Some("rejectedByPolicy") => !bypassed,
            _ => false,
        };
        match self.status.as_deref() {
            Some("completed") => Ok(true),
            Some("abandoned") => Err(CodeHostError::Rejected { host_message: None }),
            _ if is_refused => Err(CodeHostError::Rejected {
                host_message: non_blank(self.merge_failure_message.as_deref()),
            }),
            _ => Ok(false),
        }
    }
}

fn empty_thread() -> CodeHostError {
    CodeHostError::invalid_response("the new thread is empty")
}

fn check_position(position: &CodeReviewLinePosition) -> Result<()> {
    if position.line().is_none() {
        return Err(CodeHostError::invalid_argument(
            "a line comment has no line",
        ));
    }
    Ok(())
}

/// `None` for a review without a verdict: it casts no vote.
fn vote(verdict: CodeReviewSubmissionVerdict) -> Option<i64> {
    match verdict {
        CodeReviewSubmissionVerdict::Comment => None,
        CodeReviewSubmissionVerdict::Approve => Some(10),
        CodeReviewSubmissionVerdict::ApproveWithSuggestions => Some(5),
        CodeReviewSubmissionVerdict::WaitForAuthor => Some(-5),
        CodeReviewSubmissionVerdict::RequestChanges => Some(-10),
    }
}

/// `parent`: 0 for the first comment of a thread, 1 for an answer to it.
fn comment_body(text: &str, parent: i64) -> Value {
    json!({ "parentCommentId": parent, "content": text, "commentType": 1 })
}

/// An active thread, on `position` or, without one, on the pull request.
fn thread_body(
    text: &str,
    position: Option<&CodeReviewLinePosition>,
    pull_request: &CodePullRequestDetail,
    tracking: &HashMap<String, i64>,
) -> Value {
    let mut body = json!({ "comments": [comment_body(text, 0)], "status": 1 });
    let Some((position, line)) = position.and_then(|it| Some((it, it.line()?))) else {
        return body;
    };
    let mark = json!({ "line": line, "offset": 1 });
    let (start, end) = match position.side {
        CodeReviewLineSide::New => ("rightFileStart", "rightFileEnd"),
        CodeReviewLineSide::Old => ("leftFileStart", "leftFileEnd"),
    };
    body["threadContext"] = json!({
        "filePath": format!("/{}", position.path),
        start: mark,
        end: mark,
    });
    if let Some(iteration) = pull_request.latest_iteration_id {
        let mut context = json!({
            "iterationContext": {
                "firstComparingIteration": 1,
                "secondComparingIteration": iteration,
            },
        });
        if let Some(id) = tracking.get(&position.path) {
            context["changeTrackingId"] = (*id).into();
        }
        body["pullRequestThreadContext"] = context;
    }
    body
}

#[cfg(test)]
#[path = "review_writes_tests.rs"]
mod tests;
