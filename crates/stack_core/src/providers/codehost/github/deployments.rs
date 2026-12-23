//! Deployment reviews of a run.

use reqwest::Method;
use serde::Deserialize;
use serde_json::json;

use super::GitHub;
use crate::providers::codehost::areas::deployments::DeploymentsApi;
use crate::providers::codehost::error::Result;
use crate::providers::codehost::http::{segment, Refusals};
use crate::providers::codehost::model::pipelines::{CodeDeploymentDecision, CodePendingDeployment};
use crate::providers::codehost::model::repository::CodeHostRepository;

#[async_trait::async_trait]
impl DeploymentsApi for GitHub {
    async fn pending(
        &self,
        repository: &CodeHostRepository,
        run_id: &str,
    ) -> Result<Vec<CodePendingDeployment>> {
        let url = self.repository_url(repository, &path(run_id), &[])?;
        let deployments: Vec<PendingWire> = self.http.get_json(url).await?;
        Ok(deployments
            .into_iter()
            .filter_map(|deployment| {
                let environment = deployment.environment?;
                Some(CodePendingDeployment {
                    environment_id: environment.id?,
                    environment_name: environment.name.unwrap_or_default(),
                    viewer_can_approve: deployment.current_user_can_approve.unwrap_or(false),
                })
            })
            .collect())
    }

    async fn review(
        &self,
        repository: &CodeHostRepository,
        run_id: &str,
        environment_ids: &[i64],
        decision: CodeDeploymentDecision,
        comment: &str,
    ) -> Result<()> {
        let url = self.repository_url(repository, &path(run_id), &[])?;
        let state = match decision {
            CodeDeploymentDecision::Approved => "approved",
            CodeDeploymentDecision::Rejected => "rejected",
        };
        let body = json!({
            "environment_ids": environment_ids,
            "state": state,
            "comment": comment,
        });
        self.http
            .write(Method::POST, url, Some(&body), Refusals::default())
            .await?;
        Ok(())
    }
}

fn path(run_id: &str) -> String {
    format!("/actions/runs/{}/pending_deployments", segment(run_id))
}

#[derive(Deserialize)]
struct PendingWire {
    environment: Option<EnvironmentWire>,
    current_user_can_approve: Option<bool>,
}

#[derive(Deserialize)]
struct EnvironmentWire {
    id: Option<i64>,
    name: Option<String>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::providers::codehost::error::CodeHostError;
    use crate::providers::codehost::github::test_support::{body, repository, Host};

    const PATH: &str = "/repos/octocat/hello/actions/runs/811/pending_deployments";

    #[tokio::test]
    async fn pending_deployments_say_who_can_approve() {
        let host = Host::start().await;
        host.get(PATH)
            .body(
                r#"[{"environment":{"id":7,"name":"production"},"current_user_can_approve":true},
                {"environment":{"id":8}},{"environment":null}]"#,
            )
            .await;
        let pending = host.github().pending(&repository(), "811").await.unwrap();
        assert_eq!(
            pending,
            [
                CodePendingDeployment {
                    environment_id: 7,
                    environment_name: "production".into(),
                    viewer_can_approve: true,
                },
                CodePendingDeployment {
                    environment_id: 8,
                    environment_name: String::new(),
                    viewer_can_approve: false,
                },
            ]
        );
    }

    #[tokio::test]
    async fn a_review_sends_the_environments_and_the_decision() {
        let host = Host::start().await;
        host.post(PATH).body("[]").await;
        let github = host.github();
        for decision in [
            CodeDeploymentDecision::Approved,
            CodeDeploymentDecision::Rejected,
        ] {
            github
                .review(&repository(), "811", &[7, 8], decision, "Ship it")
                .await
                .unwrap();
        }
        let sent = host.requests(PATH).await;
        assert_eq!(
            body(&sent[0]),
            json!({"environment_ids": [7, 8], "state": "approved", "comment": "Ship it"})
        );
        assert_eq!(body(&sent[1])["state"], "rejected");
    }

    #[tokio::test]
    async fn a_deployment_someone_reviewed_is_rejected() {
        let host = Host::start().await;
        host.post(PATH)
            .status(422)
            .body(r#"{"message":"No pending deployment requests to approve or reject"}"#)
            .await;
        let result = host
            .github()
            .review(
                &repository(),
                "811",
                &[7],
                CodeDeploymentDecision::Approved,
                "",
            )
            .await;
        assert_eq!(
            result,
            Err(CodeHostError::Rejected {
                host_message: Some("No pending deployment requests to approve or reject".into())
            })
        );
    }
}
