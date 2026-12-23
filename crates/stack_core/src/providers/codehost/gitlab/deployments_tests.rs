use super::*;
use crate::providers::codehost::gitlab::test_support::{at, body, query, repository, Host};

#[tokio::test]
async fn what_is_missing_is_counted_or_worked_out_from_the_rules() {
    for (deployment, pending, awaits_approval, is_blocked) in [
        (
            r#"{"status":"blocked","pending_approval_count":2}"#,
            2,
            true,
            true,
        ),
        (
            r#"{"status":"blocked","pending_approval_count":0}"#,
            0,
            false,
            true,
        ),
        // An older server.
        (
            r#"{"status":"blocked","approval_summary":{"rules":[
                {"required_approvals":2,"deployment_approvals":[{"status":"approved"},{"status":"rejected"}]},
                {"required_approvals":1,"deployment_approvals":[{"status":"approved"},{"status":"approved"}]},
                {"required_approvals":1}]}}"#,
            2,
            true,
            true,
        ),
        (r#"{"status":"blocked"}"#, 0, false, true),
        (
            r#"{"status":"success","pending_approval_count":1}"#,
            1,
            false,
            false,
        ),
        (r#"{"pending_approval_count":-1}"#, 0, false, false),
    ] {
        let host = Host::start().await;
        host.get(&at("/deployments/7")).body(deployment).await;
        let status = host.gitlab().approval_status(&repository(), "7").await;
        let status = status.unwrap();
        assert_eq!(status.pending_approvals, pending, "{deployment}");
        assert_eq!(status.awaits_approval, awaits_approval, "{deployment}");
        assert_eq!(status.is_blocked, is_blocked, "{deployment}");
    }
}

#[tokio::test]
async fn a_decision_is_sent_with_its_comment() {
    let host = Host::start().await;
    let path = at("/deployments/7/approval");
    host.post(&path).status(201).body("{}").await;
    let gitlab = host.gitlab();
    for (decision, comment, expected) in [
        (
            CodeDeploymentDecision::Approved,
            Some("  "),
            json!({ "status": "approved" }),
        ),
        (
            CodeDeploymentDecision::Rejected,
            Some("Not today"),
            json!({ "status": "rejected", "comment": "Not today" }),
        ),
    ] {
        gitlab
            .submit_approval(&repository(), "7", decision, comment)
            .await
            .unwrap();
        let sent = host.requests(&path).await;
        assert_eq!(body(sent.last().unwrap()), expected);
    }
}

#[tokio::test]
async fn a_refused_approval_says_who_may_not() {
    let decided = |text: &str| CodeHostError::Rejected {
        host_message: Some(text.into()),
    };
    for (status, message, expected) in [
        (
            400,
            "You cannot approve your own deployment. This configuration can be adjusted in the protected environment settings.",
            CodeHostError::SelfApprovalNotAllowed,
        ),
        (
            400,
            "You don't have permission to approve this deployment. Contact the project or group owner for help.",
            CodeHostError::NotAnApprover,
        ),
        (
            400,
            "This deployment is not waiting for approvals.",
            decided("This deployment is not waiting for approvals."),
        ),
        (403, "403 Forbidden", CodeHostError::MissingScope),
    ] {
        let host = Host::start().await;
        host.post(&at("/deployments/7/approval"))
            .status(status)
            .body(&json!({ "message": message }).to_string())
            .await;
        let result = host
            .gitlab()
            .submit_approval(&repository(), "7", CodeDeploymentDecision::Approved, None)
            .await;
        assert_eq!(result, Err(expected), "{message}");
    }
}

#[tokio::test]
async fn the_blocked_deployment_is_the_one_of_the_job_else_of_the_run() {
    let host = Host::start().await;
    host.get(&at("/deployments"))
        .body(
            r#"[{"id":3,"deployable":null},
                {"id":2,"deployable":{"id":92,"pipeline":{"id":9}}},
                {"id":1,"deployable":{"id":91,"pipeline":{"id":9}}}]"#,
        )
        .await;
    let gitlab = host.gitlab();
    for (run, job, expected) in [
        (Some("9"), Some("91"), Some("1")),
        // The newest.
        (Some("9"), None, Some("2")),
        // Only a manual job: another one of the run is not it.
        (Some("9"), Some("93"), None),
        (Some("8"), None, None),
        (None, None, None),
    ] {
        let found = gitlab.blocked_deployment(&repository(), run, job).await;
        assert_eq!(found.unwrap().as_deref(), expected, "{run:?} {job:?}");
    }
    let request = &host.requests(&at("/deployments")).await[0];
    assert_eq!(query(request, "status").as_deref(), Some("blocked"));
    assert_eq!(query(request, "sort").as_deref(), Some("desc"));
}

#[tokio::test]
async fn a_job_that_is_not_manual_is_not_played() {
    let host = Host::start().await;
    host.post(&at("/jobs/90/play")).body(r#"{"id":90}"#).await;
    host.post(&at("/jobs/91/play"))
        .status(400)
        .body(r#"{"message":"400 Bad request - Unplayable Job"}"#)
        .await;
    let gitlab = host.gitlab();
    assert_eq!(gitlab.play_job(&repository(), "90").await, Ok(()));
    let refused = gitlab.play_job(&repository(), "91").await;
    assert!(matches!(refused, Err(CodeHostError::Rejected { .. })));
}
