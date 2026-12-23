//! Pull requests (merge requests on GitLab): lists, one in detail, its
//! conversation, reviewing and merging.

use std::sync::Arc;

use crate::audit::AuditBinding;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::model::history::{CodeDiff, CodeFileChange, CodeFileChangePage};
use crate::providers::codehost::model::pipelines::CodePipelineRun;
use crate::providers::codehost::model::pull_requests::{
    CodeComment, CodeMergeOptions, CodePullRequest, CodePullRequestCount, CodePullRequestDetail,
    CodeReviewComment, CodeReviewLinePosition, CodeReviewSubmission, CodeReviewSubmissionVerdict,
    CodeReviewSummary, CodeReviewThread, CodeReviewer,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::CodeHostUser;

#[async_trait::async_trait]
pub(crate) trait PullRequestsApi: Send + Sync {
    async fn open(&self, repository: &CodeHostRepository) -> Result<Vec<CodePullRequest>>;

    async fn open_count(&self, repository: &CodeHostRepository) -> Result<CodePullRequestCount>;

    async fn recently_closed(
        &self,
        repository: &CodeHostRepository,
    ) -> Result<Vec<CodePullRequest>>;

    async fn detail(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        viewer: Option<&CodeHostUser>,
    ) -> Result<CodePullRequestDetail>;

    async fn changed_files(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        cursor: Option<&str>,
    ) -> Result<CodeFileChangePage>;

    async fn file_diff(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        file: &CodeFileChange,
    ) -> Result<CodeDiff>;

    async fn reviewers(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        viewer: Option<&CodeHostUser>,
    ) -> Result<Vec<CodeReviewer>>;

    async fn conversation(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        viewer: Option<&CodeHostUser>,
    ) -> Result<Vec<CodeReviewThread>>;

    async fn checks(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
    ) -> Result<Vec<CodePipelineRun>>;

    async fn review_summaries(
        &self,
        repository: &CodeHostRepository,
        pull_requests: &[CodePullRequest],
        viewer: Option<&CodeHostUser>,
    ) -> Result<Vec<CodeReviewSummary>>;

    async fn comments_since(
        &self,
        repository: &CodeHostRepository,
        since_ms: i64,
        pull_requests: &[CodePullRequest],
    ) -> Result<Vec<CodeComment>>;

    async fn submit_review(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        submission: &CodeReviewSubmission,
    ) -> Result<()>;

    async fn add_line_comment(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        position: &CodeReviewLinePosition,
        body: &str,
    ) -> Result<CodeReviewThread>;

    async fn reply(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        thread: &CodeReviewThread,
        body: &str,
    ) -> Result<CodeReviewComment>;

    async fn add_comment(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        body: &str,
    ) -> Result<CodeReviewComment>;

    async fn merge(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        options: &CodeMergeOptions,
    ) -> Result<()>;
}

/// No host lets the author approve or reject their own pull request; checked
/// before asking, since each words the refusal differently.
fn check_author(
    pull_request: &CodePullRequestDetail,
    submission: &CodeReviewSubmission,
) -> Result<()> {
    if pull_request.is_viewer_author && submission.verdict != CodeReviewSubmissionVerdict::Comment {
        return Err(CodeHostError::OwnPullRequest);
    }
    Ok(())
}

/// The pull requests of a repository. Reached via
/// [`crate::CodeHostProvider::pull_requests`].
///
/// `viewer` is the account's user (see
/// [`crate::CodeHostProvider::current_user`]): keep it and pass it, or the
/// core reads it again on each call.
#[derive(uniffi::Object)]
pub struct CodeHostPullRequests {
    api: Arc<dyn PullRequestsApi>,
    audit: AuditBinding,
}

impl CodeHostPullRequests {
    pub(crate) fn new(api: Arc<dyn PullRequestsApi>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { api, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CodeHostPullRequests {
    /// The open ones, drafts included, newest first.
    pub async fn open(
        &self,
        repository: CodeHostRepository,
    ) -> Result<Vec<CodePullRequest>, CodeHostError> {
        self.audit
            .run("code_pull_requests.open", self.api.open(&repository))
            .await
    }

    /// How many are open, with one request: past 100 it is a lower bound.
    pub async fn open_count(
        &self,
        repository: CodeHostRepository,
    ) -> Result<CodePullRequestCount, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.open_count",
                self.api.open_count(&repository),
            )
            .await
    }

    /// The last 30 merged or closed, latest first.
    pub async fn recently_closed(
        &self,
        repository: CodeHostRepository,
    ) -> Result<Vec<CodePullRequest>, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.recently_closed",
                self.api.recently_closed(&repository),
            )
            .await
    }

    /// One pull request: its text, whether and how it can be merged, and why
    /// not.
    pub async fn detail(
        &self,
        repository: CodeHostRepository,
        number: i64,
        viewer: Option<CodeHostUser>,
    ) -> Result<CodePullRequestDetail, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.detail",
                self.api.detail(&repository, number, viewer.as_ref()),
            )
            .await
    }

    /// The files it changes, 100 per page.
    pub async fn changed_files(
        &self,
        repository: CodeHostRepository,
        pull_request: CodePullRequestDetail,
        cursor: Option<String>,
    ) -> Result<CodeFileChangePage, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.changed_files",
                self.api
                    .changed_files(&repository, &pull_request, cursor.as_deref()),
            )
            .await
    }

    /// The diff of one of its files. GitHub and GitLab sent it with the list:
    /// no request. On Azure DevOps it is worked out from both versions of the
    /// file.
    pub async fn file_diff(
        &self,
        repository: CodeHostRepository,
        pull_request: CodePullRequestDetail,
        file: CodeFileChange,
    ) -> Result<CodeDiff, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.file_diff",
                self.api.file_diff(&repository, &pull_request, &file),
            )
            .await
    }

    /// Who was asked to review and who did, with the latest verdict of each,
    /// the viewer first.
    pub async fn reviewers(
        &self,
        repository: CodeHostRepository,
        pull_request: CodePullRequestDetail,
        viewer: Option<CodeHostUser>,
    ) -> Result<Vec<CodeReviewer>, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.reviewers",
                self.api
                    .reviewers(&repository, &pull_request, viewer.as_ref()),
            )
            .await
    }

    /// The conversation: comments, review summaries and the threads on lines,
    /// oldest first. At most 500 of each.
    pub async fn conversation(
        &self,
        repository: CodeHostRepository,
        pull_request: CodePullRequestDetail,
        viewer: Option<CodeHostUser>,
    ) -> Result<Vec<CodeReviewThread>, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.conversation",
                self.api
                    .conversation(&repository, &pull_request, viewer.as_ref()),
            )
            .await
    }

    /// The CI of its last commit: the latest run of each workflow.
    pub async fn checks(
        &self,
        repository: CodeHostRepository,
        pull_request: CodePullRequestDetail,
    ) -> Result<Vec<CodePipelineRun>, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.checks",
                self.api.checks(&repository, &pull_request),
            )
            .await
    }

    /// The reviews of the first 10 of a list, for its rows. One that cannot be
    /// read is left out.
    pub async fn review_summaries(
        &self,
        repository: CodeHostRepository,
        pull_requests: Vec<CodePullRequest>,
        viewer: Option<CodeHostUser>,
    ) -> Result<Vec<CodeReviewSummary>, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.review_summaries",
                self.api
                    .review_summaries(&repository, &pull_requests, viewer.as_ref()),
            )
            .await
    }

    /// The comments written since `since_ms` on any pull request of the
    /// repository, newest first. `pull_requests` are those already known: they
    /// help tell a pull request from an issue.
    pub async fn comments_since(
        &self,
        repository: CodeHostRepository,
        since_ms: i64,
        pull_requests: Vec<CodePullRequest>,
    ) -> Result<Vec<CodeComment>, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.comments_since",
                self.api
                    .comments_since(&repository, since_ms, &pull_requests),
            )
            .await
    }

    /// Sends a review: the verdict, the summary and every line comment at
    /// once. On GitLab the drafts the person left on the merge request's page
    /// are published with them, and asking for changes is a comment: its API
    /// has no such verdict. On Azure DevOps a review is sent piece by piece,
    /// its vote last: after an error, read the conversation before trying
    /// again.
    ///
    /// # Errors
    /// [`CodeHostError::OwnPullRequest`] for a verdict on one's own;
    /// [`CodeHostError::InvalidArgument`] when a comment has no line, before
    /// anything is sent; [`CodeHostError::Rejected`] when the host refuses it.
    pub async fn submit_review(
        &self,
        repository: CodeHostRepository,
        pull_request: CodePullRequestDetail,
        submission: CodeReviewSubmission,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run("code_pull_requests.submit_review", async {
                check_author(&pull_request, &submission)?;
                self.api
                    .submit_review(&repository, &pull_request, &submission)
                    .await
            })
            .await
    }

    /// Comments on a line right away, outside of a review.
    ///
    /// # Errors
    /// As [`Self::submit_review`].
    pub async fn add_line_comment(
        &self,
        repository: CodeHostRepository,
        pull_request: CodePullRequestDetail,
        position: CodeReviewLinePosition,
        body: String,
    ) -> Result<CodeReviewThread, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.add_line_comment",
                self.api
                    .add_line_comment(&repository, &pull_request, &position, &body),
            )
            .await
    }

    /// Answers a thread. One that takes no replies (see
    /// [`CodeReviewThread::can_reply`]) gets a comment on the pull request.
    pub async fn reply(
        &self,
        repository: CodeHostRepository,
        pull_request: CodePullRequestDetail,
        thread: CodeReviewThread,
        body: String,
    ) -> Result<CodeReviewComment, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.reply",
                self.api.reply(&repository, &pull_request, &thread, &body),
            )
            .await
    }

    /// Comments on the pull request itself.
    pub async fn add_comment(
        &self,
        repository: CodeHostRepository,
        pull_request: CodePullRequestDetail,
        body: String,
    ) -> Result<CodeReviewComment, CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.add_comment",
                self.api.add_comment(&repository, &pull_request, &body),
            )
            .await
    }

    /// Merges it. With `bypass_rules` the branch rules are not waited for:
    /// offer it only when [`crate::code_merge_bypass_is_offered`] says so.
    /// The source branch is deleted when asked, best effort: the merge stands
    /// either way. Azure DevOps wants a `bypass_reason`, and is looked at for
    /// up to 9 seconds: it merges after answering.
    ///
    /// # Errors
    /// [`CodeHostError::HeadChanged`] when the branch has commits the person
    /// did not see; [`CodeHostError::MergeStillProcessing`] and
    /// [`CodeHostError::MergeQueued`] when the host took it and has not merged
    /// yet; [`CodeHostError::BypassUnsupported`] on a server that cannot;
    /// [`CodeHostError::Rejected`] when it refuses.
    pub async fn merge(
        &self,
        repository: CodeHostRepository,
        pull_request: CodePullRequestDetail,
        options: CodeMergeOptions,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_pull_requests.merge",
                self.api.merge(&repository, &pull_request, &options),
            )
            .await
    }
}
