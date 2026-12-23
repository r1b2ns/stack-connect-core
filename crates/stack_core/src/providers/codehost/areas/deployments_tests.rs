use std::sync::Mutex;

use super::*;
use crate::providers::codehost::model::repository::testing::repository;

/// Answers each read with the next status, and writes down what was asked.
#[derive(Default)]
struct Script {
    /// Approvals missing at each read; `None` when no longer blocked.
    reads: Mutex<Vec<Result<Option<u32>>>>,
    blocked: Option<&'static str>,
    refused: Option<CodeHostError>,
    play: Option<CodeHostError>,
    calls: Mutex<Vec<String>>,
}

impl Script {
    fn reading(reads: Vec<Result<Option<u32>>>) -> Self {
        Self {
            reads: Mutex::new(reads),
            ..Self::default()
        }
    }

    fn note(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }

    async fn decide(
        &self,
        request: CodeDeploymentApprovalRequest,
    ) -> (Result<CodeDeploymentApprovalOutcome>, Vec<String>) {
        let outcome = decide(self, &repository("northwind/app"), &request).await;
        (outcome, self.calls.lock().unwrap().clone())
    }
}

#[async_trait::async_trait]
impl DeploymentsApi for Script {
    async fn approval_status(
        &self,
        _repository: &CodeHostRepository,
        id: &str,
    ) -> Result<CodeDeploymentApprovalStatus> {
        self.note(format!("read {id}"));
        let missing = self.reads.lock().unwrap().remove(0)?;
        Ok(CodeDeploymentApprovalStatus {
            raw_status: String::new(),
            pending_approvals: missing.unwrap_or(0),
            is_blocked: missing.is_some(),
            awaits_approval: missing.is_some_and(|missing| missing > 0),
        })
    }

    async fn submit_approval(
        &self,
        _repository: &CodeHostRepository,
        id: &str,
        decision: CodeDeploymentDecision,
        comment: Option<&str>,
    ) -> Result<()> {
        self.note(format!("{decision:?} {id} {}", comment.unwrap_or("-")));
        self.refused.clone().map_or(Ok(()), Err)
    }

    async fn blocked_deployment(
        &self,
        _repository: &CodeHostRepository,
        run_id: Option<&str>,
        job_id: Option<&str>,
    ) -> Result<Option<String>> {
        self.note(format!("find {run_id:?} {job_id:?}"));
        Ok(self.blocked.map(str::to_string))
    }

    async fn play_job(&self, _repository: &CodeHostRepository, id: &str) -> Result<()> {
        self.note(format!("play {id}"));
        self.play.clone().map_or(Ok(()), Err)
    }
}

fn request(decision: CodeDeploymentDecision) -> CodeDeploymentApprovalRequest {
    CodeDeploymentApprovalRequest {
        decision,
        deployment_id: Some("7".into()),
        job_id: Some("90".into()),
        run_id: None,
        comment: None,
    }
}

const APPROVE: CodeDeploymentDecision = CodeDeploymentDecision::Approved;
const REJECT: CodeDeploymentDecision = CodeDeploymentDecision::Rejected;

fn rejected() -> CodeHostError {
    CodeHostError::Rejected { host_message: None }
}

#[tokio::test]
async fn the_last_approval_starts_the_job() {
    let script = Script::reading(vec![Ok(Some(1)), Ok(Some(0))]);
    let (outcome, calls) = script.decide(request(APPROVE)).await;
    assert_eq!(outcome, Ok(CodeDeploymentApprovalOutcome::Decided));
    assert_eq!(calls, ["read 7", "Approved 7 -", "read 7", "play 90"]);
}

#[tokio::test]
async fn a_job_waits_for_the_approvals_of_others_and_starts_once() {
    // One more is missing, or it already went on.
    for after in [Some(1), None] {
        let script = Script::reading(vec![Ok(Some(2)), Ok(after)]);
        let (outcome, calls) = script.decide(request(APPROVE)).await;
        assert_eq!(outcome, Ok(CodeDeploymentApprovalOutcome::Decided));
        assert_eq!(calls.last().unwrap(), "read 7", "{after:?}");
    }
}

#[tokio::test]
async fn nothing_is_approved_unless_an_approval_is_missing() {
    for (status, expected) in [
        (None, CodeDeploymentApprovalOutcome::AlreadyDecided),
        (Some(0), CodeDeploymentApprovalOutcome::ManualJobOnly),
    ] {
        let script = Script::reading(vec![Ok(status)]);
        let (outcome, calls) = script.decide(request(APPROVE)).await;
        assert_eq!(outcome, Ok(expected));
        assert_eq!(calls, ["read 7"]);
    }
}

#[tokio::test]
async fn a_rejection_only_rejects() {
    let script = Script::default();
    let mut request = request(REJECT);
    request.comment = Some("not today".into());
    let (outcome, calls) = script.decide(request).await;
    assert_eq!(outcome, Ok(CodeDeploymentApprovalOutcome::Decided));
    assert_eq!(calls, ["Rejected 7 not today"]);
}

#[tokio::test]
async fn a_refusal_says_whether_it_is_the_person_or_the_deployment() {
    for (refusal, expected) in [
        (
            rejected(),
            Ok(CodeDeploymentApprovalOutcome::AlreadyDecided),
        ),
        (
            CodeHostError::SelfApprovalNotAllowed,
            Err(CodeHostError::SelfApprovalNotAllowed),
        ),
        (
            CodeHostError::NotAnApprover,
            Err(CodeHostError::NotAnApprover),
        ),
    ] {
        let script = Script {
            refused: Some(refusal),
            ..Script::reading(vec![Ok(Some(1))])
        };
        assert_eq!(script.decide(request(APPROVE)).await.0, expected);
    }
}

#[tokio::test]
async fn after_the_approval_a_failure_is_about_the_job() {
    let not_started = Ok(CodeDeploymentApprovalOutcome::ApprovedJobNotStarted);
    let script = Script::reading(vec![Ok(Some(1)), Err(CodeHostError::Offline)]);
    assert_eq!(script.decide(request(APPROVE)).await.0, not_started);

    for (refusal, expected) in [
        (CodeHostError::MissingScope, not_started),
        // Not a manual job.
        (rejected(), Ok(CodeDeploymentApprovalOutcome::Decided)),
    ] {
        let script = Script {
            play: Some(refusal),
            ..Script::reading(vec![Ok(Some(1)), Ok(Some(0))])
        };
        assert_eq!(script.decide(request(APPROVE)).await.0, expected);
    }
}

#[tokio::test]
async fn without_its_id_a_deployment_is_looked_for() {
    let mut wanted = request(REJECT);
    wanted.deployment_id = Some(" ".into());
    wanted.run_id = Some("5".into());
    let script = Script {
        blocked: Some("8"),
        ..Script::default()
    };
    let (outcome, calls) = script.decide(wanted.clone()).await;
    assert_eq!(outcome, Ok(CodeDeploymentApprovalOutcome::Decided));
    assert_eq!(calls, [r#"find Some("5") Some("90")"#, "Rejected 8 -"]);

    // None is blocked: only a manual job waits.
    let (outcome, calls) = Script::default().decide(wanted.clone()).await;
    assert_eq!(outcome, Ok(CodeDeploymentApprovalOutcome::ManualJobOnly));
    assert_eq!(calls.len(), 1);

    (wanted.job_id, wanted.run_id) = (None, None);
    let (outcome, calls) = Script::default().decide(wanted).await;
    assert!(matches!(
        outcome,
        Err(CodeHostError::InvalidArgument { .. })
    ));
    assert!(calls.is_empty());
}
