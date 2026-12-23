//! Deployments to a protected environment that wait for approvals, and the
//! manual jobs behind them.

use reqwest::Method;
use serde::Deserialize;
use serde_json::json;

use super::GitLab;
use crate::providers::codehost::areas::deployments::DeploymentsApi;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::segment;
use crate::providers::codehost::model::non_blank;
use crate::providers::codehost::model::pipelines::{
    CodeDeploymentApprovalStatus, CodeDeploymentDecision,
};
use crate::providers::codehost::model::repository::CodeHostRepository;

/// The newest blocked deployments searched: one that waits now is among them.
const BLOCKED_LOOKUPS: &str = "50";

#[async_trait::async_trait]
impl DeploymentsApi for GitLab {
    async fn approval_status(
        &self,
        repository: &CodeHostRepository,
        deployment_id: &str,
    ) -> Result<CodeDeploymentApprovalStatus> {
        let path = format!("/deployments/{}", segment(deployment_id));
        let url = self.project_url(repository, &path, &[])?;
        let deployment: DeploymentWire = self.http.get_json(url).await?;
        let pending_approvals = deployment.missing_approvals();
        let raw_status = deployment.status.unwrap_or_default();
        let is_blocked = raw_status == "blocked";
        Ok(CodeDeploymentApprovalStatus {
            raw_status,
            pending_approvals,
            is_blocked,
            awaits_approval: is_blocked && pending_approvals > 0,
        })
    }

    async fn submit_approval(
        &self,
        repository: &CodeHostRepository,
        deployment_id: &str,
        decision: CodeDeploymentDecision,
        comment: Option<&str>,
    ) -> Result<()> {
        let status = match decision {
            CodeDeploymentDecision::Approved => "approved",
            CodeDeploymentDecision::Rejected => "rejected",
        };
        let mut body = json!({ "status": status });
        if let Some(comment) = non_blank(comment) {
            body["comment"] = comment.into();
        }
        let path = format!("/deployments/{}/approval", segment(deployment_id));
        match self
            .write(Method::POST, repository, &path, Some(&body))
            .await
        {
            Err(CodeHostError::Rejected { host_message }) => Err(approval_refusal(host_message)),
            other => other.map(|_| ()),
        }
    }

    async fn blocked_deployment(
        &self,
        repository: &CodeHostRepository,
        run_id: Option<&str>,
        job_id: Option<&str>,
    ) -> Result<Option<String>> {
        let query = [
            ("status", "blocked"),
            ("order_by", "created_at"),
            ("sort", "desc"),
            ("per_page", BLOCKED_LOOKUPS),
        ];
        let url = self.project_url(repository, "/deployments", &query)?;
        let blocked: Vec<BlockedWire> = self.http.get_json(url).await?;
        let is_wanted = |deployment: &&BlockedWire| {
            let Some(job) = &deployment.deployable else {
                return false;
            };
            let is = |id: Option<i64>, wanted: &str| id.is_some_and(|id| id.to_string() == wanted);
            match (job_id, run_id) {
                (Some(wanted), _) => is(job.id, wanted),
                (None, Some(wanted)) => is(job.pipeline.as_ref().and_then(|run| run.id), wanted),
                (None, None) => false,
            }
        };
        Ok(blocked
            .iter()
            .find(is_wanted)
            .map(|deployment| deployment.id.to_string()))
    }

    async fn play_job(&self, repository: &CodeHostRepository, job_id: &str) -> Result<()> {
        let path = format!("/jobs/{}/play", segment(job_id));
        self.write(Method::POST, repository, &path, None).await?;
        Ok(())
    }
}

/// What a refused approval means. GitLab only words it: "You cannot approve
/// your own deployment…", "You don't have permission to review this
/// deployment…"; anything else is a deployment that no longer waits.
fn approval_refusal(host_message: Option<String>) -> CodeHostError {
    let text = host_message.as_deref().unwrap_or_default().to_lowercase();
    if text.contains("your own deployment") {
        CodeHostError::SelfApprovalNotAllowed
    } else if text.contains("permission") || text.contains("not allowed") {
        CodeHostError::NotAnApprover
    } else {
        CodeHostError::Rejected { host_message }
    }
}

// MARK: - Wire types

#[derive(Deserialize)]
struct DeploymentWire {
    status: Option<String>,
    pending_approval_count: Option<i64>,
    /// How an older server tells: per rule.
    approval_summary: Option<ApprovalSummaryWire>,
}

#[derive(Deserialize)]
struct ApprovalSummaryWire {
    rules: Option<Vec<ApprovalRuleWire>>,
}

#[derive(Deserialize)]
struct ApprovalRuleWire {
    required_approvals: Option<u32>,
    deployment_approvals: Option<Vec<GivenApprovalWire>>,
}

#[derive(Deserialize)]
struct GivenApprovalWire {
    status: Option<String>,
}

impl DeploymentWire {
    fn missing_approvals(&self) -> u32 {
        if let Some(pending) = self.pending_approval_count {
            return u32::try_from(pending.max(0)).unwrap_or(u32::MAX);
        }
        self.approval_summary
            .iter()
            .flat_map(|summary| summary.rules.iter().flatten())
            .map(ApprovalRuleWire::missing)
            .fold(0, u32::saturating_add)
    }
}

impl ApprovalRuleWire {
    fn missing(&self) -> u32 {
        let given = self
            .deployment_approvals
            .iter()
            .flatten()
            .filter(|approval| approval.status.as_deref() == Some("approved"))
            .count();
        self.required_approvals
            .unwrap_or(0)
            .saturating_sub(crate::providers::codehost::model::count(given))
    }
}

#[derive(Deserialize)]
struct BlockedWire {
    id: i64,
    /// The job that deploys.
    deployable: Option<DeployableWire>,
}

#[derive(Deserialize)]
struct DeployableWire {
    id: Option<i64>,
    pipeline: Option<DeployablePipelineWire>,
}

#[derive(Deserialize)]
struct DeployablePipelineWire {
    id: Option<i64>,
}

#[cfg(test)]
#[path = "deployments_tests.rs"]
mod tests;
