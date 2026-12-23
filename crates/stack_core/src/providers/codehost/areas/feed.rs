//! What happens around the account: the activity feed, the inbox, and what
//! happened in one repository.

use std::sync::Arc;

use super::unsupported;
use crate::audit::AuditBinding;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::kind::CodeHostCapability;
use crate::providers::codehost::model::feed::{
    CodeActivityEvent, CodeFeedEvent, CodeInboxFilter, CodeInboxItem,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::CodeHostUser;

#[async_trait::async_trait]
pub(crate) trait FeedApi: Send + Sync {
    async fn activity(
        &self,
        _viewer: &CodeHostUser,
        _repositories: &[CodeHostRepository],
    ) -> Result<Vec<CodeFeedEvent>> {
        unsupported(CodeHostCapability::ActivityFeed)
    }

    async fn repository_activity(
        &self,
        repository: &CodeHostRepository,
        since_ms: i64,
    ) -> Result<Vec<CodeActivityEvent>>;

    async fn inbox(
        &self,
        filter: CodeInboxFilter,
        viewer: Option<&CodeHostUser>,
        repositories: &[CodeHostRepository],
    ) -> Result<Vec<CodeInboxItem>>;

    async fn mark_read(&self, _item: &CodeInboxItem) -> Result<()> {
        unsupported(CodeHostCapability::InboxReadState)
    }

    async fn mark_all_read(&self) -> Result<()> {
        unsupported(CodeHostCapability::InboxReadState)
    }

    async fn mute(&self, _item: &CodeInboxItem) -> Result<()> {
        unsupported(CodeHostCapability::InboxMuting)
    }
}

/// The feed and the inbox of an account. Reached via
/// [`crate::CodeHostProvider::feed`].
///
/// GitHub asks clients to poll these politely: a call before its interval has
/// passed (a minute, as a rule) answers what the last one did, without a
/// request. That memory lives in the provider: keep it.
#[derive(uniffi::Object)]
pub struct CodeHostFeed {
    api: Arc<dyn FeedApi>,
    audit: AuditBinding,
}

impl CodeHostFeed {
    pub(crate) fn new(api: Arc<dyn FeedApi>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { api, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CodeHostFeed {
    /// What the people and repositories the viewer follows did, newest first,
    /// at most 100. GitLab has no such feed and reads the events of
    /// `repositories`.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] on Azure DevOps.
    pub async fn activity(
        &self,
        viewer: CodeHostUser,
        repositories: Vec<CodeHostRepository>,
    ) -> Result<Vec<CodeFeedEvent>, CodeHostError> {
        self.audit
            .run(
                "code_feed.activity",
                self.api.activity(&viewer, &repositories),
            )
            .await
    }

    /// What happened in a repository since `since_ms`, newest first.
    pub async fn repository_activity(
        &self,
        repository: CodeHostRepository,
        since_ms: i64,
    ) -> Result<Vec<CodeActivityEvent>, CodeHostError> {
        self.audit
            .run(
                "code_feed.repository_activity",
                self.api.repository_activity(&repository, since_ms),
            )
            .await
    }

    /// The notifications (to-dos on GitLab, what waits for the viewer on Azure
    /// DevOps), latest first, at most 50. Azure DevOps has no inbox: this is
    /// put together from the projects of the first `repositories` (10 at most),
    /// up to five calls each.
    ///
    /// # Errors
    /// [`CodeHostError::MissingScope`] on GitHub for a fine-grained token:
    /// only a classic one with `notifications` reads them.
    pub async fn inbox(
        &self,
        filter: CodeInboxFilter,
        viewer: Option<CodeHostUser>,
        repositories: Vec<CodeHostRepository>,
    ) -> Result<Vec<CodeInboxItem>, CodeHostError> {
        self.audit
            .run(
                "code_feed.inbox",
                self.api.inbox(filter, viewer.as_ref(), &repositories),
            )
            .await
    }

    /// Marks an item read (done, on GitLab).
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] on Azure DevOps.
    pub async fn mark_read(&self, item: CodeInboxItem) -> Result<(), CodeHostError> {
        self.audit
            .run("code_feed.mark_read", self.api.mark_read(&item))
            .await
    }

    /// Marks everything read.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] on Azure DevOps.
    pub async fn mark_all_read(&self) -> Result<(), CodeHostError> {
        self.audit
            .run("code_feed.mark_all_read", self.api.mark_all_read())
            .await
    }

    /// Stops notifications about what an item is about.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on GitHub.
    pub async fn mute(&self, item: CodeInboxItem) -> Result<(), CodeHostError> {
        self.audit.run("code_feed.mute", self.api.mute(&item)).await
    }
}
