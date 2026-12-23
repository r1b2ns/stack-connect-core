//! The files of a repository.

use std::sync::Arc;

use crate::audit::AuditBinding;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::model::content::{CodeFileContent, CodeReadme, CodeTreeEntry};
use crate::providers::codehost::model::history::CodeRef;
use crate::providers::codehost::model::repository::CodeHostRepository;

#[async_trait::async_trait]
pub(crate) trait ContentsApi: Send + Sync {
    async fn directory(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &CodeRef,
    ) -> Result<Vec<CodeTreeEntry>>;

    async fn file(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &CodeRef,
    ) -> Result<CodeFileContent>;

    async fn file_bytes(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &CodeRef,
    ) -> Result<Vec<u8>>;

    async fn readme(
        &self,
        repository: &CodeHostRepository,
        reference: Option<&CodeRef>,
    ) -> Result<Option<CodeReadme>>;
}

/// The files of a repository at a branch or a tag. Reached via
/// [`crate::CodeHostProvider::contents`].
#[derive(uniffi::Object)]
pub struct CodeHostContents {
    api: Arc<dyn ContentsApi>,
    audit: AuditBinding,
}

impl CodeHostContents {
    pub(crate) fn new(api: Arc<dyn ContentsApi>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { api, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CodeHostContents {
    /// What the directory at `path` holds (the root when blank): directories
    /// first, then by name.
    pub async fn directory(
        &self,
        repository: CodeHostRepository,
        path: String,
        reference: CodeRef,
    ) -> Result<Vec<CodeTreeEntry>, CodeHostError> {
        self.audit
            .run(
                "code_contents.directory",
                self.api.directory(&repository, &path, &reference),
            )
            .await
    }

    /// The file at `path` as something to show: its text, or why there is
    /// none (binary, or over 512 KB).
    pub async fn file(
        &self,
        repository: CodeHostRepository,
        path: String,
        reference: CodeRef,
    ) -> Result<CodeFileContent, CodeHostError> {
        self.audit
            .run(
                "code_contents.file",
                self.api.file(&repository, &path, &reference),
            )
            .await
    }

    /// The bytes of the file at `path`, e.g. an image of a README. GitHub
    /// gives up to 1 MB.
    pub async fn file_bytes(
        &self,
        repository: CodeHostRepository,
        path: String,
        reference: CodeRef,
    ) -> Result<Vec<u8>, CodeHostError> {
        self.audit
            .run(
                "code_contents.file_bytes",
                self.api.file_bytes(&repository, &path, &reference),
            )
            .await
    }

    /// The README at `reference` (the default branch without one); `None`
    /// when there is none.
    pub async fn readme(
        &self,
        repository: CodeHostRepository,
        reference: Option<CodeRef>,
    ) -> Result<Option<CodeReadme>, CodeHostError> {
        self.audit
            .run(
                "code_contents.readme",
                self.api.readme(&repository, reference.as_ref()),
            )
            .await
    }
}
