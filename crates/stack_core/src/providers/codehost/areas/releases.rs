//! Releases: reading and creating them.

use std::sync::Arc;

use super::unsupported;
use crate::audit::AuditBinding;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::kind::CodeHostCapability;
use crate::providers::codehost::model::releases::{
    CodeRelease, CodeReleaseDraft, CodeReleaseNotesRequest, CodeReleasePage,
};
use crate::providers::codehost::model::repository::CodeHostRepository;

#[async_trait::async_trait]
pub(crate) trait ReleasesApi: Send + Sync {
    async fn releases(
        &self,
        _repository: &CodeHostRepository,
        _cursor: Option<&str>,
    ) -> Result<CodeReleasePage> {
        unsupported(CodeHostCapability::Releases)
    }

    async fn release_by_tag(
        &self,
        _repository: &CodeHostRepository,
        _tag: &str,
    ) -> Result<Option<CodeRelease>> {
        unsupported(CodeHostCapability::Releases)
    }

    async fn release_by_id(
        &self,
        _repository: &CodeHostRepository,
        _id: &str,
    ) -> Result<Option<CodeRelease>> {
        unsupported(CodeHostCapability::ReleaseLookupById)
    }

    async fn create_release(
        &self,
        _repository: &CodeHostRepository,
        _draft: &CodeReleaseDraft,
    ) -> Result<CodeRelease> {
        unsupported(CodeHostCapability::ReleaseCreation)
    }

    async fn release_notes(
        &self,
        _repository: &CodeHostRepository,
        _request: &CodeReleaseNotesRequest,
    ) -> Result<String> {
        unsupported(CodeHostCapability::ReleaseCreation)
    }

    /// GitLab's; a host whose releases have none lists none.
    async fn release_milestones(&self, _repository: &CodeHostRepository) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
}

/// The releases of a repository. Reached via
/// [`crate::CodeHostProvider::releases`]. Azure DevOps has none: every call
/// is [`CodeHostError::Unsupported`] there.
#[derive(uniffi::Object)]
pub struct CodeHostReleases {
    api: Arc<dyn ReleasesApi>,
    audit: AuditBinding,
}

impl CodeHostReleases {
    pub(crate) fn new(api: Arc<dyn ReleasesApi>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { api, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CodeHostReleases {
    /// The releases, newest first, 30 per page. The latest one is only marked
    /// on the first page.
    pub async fn list(
        &self,
        repository: CodeHostRepository,
        cursor: Option<String>,
    ) -> Result<CodeReleasePage, CodeHostError> {
        self.audit
            .run(
                "code_releases.list",
                self.api.releases(&repository, cursor.as_deref()),
            )
            .await
    }

    /// The release of a tag; `None` when it has none.
    pub async fn by_tag(
        &self,
        repository: CodeHostRepository,
        tag: String,
    ) -> Result<Option<CodeRelease>, CodeHostError> {
        self.audit
            .run(
                "code_releases.by_tag",
                self.api.release_by_tag(&repository, &tag),
            )
            .await
    }

    /// A release by its id, which is all a GitHub notification has; `None`
    /// when it is gone.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on GitHub.
    pub async fn by_id(
        &self,
        repository: CodeHostRepository,
        id: String,
    ) -> Result<Option<CodeRelease>, CodeHostError> {
        self.audit
            .run(
                "code_releases.by_id",
                self.api.release_by_id(&repository, &id),
            )
            .await
    }

    /// Creates a release, and its tag when the draft names where to put a new
    /// one (GitHub creates it once the release is published: not for a draft).
    ///
    /// # Errors
    /// [`CodeHostError::AlreadyExists`] for a tag that has one,
    /// [`CodeHostError::BlockedByRule`] when a rule protects the tag.
    pub async fn create(
        &self,
        repository: CodeHostRepository,
        draft: CodeReleaseDraft,
    ) -> Result<CodeRelease, CodeHostError> {
        self.audit
            .run(
                "code_releases.create",
                self.api.create_release(&repository, &draft),
            )
            .await
    }

    /// Notes for a release as the host writes them (GitHub: the merged pull
    /// requests and the new contributors), in Markdown. For notes made from
    /// commits, see [`crate::code_release_notes`].
    pub async fn generate_notes(
        &self,
        repository: CodeHostRepository,
        request: CodeReleaseNotesRequest,
    ) -> Result<String, CodeHostError> {
        self.audit
            .run(
                "code_releases.generate_notes",
                self.api.release_notes(&repository, &request),
            )
            .await
    }

    /// The milestones a release can be tied to: GitLab's. None on GitHub.
    pub async fn milestones(
        &self,
        repository: CodeHostRepository,
    ) -> Result<Vec<String>, CodeHostError> {
        self.audit
            .run(
                "code_releases.milestones",
                self.api.release_milestones(&repository),
            )
            .await
    }
}
