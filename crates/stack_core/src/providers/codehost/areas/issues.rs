//! Issues (work items on Azure DevOps): lists, one in detail, writing them.

use std::sync::Arc;

use crate::audit::AuditBinding;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::model::issues::{
    CodeIssue, CodeIssueComment, CodeIssueDraft, CodeIssueEdit, CodeIssueFilter, CodeIssuePage,
    CodeLabel,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::CodeHostUser;

#[async_trait::async_trait]
pub(crate) trait IssuesApi: Send + Sync {
    async fn issues(
        &self,
        repository: &CodeHostRepository,
        filter: CodeIssueFilter,
        viewer: Option<&CodeHostUser>,
        cursor: Option<&str>,
    ) -> Result<CodeIssuePage>;

    async fn issue(&self, repository: &CodeHostRepository, number: i64) -> Result<CodeIssue>;

    async fn issue_comments(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> Result<Vec<CodeIssueComment>>;

    async fn create_issue(
        &self,
        repository: &CodeHostRepository,
        draft: &CodeIssueDraft,
    ) -> Result<CodeIssue>;

    async fn edit_issue(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        edit: &CodeIssueEdit,
    ) -> Result<CodeIssue>;

    async fn add_issue_comment(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        body: &str,
    ) -> Result<CodeIssueComment>;

    async fn issue_labels(&self, repository: &CodeHostRepository) -> Result<Vec<CodeLabel>>;
}

/// The issues of a repository. Reached via
/// [`crate::CodeHostProvider::issues`]. On Azure DevOps they are the work items
/// of its project, at most the 200 last changed, with their text as plain
/// text.
#[derive(uniffi::Object)]
pub struct CodeHostIssues {
    api: Arc<dyn IssuesApi>,
    audit: AuditBinding,
}

impl CodeHostIssues {
    pub(crate) fn new(api: Arc<dyn IssuesApi>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { api, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CodeHostIssues {
    /// The issues that match `filter`, latest update first, up to 30 per page:
    /// GitHub counts pull requests as issues, and they are left out. The
    /// filters each host has are in [`crate::code_issue_filters`]. Those about
    /// the viewer are empty without one.
    pub async fn list(
        &self,
        repository: CodeHostRepository,
        filter: CodeIssueFilter,
        viewer: Option<CodeHostUser>,
        cursor: Option<String>,
    ) -> Result<CodeIssuePage, CodeHostError> {
        self.audit
            .run(
                "code_issues.list",
                self.api
                    .issues(&repository, filter, viewer.as_ref(), cursor.as_deref()),
            )
            .await
    }

    /// One issue with its sub-issues (at most 50).
    ///
    /// # Errors
    /// [`CodeHostError::NotFound`] when the number is a pull request's.
    pub async fn detail(
        &self,
        repository: CodeHostRepository,
        number: i64,
    ) -> Result<CodeIssue, CodeHostError> {
        self.audit
            .run("code_issues.detail", self.api.issue(&repository, number))
            .await
    }

    /// Its comments, oldest first, at most 300.
    pub async fn comments(
        &self,
        repository: CodeHostRepository,
        number: i64,
    ) -> Result<Vec<CodeIssueComment>, CodeHostError> {
        self.audit
            .run(
                "code_issues.comments",
                self.api.issue_comments(&repository, number),
            )
            .await
    }

    /// Creates an issue. GitHub leaves out, without saying so, the labels and
    /// assignees the user may not set.
    ///
    /// # Errors
    /// [`CodeHostError::MissingScope`] for a token that only reads,
    /// [`CodeHostError::Rejected`] when the host refuses it.
    pub async fn create(
        &self,
        repository: CodeHostRepository,
        draft: CodeIssueDraft,
    ) -> Result<CodeIssue, CodeHostError> {
        self.audit
            .run(
                "code_issues.create",
                self.api.create_issue(&repository, &draft),
            )
            .await
    }

    /// Changes what `edit` sets and leaves the rest: also closes and reopens.
    ///
    /// # Errors
    /// As [`Self::create`].
    pub async fn edit(
        &self,
        repository: CodeHostRepository,
        number: i64,
        edit: CodeIssueEdit,
    ) -> Result<CodeIssue, CodeHostError> {
        self.audit
            .run(
                "code_issues.edit",
                self.api.edit_issue(&repository, number, &edit),
            )
            .await
    }

    /// Comments on an issue.
    ///
    /// # Errors
    /// As [`Self::create`].
    pub async fn add_comment(
        &self,
        repository: CodeHostRepository,
        number: i64,
        body: String,
    ) -> Result<CodeIssueComment, CodeHostError> {
        self.audit
            .run(
                "code_issues.add_comment",
                self.api.add_issue_comment(&repository, number, &body),
            )
            .await
    }

    /// The labels an issue can take, at most 100. None on Azure DevOps, whose
    /// tags are free text.
    pub async fn labels(
        &self,
        repository: CodeHostRepository,
    ) -> Result<Vec<CodeLabel>, CodeHostError> {
        self.audit
            .run("code_issues.labels", self.api.issue_labels(&repository))
            .await
    }
}
