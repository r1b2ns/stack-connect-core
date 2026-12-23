//! Reviewing, commenting on and merging a merge request. All of it takes the
//! `api` scope.
//!
//! GitLab sets a reviewer to "Requested changes" only from its own page: no
//! API does. Asking for changes takes the viewer's approval back and says so
//! in a comment.

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};

use super::pull_requests::{DiscussionWire, NoteWire};
use super::GitLab;
use crate::logging::{self, target};
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{segment, Answer, Refusals};
use crate::providers::codehost::model::non_blank;
use crate::providers::codehost::model::pull_requests::{
    code_merge_method_takes_message, CodeMergeMethod, CodeMergeOptions, CodePullRequestDetail,
    CodeReviewComment, CodeReviewLinePosition, CodeReviewLineSide, CodeReviewSubmission,
    CodeReviewSubmissionVerdict, CodeReviewThread,
};
use crate::providers::codehost::model::repository::CodeHostRepository;

/// Written to the merge request, for everyone in it: not translated.
const CHANGES_REQUESTED: &str = "**Changes requested**";

/// Of the writes that name the head commit or take a right of their own.
const REFUSALS: Refusals = Refusals {
    conflict_is_head_change: true,
    unauthorized_is_rejection: true,
    forbidden_is_rejection: false,
};

