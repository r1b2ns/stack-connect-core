//! Deployments that wait for a person: by environment on GitHub, one by one
//! on GitLab, as an approval of the pipeline on Azure DevOps.

use std::sync::Arc;

use super::unsupported;
use crate::audit::AuditBinding;
use crate::logging::{self, target};
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::kind::CodeHostCapability;
use crate::providers::codehost::model::pipelines::{
    CodeDeploymentApprovalOutcome, CodeDeploymentApprovalRequest, CodeDeploymentApprovalStatus,
    CodeDeploymentDecision, CodePendingDeployment,
};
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

    async fn approval_status(
        &self,
        _repository: &CodeHostRepository,
        _deployment_id: &str,
    ) -> Result<CodeDeploymentApprovalStatus> {
        unsupported(CodeHostCapability::DeploymentApprovals)
    }

    async fn submit_approval(
        &self,
        _repository: &CodeHostRepository,
        _deployment_id: &str,
        _decision: CodeDeploymentDecision,
        _comment: Option<&str>,
    ) -> Result<()> {
        unsupported(CodeHostCapability::DeploymentApprovals)
    }

    /// The blocked deployment of `job_id`; without one, the newest of
    /// `run_id`.
    async fn blocked_deployment(
        &self,
        _repository: &CodeHostRepository,
        _run_id: Option<&str>,
        _job_id: Option<&str>,
    ) -> Result<Option<String>> {
        unsupported(CodeHostCapability::DeploymentApprovals)
    }

    async fn play_job(&self, _repository: &CodeHostRepository, _job_id: &str) -> Result<()> {
        unsupported(CodeHostCapability::DeploymentApprovals)
    }

    async fn decide_pipeline_approval(
        &self,
        _project_id: &str,
        _approval_id: &str,
        _decision: CodeDeploymentDecision,
        _comment: &str,
    ) -> Result<()> {
        unsupported(CodeHostCapability::PipelineApprovals)
    }
}

/// See [`CodeHostDeployments::decide`].
async fn decide(
    api: &dyn DeploymentsApi,
    repository: &CodeHostRepository,
    request: &CodeDeploymentApprovalRequest,
) -> Result<CodeDeploymentApprovalOutcome> {
    use CodeDeploymentApprovalOutcome as Outcome;
    let given = |id: &Option<String>| id.clone().filter(|id| !id.trim().is_empty());
    let (job_id, run_id) = (given(&request.job_id), given(&request.run_id));
    let deployment_id = match given(&request.deployment_id) {
        Some(id) => id,
        None if job_id.is_none() && run_id.is_none() => {
            return Err(CodeHostError::invalid_argument(
                "neither a deployment, a job nor a run is given",
            ));
        }
        None => {
            match api
                .blocked_deployment(repository, run_id.as_deref(), job_id.as_deref())
                .await?
            {
                Some(id) => id,
                None => return Ok(Outcome::ManualJobOnly),
            }
        }
    };

    let is_approval = request.decision == CodeDeploymentDecision::Approved;
    if is_approval {
        let before = api.approval_status(repository, &deployment_id).await?;
        if !before.is_blocked {
            return Ok(Outcome::AlreadyDecided);
        }
        if !before.awaits_approval {
            return Ok(Outcome::ManualJobOnly);
        }
    }
    match api
        .submit_approval(
            repository,
            &deployment_id,
            request.decision,
            request.comment.as_deref(),
        )
        .await
    {
        Err(CodeHostError::Rejected { .. }) => return Ok(Outcome::AlreadyDecided),
        other => other?,
    }
    let Some(job_id) = job_id.filter(|_| is_approval) else {
        return Ok(Outcome::Decided);
    };
    // From here on it is approved: a failure is about its job.
    let started = async {
        let after = api.approval_status(repository, &deployment_id).await?;
        if !after.is_blocked || after.awaits_approval {
            // It went on by itself, or someone else has to approve too.
            return Ok(());
        }
        match api.play_job(repository, &job_id).await {
            // Not a manual job: it starts on its own.
            Err(CodeHostError::Rejected { .. }) => Ok(()),
            other => other,
        }
    };
    Ok(match started.await {
        Ok(()) => Outcome::Decided,
        Err(error) => {
            logging::warn(target::CODE_HOST, || {
                format!("a deployment was approved and its job was not started: {error}")
            });
            Outcome::ApprovedJobNotStarted
        }
    })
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

    /// Whether a deployment waits for approvals.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on GitLab.
    pub async fn approval_status(
        &self,
        repository: CodeHostRepository,
        deployment_id: String,
    ) -> Result<CodeDeploymentApprovalStatus, CodeHostError> {
        self.audit
            .run(
                "code_deployments.approval_status",
                self.api.approval_status(&repository, &deployment_id),
            )
            .await
    }

    /// The id of the deployment a job (or, without one, a run) is blocked by;
    /// `None` when it only waits for someone to start its manual job. Looked
    /// for among the 50 newest blocked ones.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on GitLab.
    pub async fn blocked_deployment(
        &self,
        repository: CodeHostRepository,
        run_id: Option<String>,
        job_id: Option<String>,
    ) -> Result<Option<String>, CodeHostError> {
        self.audit
            .run(
                "code_deployments.blocked_deployment",
                self.api
                    .blocked_deployment(&repository, run_id.as_deref(), job_id.as_deref()),
            )
            .await
    }

    /// Approves or rejects a deployment. An approval is only sent when one is
    /// missing: a deployment that just waits for its manual job is left alone.
    /// Once nothing is missing the job of the request, if any, is started. A
    /// rejection only rejects.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on GitLab,
    /// [`CodeHostError::SelfApprovalNotAllowed`] for a deployment the person
    /// started, [`CodeHostError::NotAnApprover`] and
    /// [`CodeHostError::MissingScope`] when they may not approve,
    /// [`CodeHostError::InvalidArgument`] when nothing names the deployment.
    pub async fn decide(
        &self,
        repository: CodeHostRepository,
        request: CodeDeploymentApprovalRequest,
    ) -> Result<CodeDeploymentApprovalOutcome, CodeHostError> {
        self.audit
            .run(
                "code_deployments.decide",
                decide(self.api.as_ref(), &repository, &request),
            )
            .await
    }

    /// Starts a manual job.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on GitLab,
    /// [`CodeHostError::Rejected`] when the job cannot be started by hand, or
    /// was already.
    pub async fn play_job(
        &self,
        repository: CodeHostRepository,
        job_id: String,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_deployments.play_job",
                self.api.play_job(&repository, &job_id),
            )
            .await
    }

    /// Answers an approval a pipeline waits for. `project_id` and
    /// `approval_id` are those the approval's own event names.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on Azure DevOps,
    /// [`CodeHostError::SelfApprovalNotAllowed`] for a run the person started,
    /// [`CodeHostError::NotAnApprover`] and [`CodeHostError::MissingScope`]
    /// when they may not answer, [`CodeHostError::Rejected`] when it no longer
    /// waits.
    pub async fn decide_pipeline_approval(
        &self,
        project_id: String,
        approval_id: String,
        decision: CodeDeploymentDecision,
        comment: String,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_deployments.decide_pipeline_approval",
                self.api
                    .decide_pipeline_approval(&project_id, &approval_id, decision, &comment),
            )
            .await
    }
}

#[cfg(test)]
#[path = "deployments_tests.rs"]
mod tests;
