//! Deployments that wait for a person.

use std::sync::Arc;

use super::unsupported;
use crate::audit::AuditBinding;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::kind::CodeHostCapability;
use crate::providers::codehost::model::pipelines::{CodeDeploymentDecision, CodePendingDeployment};
use crate::providers::codehost::model::repository::CodeHostRepository;

#[async_trait::async_trait]
pub(crate) trait DeploymentsApi: Send + Sync {
    async fn pending(
        &self,
        _repository: &CodeHostRepository,
        _run_id: &str,
    ) -> Result<Vec<CodePendingDeployment>> {
        unsupported(CodeHostCapability::DeploymentReviews)
    }

    async fn review(
        &self,
        _repository: &CodeHostRepository,
        _run_id: &str,
        _environment_ids: &[i64],
        _decision: CodeDeploymentDecision,
        _comment: &str,
    ) -> Result<()> {
        unsupported(CodeHostCapability::DeploymentReviews)
    }
}

/// The deployments waiting for an approval. Reached via
/// [`crate::CodeHostProvider::deployments`].
#[derive(uniffi::Object)]
pub struct CodeHostDeployments {
    api: Arc<dyn DeploymentsApi>,
    audit: AuditBinding,
}

impl CodeHostDeployments {
    pub(crate) fn new(api: Arc<dyn DeploymentsApi>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { api, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CodeHostDeployments {
    /// The environments a run waits for, and whether the token's user can
    /// approve each.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on GitHub.
    pub async fn pending(
        &self,
        repository: CodeHostRepository,
        run_id: String,
    ) -> Result<Vec<CodePendingDeployment>, CodeHostError> {
        self.audit
            .run(
                "code_deployments.pending",
                self.api.pending(&repository, &run_id),
            )
            .await
    }

    /// Approves or rejects the deployments of a run to `environment_ids`.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on GitHub,
    /// [`CodeHostError::Rejected`] when someone already did.
    pub async fn review(
        &self,
        repository: CodeHostRepository,
        run_id: String,
        environment_ids: Vec<i64>,
        decision: CodeDeploymentDecision,
        comment: String,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_deployments.review",
                self.api
                    .review(&repository, &run_id, &environment_ids, decision, &comment),
            )
            .await
    }
}
