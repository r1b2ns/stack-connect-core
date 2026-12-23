//! The approvals a pipeline waits for. Answering one takes Build with Read &
//! execute.

use reqwest::Method;
use serde_json::json;

use super::AzureDevOps;
use crate::providers::codehost::areas::deployments::DeploymentsApi;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::segment;
use crate::providers::codehost::model::pipelines::CodeDeploymentDecision;

#[async_trait::async_trait]
impl DeploymentsApi for AzureDevOps {
    async fn decide_pipeline_approval(
        &self,
        project_id: &str,
        approval_id: &str,
        decision: CodeDeploymentDecision,
        comment: &str,
    ) -> Result<()> {
        let body = json!([{
            "approvalId": approval_id,
            "status": match decision {
                CodeDeploymentDecision::Approved => "approved",
                CodeDeploymentDecision::Rejected => "rejected",
            },
            "comment": comment,
        }]);
        let path = format!("/{}/_apis/pipelines/approvals", segment(project_id));
        let url = self.url(&path, &[])?;
        match self.write(Method::PATCH, url, Some(&body)).await {
            Err(CodeHostError::Rejected { host_message }) => Err(refusal(host_message)),
            other => other.map(|_| ()),
        }
    }
}

/// What a refused answer means. Azure DevOps only words it, in English:
/// anything else than these is an approval that no longer waits.
fn refusal(host_message: Option<String>) -> CodeHostError {
    let text = host_message.as_deref().unwrap_or_default().to_lowercase();
    let says = |phrases: &[&str]| phrases.iter().any(|phrase| text.contains(phrase));
    if says(&["own run", "requested the run", "run they"]) {
        CodeHostError::SelfApprovalNotAllowed
    } else if says(&[
        "not authorized",
        "permission",
        "not an approver",
        "not allowed",
        "does not have",
    ]) {
        CodeHostError::NotAnApprover
    } else {
        CodeHostError::Rejected { host_message }
    }
}

#[cfg(test)]
#[path = "deployments_tests.rs"]
mod tests;
