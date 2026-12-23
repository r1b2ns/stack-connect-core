//! Branches, tags, commits and what a push brought.

use std::sync::Arc;

use crate::audit::AuditBinding;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::logic::tags;
use crate::providers::codehost::model::history::{
    CodeBranch, CodeCommit, CodeCommitDetail, CodeCommitPage, CodeDiff, CodeFileChange,
    CodePushDetail, CodePushReference, CodeRef, CodeTag, CodeTagDraft,
};
use crate::providers::codehost::model::non_blank;
use crate::providers::codehost::model::repository::CodeHostRepository;

#[async_trait::async_trait]
pub(crate) trait HistoryApi: Send + Sync {
    async fn branches(&self, repository: &CodeHostRepository) -> Result<Vec<CodeBranch>>;

    async fn tags(
        &self,
        repository: &CodeHostRepository,
        with_details: bool,
    ) -> Result<Vec<CodeTag>>;

    async fn commits(
        &self,
        repository: &CodeHostRepository,
        reference: &CodeRef,
        cursor: Option<&str>,
    ) -> Result<CodeCommitPage>;

    async fn commits_between(
        &self,
        repository: &CodeHostRepository,
        since_tag: Option<&str>,
        until_tag: Option<&str>,
    ) -> Result<Vec<CodeCommit>>;

    async fn commit(&self, repository: &CodeHostRepository, sha: &str) -> Result<CodeCommitDetail>;

    async fn commit_file_diff(
        &self,
        repository: &CodeHostRepository,
        commit: &CodeCommitDetail,
        file: &CodeFileChange,
    ) -> Result<CodeDiff>;

    async fn push_detail(
        &self,
        repository: &CodeHostRepository,
        reference: &CodePushReference,
    ) -> Result<CodePushDetail>;

    async fn create_tag(
        &self,
        repository: &CodeHostRepository,
        draft: &CodeTagDraft,
    ) -> Result<CodeTag>;
}

/// The branches, tags and commits of a repository. Reached via
/// [`crate::CodeHostProvider::history`].
#[derive(uniffi::Object)]
pub struct CodeHostHistory {
    api: Arc<dyn HistoryApi>,
    audit: AuditBinding,
}

impl CodeHostHistory {
    pub(crate) fn new(api: Arc<dyn HistoryApi>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { api, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CodeHostHistory {
    /// The branches: the default one first, then by last commit. At most 500;
    /// GitHub gives the last commit of the first 20 only (the default, the
    /// protected, then the rest).
    pub async fn branches(
        &self,
        repository: CodeHostRepository,
    ) -> Result<Vec<CodeBranch>, CodeHostError> {
        self.audit
            .run("code_history.branches", self.api.branches(&repository))
            .await
    }

    /// The tags: newest first, those without a date by version. At most 300.
    /// `with_details` reads the commit of the first 20 and which have a
    /// release; without it this is one listing (a single request on GitHub for
    /// up to 100 tags).
    pub async fn tags(
        &self,
        repository: CodeHostRepository,
        with_details: bool,
    ) -> Result<Vec<CodeTag>, CodeHostError> {
        self.audit
            .run(
                "code_history.tags",
                self.api.tags(&repository, with_details),
            )
            .await
    }

    /// The commits of a branch or a tag, newest first, 30 per page.
    pub async fn commits(
        &self,
        repository: CodeHostRepository,
        reference: CodeRef,
        cursor: Option<String>,
    ) -> Result<CodeCommitPage, CodeHostError> {
        self.audit
            .run(
                "code_history.commits",
                self.api.commits(&repository, &reference, cursor.as_deref()),
            )
            .await
    }

    /// The commits after `since_tag` up to `until_tag` (the default branch
    /// without one), newest first. Without `since_tag`, the last 30.
    pub async fn commits_between(
        &self,
        repository: CodeHostRepository,
        since_tag: Option<String>,
        until_tag: Option<String>,
    ) -> Result<Vec<CodeCommit>, CodeHostError> {
        self.audit
            .run(
                "code_history.commits_between",
                self.api
                    .commits_between(&repository, since_tag.as_deref(), until_tag.as_deref()),
            )
            .await
    }

    /// A commit and the files it changed.
    pub async fn commit(
        &self,
        repository: CodeHostRepository,
        sha: String,
    ) -> Result<CodeCommitDetail, CodeHostError> {
        self.audit
            .run("code_history.commit", self.api.commit(&repository, &sha))
            .await
    }

    /// The diff of one file of `commit`. GitHub and GitLab sent it with the
    /// commit: no request. On Azure DevOps it is worked out from both versions
    /// of the file.
    pub async fn commit_file_diff(
        &self,
        repository: CodeHostRepository,
        commit: CodeCommitDetail,
        file: CodeFileChange,
    ) -> Result<CodeDiff, CodeHostError> {
        self.audit
            .run(
                "code_history.commit_file_diff",
                self.api.commit_file_diff(&repository, &commit, &file),
            )
            .await
    }

    /// The commits of a push, newest first, at most 100.
    ///
    /// # Errors
    /// [`CodeHostError::NotFound`] when the reference does not name its head.
    pub async fn push_detail(
        &self,
        repository: CodeHostRepository,
        reference: CodePushReference,
    ) -> Result<CodePushDetail, CodeHostError> {
        self.audit
            .run(
                "code_history.push_detail",
                self.api.push_detail(&repository, &reference),
            )
            .await
    }

    /// Creates a tag on a commit: annotated when the draft has a message,
    /// lightweight otherwise. Check the name first with
    /// [`crate::code_tag_name_issue`].
    ///
    /// # Errors
    /// [`CodeHostError::AlreadyExists`] for a taken name,
    /// [`CodeHostError::BlockedByRule`] when a rule of the repository protects
    /// it, [`CodeHostError::InvalidArgument`] for one git does not take.
    pub async fn create_tag(
        &self,
        repository: CodeHostRepository,
        draft: CodeTagDraft,
    ) -> Result<CodeTag, CodeHostError> {
        if !tags::is_valid(&draft.name) {
            return Err(CodeHostError::invalid_argument(
                "git does not take this tag name",
            ));
        }
        let draft = CodeTagDraft {
            message: non_blank(draft.message.as_deref()),
            ..draft
        };
        self.audit
            .run(
                "code_history.create_tag",
                self.api.create_tag(&repository, &draft),
            )
            .await
    }
}