impl GitLab {
    /// The line comments, then the summary, then the verdict.
    pub(super) async fn send_review(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        submission: &CodeReviewSubmission,
    ) -> Result<()> {
        // Nothing is sent when one of them has no line.
        let comments = submission
            .comments
            .iter()
            .map(|comment| {
                Ok(json!({
                    "note": comment.body,
                    "position": position_body(&comment.position, pull_request)?,
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        if !comments.is_empty() {
            self.publish_together(repository, pull_request, &comments)
                .await?;
        }

        let summary = non_blank(Some(&submission.summary));
        match submission.verdict {
            CodeReviewSubmissionVerdict::Comment => {
                if let Some(summary) = summary {
                    self.add_note(repository, pull_request, &summary).await?;
                }
            }
            CodeReviewSubmissionVerdict::Approve
            | CodeReviewSubmissionVerdict::ApproveWithSuggestions => {
                if let Some(summary) = summary {
                    self.add_note(repository, pull_request, &summary).await?;
                }
                let mut body = json!({});
                if let Some(head) = &pull_request.head_sha {
                    body["sha"] = head.as_str().into();
                }
                let path = request_path(pull_request, "/approve");
                self.write_with(Method::POST, repository, &path, Some(&body), REFUSALS)
                    .await?;
            }
            CodeReviewSubmissionVerdict::RequestChanges
            | CodeReviewSubmissionVerdict::WaitForAuthor => {
                let approvals = self.approvals(repository, pull_request.number).await;
                if approvals.is_ok_and(|approvals| approvals.user_has_approved == Some(true)) {
                    let path = request_path(pull_request, "/unapprove");
                    self.write_with(Method::POST, repository, &path, None, REFUSALS)
                        .await?;
                }
                let note = match summary {
                    Some(summary) => format!("{CHANGES_REQUESTED}\n\n{summary}"),
                    None => CHANGES_REQUESTED.to_string(),
                };
                self.add_note(repository, pull_request, &note).await?;
            }
        }
        Ok(())
    }

    /// The comments as drafts, published at once: one notification. When one
    /// is refused the others are deleted, so that sending the review again
    /// does not write them twice. GitLab publishes every draft the person has
    /// on the merge request, those they left on its page too.
    async fn publish_together(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        comments: &[Value],
    ) -> Result<()> {
        let path = request_path(pull_request, "/draft_notes");
        let mut drafts = Vec::new();
        let mut result = Ok(());
        for comment in comments {
            match self.post(repository, &path, comment).await {
                Ok(answer) => drafts.extend(answer.json::<DraftWire>().map(|draft| draft.id)),
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        if result.is_ok() {
            let publish = format!("{path}/bulk_publish");
            result = self
                .write(Method::POST, repository, &publish, None)
                .await
                .map(|_| ());
        }
        if result.is_err() {
            for draft in drafts {
                let draft_path = format!("{path}/{draft}");
                let deleted = self
                    .write(Method::DELETE, repository, &draft_path, None)
                    .await;
                if deleted.is_err() {
                    logging::warn(target::CODE_HOST, || {
                        "gitlab: a draft comment of a refused review was not deleted".to_string()
                    });
                }
            }
        }
        result
    }

    pub(super) async fn start_line_thread(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        position: &CodeReviewLinePosition,
        body: &str,
    ) -> Result<CodeReviewThread> {
        let payload = json!({
            "body": body,
            "position": position_body(position, pull_request)?,
        });
        let path = request_path(pull_request, "/discussions");
        let discussion: DiscussionWire = self.post(repository, &path, &payload).await?.json()?;
        let mut thread = discussion
            .into_thread(None)
            .ok_or_else(|| CodeHostError::invalid_response("the new thread is empty"))?;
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
        let suffix = format!("/discussions/{}/notes", segment(thread_id));
        self.post_note(repository, &request_path(pull_request, &suffix), body)
            .await
    }

    pub(super) async fn add_note(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        body: &str,
    ) -> Result<CodeReviewComment> {
        self.post_note(repository, &request_path(pull_request, "/notes"), body)
            .await
    }

    async fn post_note(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        body: &str,
    ) -> Result<CodeReviewComment> {
        let note: NoteWire = self
            .post(repository, path, &json!({ "body": body }))
            .await?
            .json()?;
        Ok(CodeReviewComment {
            is_viewer: true,
            ..note.into_review_comment(None)
        })
    }

    async fn post(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        body: &Value,
    ) -> Result<Answer> {
        self.write(Method::POST, repository, path, Some(body)).await
    }

    /// GitLab has no way around its rules: asked for one, nothing is sent.
    pub(super) async fn merge_request_with(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        options: &CodeMergeOptions,
    ) -> Result<()> {
        if options.bypass_rules {
            return Err(CodeHostError::BypassUnsupported);
        }
        let is_squash = options.method == CodeMergeMethod::Squash;
        let mut body = json!({
            "squash": is_squash,
            "should_remove_source_branch": options.delete_source_branch,
        });
        if let Some(head) = &options.expected_head_sha {
            body["sha"] = head.as_str().into();
        }
        if let Some(message) = commit_message(options) {
            let field = if is_squash {
                "squash_commit_message"
            } else {
                "merge_commit_message"
            };
            body[field] = message.into();
        }
        let path = request_path(pull_request, "/merge");
        self.write_with(Method::PUT, repository, &path, Some(&body), REFUSALS)
            .await?;
        Ok(())
    }
}

/// The title and the message as the one text GitLab takes. A message without
/// a title is all of it: GitLab has no title of its own to add.
fn commit_message(options: &CodeMergeOptions) -> Option<String> {
    if !code_merge_method_takes_message(options.method) {
        return None;
    }
    let parts: Vec<String> = [&options.title, &options.commit_message]
        .into_iter()
        .filter_map(|part| non_blank(part.as_deref()))
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn request_path(pull_request: &CodePullRequestDetail, suffix: &str) -> String {
    format!("/merge_requests/{}{suffix}", pull_request.number)
}

/// Where a line comment sits: the commits of the diff, both paths, and the
/// line on its side (an unchanged one by both numbers).
fn position_body(
    position: &CodeReviewLinePosition,
    pull_request: &CodePullRequestDetail,
) -> Result<Value> {
    if position.line().is_none() {
        return Err(CodeHostError::invalid_argument(
            "a line comment has no line",
        ));
    }
    let (Some(base), Some(head)) = (&pull_request.base_sha, &pull_request.head_sha) else {
        return Err(CodeHostError::invalid_argument(
            "the merge request has no diff yet",
        ));
    };
    let mut body = json!({
        "position_type": "text",
        "base_sha": base,
        "start_sha": pull_request.start_sha.as_ref().unwrap_or(base),
        "head_sha": head,
        "old_path": position.old_path.as_ref().unwrap_or(&position.path),
        "new_path": position.path,
    });
    if let Some(line) = position.old_line {
        body["old_line"] = line.into();
    }
    if let Some(line) = position
        .new_line
        .filter(|_| position.side == CodeReviewLineSide::New)
    {
        body["new_line"] = line.into();
    }
    Ok(body)
}

#[derive(Deserialize)]
struct DraftWire {
    id: i64,
}

#[cfg(test)]
#[path = "review_writes_tests.rs"]
mod tests;
