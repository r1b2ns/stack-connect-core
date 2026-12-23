use super::*;
use crate::providers::codehost::azure::test_support::*;

fn approvals() -> String {
    format!("/northwind/{PROJECT_ID}/_apis/pipelines/approvals")
}

#[tokio::test]
async fn an_approval_is_answered_with_a_comment() {
    for (decision, status) in [
        (CodeDeploymentDecision::Approved, "approved"),
        (CodeDeploymentDecision::Rejected, "rejected"),
    ] {
        let host = Host::start().await;
        host.patch(&approvals()).body(&list("")).await;
        host.azure()
            .decide_pipeline_approval(PROJECT_ID, "a-1", decision, "Looks good")
            .await
            .unwrap();
        assert_eq!(
            body(&host.requests(&approvals()).await[0]),
            json!([{ "approvalId": "a-1", "status": status, "comment": "Looks good" }])
        );
    }
}

#[tokio::test]
async fn a_refusal_says_what_the_host_words() {
    let gone = "The approval is already completed";
    for (status, message, expected) in [
        (
            400,
            "Approvers cannot approve their own runs",
            CodeHostError::SelfApprovalNotAllowed,
        ),
        (
            400,
            "The user who requested the run cannot approve it",
            CodeHostError::SelfApprovalNotAllowed,
        ),
        (
            400,
            "User is not authorized to update the approval",
            CodeHostError::NotAnApprover,
        ),
        (
            400,
            gone,
            CodeHostError::Rejected {
                host_message: Some(gone.into()),
            },
        ),
        (401, "", CodeHostError::MissingScope),
    ] {
        let host = Host::start().await;
        host.patch(&approvals())
            .status(status)
            .body(&format!(r#"{{"message":"{message}"}}"#))
            .await;
        let result = host
            .azure()
            .decide_pipeline_approval(PROJECT_ID, "a-1", CodeDeploymentDecision::Approved, "")
            .await;
        assert_eq!(result, Err(expected), "{message}");
    }
}
