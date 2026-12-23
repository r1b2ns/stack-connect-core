use super::*;
use crate::providers::codehost::github::test_support::{
    base64_lines, body, ms, query, repository, user, Host,
};
use crate::providers::codehost::model::history::CodeRefKind;
use crate::providers::codehost::model::pipelines::testing::{job, run};
use crate::providers::codehost::model::pipelines::CodeWorkflowInputKind;

const RUNS: &str = "/repos/octocat/hello/actions/runs";
const DISPATCH: &str = "/repos/octocat/hello/actions/workflows/12/dispatches";

fn reference(name: &str, kind: CodeRefKind) -> CodeRef {
    CodeRef {
        name: name.into(),
        kind,
    }
}

fn branch(name: &str) -> CodeRef {
    reference(name, CodeRefKind::Branch)
}

fn ids(runs: &[CodePipelineRun]) -> Vec<&str> {
    runs.iter().map(|run| run.id.as_str()).collect()
}

#[test]
fn a_status_and_a_conclusion_are_one_state() {
    for (raw, conclusion, expected) in [
        ("queued", None, CodePipelineStatus::Queued),
        ("waiting", None, CodePipelineStatus::Queued),
        ("requested", None, CodePipelineStatus::Queued),
        ("in_progress", None, CodePipelineStatus::Running),
        ("completed", Some("success"), CodePipelineStatus::Succeeded),
        ("completed", Some("failure"), CodePipelineStatus::Failed),
        ("completed", Some("timed_out"), CodePipelineStatus::Failed),
        (
            "completed",
            Some("startup_failure"),
            CodePipelineStatus::Failed,
        ),
        (
            "completed",
            Some("cancelled"),
            CodePipelineStatus::Cancelled,
        ),
        ("completed", Some("skipped"), CodePipelineStatus::Skipped),
        ("completed", Some("neutral"), CodePipelineStatus::Neutral),
        (
            "completed",
            Some("action_required"),
            CodePipelineStatus::Neutral,
        ),
    ] {
        assert_eq!(
            status(Some(raw), conclusion),
            expected,
            "{raw} {conclusion:?}"
        );
    }
}

#[test]
fn an_event_is_what_started_the_run() {
    assert_eq!(trigger("push"), CodePipelineTrigger::Push);
    assert_eq!(trigger("pull_request"), CodePipelineTrigger::PullRequest);
    assert_eq!(trigger("workflow_dispatch"), CodePipelineTrigger::Manual);
    assert_eq!(trigger("schedule"), CodePipelineTrigger::Schedule);
    assert_eq!(trigger("release"), CodePipelineTrigger::Other);
}

#[tokio::test]
async fn the_latest_run_is_of_the_default_branch_or_of_the_reference() {
    let host = Host::start().await;
    host.get(RUNS)
        .query("branch", "main")
        .body(
            r#"{"workflow_runs":[{"id":30,"name":"CI","head_branch":"main","status":"completed","conclusion":"success",
            "run_started_at":"2026-12-07T10:00:00Z","updated_at":"2026-12-07T10:05:00Z",
            "html_url":"https://github.com/octocat/hello/actions/runs/30"}]}"#,
        )
        .await;
    host.get(RUNS).body(r#"{"workflow_runs":[]}"#).await;
    let github = host.github();
    let latest = github.latest_run(&repository(), None).await.unwrap();
    let latest = latest.unwrap();
    assert_eq!(latest.status, CodePipelineStatus::Succeeded);
    assert_eq!(latest.raw_status, "success");
    assert_eq!(latest.started_at_ms, ms("2026-12-07T10:00:00Z"));
    assert_eq!(latest.finished_at_ms, ms("2026-12-07T10:05:00Z"));
    let tag = reference("v2.6.0", CodeRefKind::Tag);
    let none = github.latest_run(&repository(), Some(&tag)).await;
    assert_eq!(none, Ok(None));
    let request = &host.requests(RUNS).await[1];
    assert_eq!(query(request, "branch").as_deref(), Some("v2.6.0"));
    assert_eq!(query(request, "per_page").as_deref(), Some("1"));
}

#[tokio::test]
async fn runs_send_the_filter_and_page_by_the_total() {
    let host = Host::start().await;
    host.get(RUNS)
        .body(
            r#"{"total_count":65,"workflow_runs":[{"id":7,"name":"UI Tests","status":"completed","conclusion":"failure",
            "run_number":811,"event":"workflow_dispatch","actor":{"login":"octocat"}}]}"#,
        )
        .await;
    let filter = CodeRunFilter {
        reference: Some(branch("main")),
        status: Some(CodeRunStatusFilter::Failed),
        requested_by: Some(user("octocat")),
        commit_sha: None,
    };
    let github = host.github();
    let page = github.runs(&repository(), &filter, None).await.unwrap();
    assert_eq!(page.next_cursor.as_deref(), Some("2"), "30 of 65 read");
    assert_eq!(page.items[0].run_number.as_deref(), Some("811"));
    assert_eq!(page.items[0].trigger, Some(CodePipelineTrigger::Manual));
    let request = &host.requests(RUNS).await[0];
    for (name, value) in [
        ("branch", "main"),
        ("actor", "octocat"),
        ("status", "failure"),
        ("page", "1"),
        ("per_page", "30"),
    ] {
        assert_eq!(query(request, name).as_deref(), Some(value), "{name}");
    }
    let last = github.runs(&repository(), &filter, Some("3")).await;
    assert_eq!(last.unwrap().next_cursor, None);
}

#[tokio::test]
async fn runs_in_progress_are_the_running_and_the_queued_ones() {
    let host = Host::start().await;
    host.get(RUNS)
        .query("status", "queued")
        .body(
            r#"{"workflow_runs":[{"id":8,"status":"queued","created_at":"2026-12-08T10:05:00Z"},
            {"id":7,"status":"queued","created_at":"2026-12-08T10:00:00Z"}]}"#,
        )
        .await;
    host.get(RUNS)
        .query("status", "in_progress")
        .body(
            r#"{"workflow_runs":[{"id":7,"status":"in_progress","run_started_at":"2026-12-08T10:00:00Z"}]}"#,
        )
        .await;
    let filter = CodeRunFilter {
        status: Some(CodeRunStatusFilter::InProgress),
        commit_sha: Some("abc123".into()),
        ..CodeRunFilter::default()
    };
    let live = host.github().runs(&repository(), &filter, None).await;
    let live = live.unwrap();
    // One that started between the two calls is listed once, as running.
    assert_eq!(ids(&live.items), ["8", "7"]);
    assert_eq!(live.items[1].status, CodePipelineStatus::Running);
    assert_eq!(live.next_cursor, None);
    for request in host.requests(RUNS).await {
        assert_eq!(query(&request, "head_sha").as_deref(), Some("abc123"));
    }
}

#[tokio::test]
async fn recent_runs_are_of_every_branch_since_the_date() {
    let host = Host::start().await;
    host.get(RUNS)
        .body(
            r#"{"workflow_runs":[
            {"id":30433642,"name":"Build","workflow_id":161335,"head_branch":"release/2.5","status":"completed","conclusion":"failure",
             "head_commit":{"message":"Bump version\n\nBody"},"actor":{"login":"octocat"},
             "path":".github/workflows/ci.yml","pull_requests":[{"number":12}]},
            {"id":2,"name":"Release","workflow_id":9,"head_branch":"main","status":"in_progress","head_commit":null,
             "triggering_actor":{"login":"ana"}}]}"#,
        )
        .await;
    let since = ms("2026-12-07T10:00:00Z").unwrap();
    let runs = host.github().recent_runs(&repository(), since).await;
    let runs = runs.unwrap();
    assert_eq!(runs[0].title.as_deref(), Some("Bump version"));
    assert_eq!(runs[0].workflow_id.as_deref(), Some("161335"));
    assert_eq!(runs[0].pull_request_number, Some(12));
    assert_eq!(
        runs[0].workflow_path.as_deref(),
        Some(".github/workflows/ci.yml")
    );
    assert_eq!((&runs[1].title, runs[1].finished_at_ms), (&None, None));
    assert_eq!(runs[1].author.as_deref(), Some("ana"));
    let request = &host.requests(RUNS).await[0];
    assert_eq!(
        query(request, "created").as_deref(),
        Some(">=2026-12-07T10:00:00Z")
    );
    assert_eq!(query(request, "branch"), None);
}

#[tokio::test]
async fn a_run_that_is_gone_is_none() {
    let host = Host::start().await;
    host.get(&format!("{RUNS}/30"))
        .body(r#"{"id":30,"status":"queued"}"#)
        .await;
    let github = host.github();
    let found = github.run(&repository(), "30").await.unwrap();
    assert_eq!(found.unwrap().status, CodePipelineStatus::Queued);
    assert_eq!(github.run(&repository(), "1").await, Ok(None));
}

// MARK: - Jobs

const WORKFLOW_FILE: &str = "/repos/octocat/hello/contents/.github/workflows/ci.yml";
const WORKFLOW: &str = "name: CI
on: [push, pull_request]
jobs:
  build:
    runs-on: macos-15
  test:
    needs: build
    strategy:
      matrix:
        device: [iPhone 16, iPad Air]
  deploy:
    name: Deploy
    needs: [test]
    environment: production
  notify:
    name: Notify QA
    needs: deploy
";

fn live_run() -> CodePipelineRun {
    CodePipelineRun {
        workflow_path: Some(".github/workflows/ci.yml".into()),
        commit_sha: Some("sha500".into()),
        ..run("500", CodePipelineStatus::Running)
    }
}

async fn host_with_jobs() -> Host {
    let host = Host::start().await;
    host.get(&format!("{RUNS}/500/jobs"))
        .body(
            r#"{"jobs":[
            {"id":1,"name":"build","status":"completed","conclusion":"success","run_attempt":2,
             "started_at":"2026-12-08T10:00:00Z","completed_at":"2026-12-08T10:03:00Z",
             "steps":[{"name":"Archive","status":"completed","conclusion":"failure","number":4},
             {"name":"Checkout","status":"completed","conclusion":"success","number":1}]},
            {"id":2,"name":"test (iPhone 16)","status":"in_progress"},
            {"id":3,"name":"Deploy","status":"waiting"}]}"#,
        )
        .await;
    host
}

fn content(text: &str) -> String {
    format!(
        r#"{{"encoding":"base64","content":"{}"}}"#,
        base64_lines(text)
    )
}

#[tokio::test]
async fn a_live_run_lists_the_jobs_github_has_not_created() {
    let host = host_with_jobs().await;
    host.get(WORKFLOW_FILE).body(&content(WORKFLOW)).await;
    let github = host.github();
    let jobs = github.jobs(&repository(), &live_run()).await.unwrap();
    let names: Vec<_> = jobs.iter().map(|job| job.name.as_str()).collect();
    assert_eq!(names, ["build", "test (iPhone 16)", "Deploy", "Notify QA"]);
    assert_eq!(jobs[0].attempt, Some(2));
    let steps: Vec<_> = jobs[0].steps.iter().map(|step| step.number).collect();
    assert_eq!(steps, [1, 4]);
    assert_eq!(jobs[2].hold, Some(CodePipelineJobHold::ManualApproval));
    assert!(jobs[3].is_placeholder);
    assert_eq!(jobs[3].waits_for, ["Deploy"]);
    let requests = host.all_requests().await;
    assert_eq!(query(&requests[0], "filter").as_deref(), Some("latest"));
    assert_eq!(query(&requests[1], "ref").as_deref(), Some("sha500"));
    // The file at a commit does not change.
    github.jobs(&repository(), &live_run()).await.unwrap();
    assert_eq!(host.requests(WORKFLOW_FILE).await.len(), 1);
}

#[tokio::test]
async fn a_finished_run_does_not_read_its_workflow() {
    let host = host_with_jobs().await;
    let finished = CodePipelineRun {
        status: CodePipelineStatus::Failed,
        ..live_run()
    };
    let jobs = host.github().jobs(&repository(), &finished).await.unwrap();
    assert_eq!(jobs.len(), 3);
    assert_eq!(host.calls().await.len(), 1);
}

#[tokio::test]
async fn a_workflow_that_is_missing_or_not_followed_leaves_the_listed_jobs() {
    let host = host_with_jobs().await;
    let github = host.github();
    for _ in 0..2 {
        let jobs = github.jobs(&repository(), &live_run()).await.unwrap();
        assert_eq!(jobs.len(), 3);
    }
    assert_eq!(host.requests(WORKFLOW_FILE).await.len(), 1, "remembered");

    let host = host_with_jobs().await;
    host.get(WORKFLOW_FILE)
        .body(&content("jobs: { build: {} }"))
        .await;
    let jobs = host.github().jobs(&repository(), &live_run()).await;
    assert_eq!(jobs.unwrap().len(), 3);
}

#[tokio::test]
async fn a_workflow_that_could_not_be_read_is_asked_again() {
    let host = host_with_jobs().await;
    host.get(WORKFLOW_FILE).status(500).body("{}").await;
    let github = host.github();
    for _ in 0..2 {
        github.jobs(&repository(), &live_run()).await.unwrap();
    }
    assert_eq!(host.requests(WORKFLOW_FILE).await.len(), 2);
}

// MARK: - Logs

fn failed_job() -> CodePipelineJob {
    CodePipelineJob {
        steps: vec![CodePipelineStep {
            number: 4,
            name: "Archive".into(),
            status: CodePipelineStatus::Failed,
            log_id: None,
            error_messages: vec![],
        }],
        ..job("9", "build", CodePipelineStatus::Failed)
    }
}

const STEP_LOG: &str = "/repos/octocat/hello/actions/jobs/9/steps/4/logs";
const JOB_LOG: &str = "/repos/octocat/hello/actions/jobs/9/logs";

#[tokio::test]
async fn the_log_of_the_failed_step_is_enough() {
    let host = Host::start().await;
    host.get(STEP_LOG)
        .body("2026-12-07T10:06:00.0000000Z ##[error]Process completed with exit code 65.")
        .await;
    let log = host
        .github()
        .failing_log(&repository(), &failed_job())
        .await;
    assert_eq!(
        log.unwrap().as_deref(),
        Some("Process completed with exit code 65.")
    );
    assert_eq!(host.calls().await.len(), 1);
}

#[tokio::test]
async fn without_a_log_per_step_the_one_of_the_job_is_read() {
    let host = Host::start().await;
    host.get(JOB_LOG)
        .body("##[group]Run just test\nerror: build failed\n##[endgroup]")
        .await;
    let log = host
        .github()
        .failing_log(&repository(), &failed_job())
        .await;
    assert_eq!(log.unwrap().as_deref(), Some("error: build failed"));
}

#[tokio::test]
async fn an_expired_log_is_none() {
    let host = Host::start().await;
    host.get(JOB_LOG).status(410).body("{}").await;
    let log = host
        .github()
        .failing_log(&repository(), &failed_job())
        .await;
    assert_eq!(log, Ok(None));
}

// MARK: - Commit statuses

#[tokio::test]
async fn statuses_of_a_branch_come_from_one_listing() {
    let host = Host::start().await;
    host.get(RUNS)
        .body(
            r#"{"workflow_runs":[
            {"id":1,"workflow_id":10,"head_sha":"sha1","status":"completed","conclusion":"success"},
            {"id":2,"workflow_id":11,"head_sha":"sha1","status":"completed","conclusion":"failure"},
            {"id":3,"workflow_id":10,"head_sha":"sha2","status":"in_progress"},
            {"id":4,"workflow_id":10,"head_sha":"other","status":"completed","conclusion":"success"}]}"#,
        )
        .await;
    let shas = ["sha1", "sha2", "sha3"].map(String::from);
    let statuses = host
        .github()
        .commit_statuses(&repository(), &shas, Some(&branch("main")))
        .await
        .unwrap();
    let mut found: Vec<_> = statuses
        .iter()
        .map(|status| (status.commit_sha.as_str(), status.status))
        .collect();
    found.sort_by_key(|(sha, _)| *sha);
    assert_eq!(
        found,
        [
            ("sha1", CodePipelineStatus::Failed),
            ("sha2", CodePipelineStatus::Running)
        ]
    );
    let requests = host.requests(RUNS).await;
    assert_eq!(requests.len(), 1);
    assert_eq!(query(&requests[0], "branch").as_deref(), Some("main"));
}

#[tokio::test]
async fn without_a_branch_the_first_commits_are_looked_up() {
    let host = Host::start().await;
    host.get(RUNS).body(r#"{"workflow_runs":[]}"#).await;
    let github = host.github();
    let shas: Vec<String> = (0..15).map(|index| format!("sha{index}")).collect();
    let statuses = github.commit_statuses(&repository(), &shas, None).await;
    assert_eq!(statuses.unwrap(), []);
    assert_eq!(host.requests(RUNS).await.len(), COMMIT_LOOKUPS);
    let nothing = github.commit_statuses(&repository(), &[], None).await;
    assert_eq!(nothing.unwrap(), []);
    assert_eq!(host.requests(RUNS).await.len(), COMMIT_LOOKUPS);
}

// MARK: - Writes

#[tokio::test]
async fn a_run_is_restarted_and_cancelled() {
    let host = Host::start().await;
    for action in ["rerun-failed-jobs", "rerun", "cancel"] {
        host.post(&format!("{RUNS}/811/{action}"))
            .status(201)
            .body("{}")
            .await;
    }
    let github = host.github();
    let failed = run("811", CodePipelineStatus::Failed);
    github
        .rerun_failed_jobs(&repository(), &failed)
        .await
        .unwrap();
    let new = github.rerun(&repository(), &failed).await.unwrap();
    assert_eq!(new, None, "the same run, another attempt");
    github.cancel(&repository(), &failed).await.unwrap();
    assert_eq!(
        host.calls().await,
        [
            format!("POST {RUNS}/811/rerun-failed-jobs"),
            format!("POST {RUNS}/811/rerun"),
            format!("POST {RUNS}/811/cancel"),
        ]
    );
    assert!(host.all_requests().await[0].body.is_empty());
}

#[tokio::test]
async fn a_refused_action_says_why() {
    let host = Host::start().await;
    let finished = "Cannot cancel a workflow run that is completed.";
    host.post(&format!("{RUNS}/1/cancel"))
        .status(409)
        .body(&json!({ "message": finished }).to_string())
        .await;
    host.post(&format!("{RUNS}/2/rerun"))
        .status(403)
        .body(r#"{"message":"Resource not accessible by personal access token"}"#)
        .await;
    let github = host.github();
    let with_id = |id: &str| run(id, CodePipelineStatus::Failed);
    assert_eq!(
        github.cancel(&repository(), &with_id("1")).await,
        Err(CodeHostError::Rejected {
            host_message: Some(finished.into())
        })
    );
    assert_eq!(
        github.rerun(&repository(), &with_id("2")).await,
        Err(CodeHostError::MissingScope)
    );
    assert_eq!(
        github.rerun_failed_jobs(&repository(), &with_id("3")).await,
        Err(CodeHostError::NotFound)
    );
}

// MARK: - Workflows

#[tokio::test]
async fn only_active_workflows_started_by_hand_are_listed() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/actions/workflows")
        .body(
            r#"{"workflows":[
            {"id":11,"name":"CI","path":".github/workflows/ci.yml","state":"active"},
            {"id":12,"name":"Release","path":".github/workflows/release.yml","state":"active"},
            {"id":14,"name":"Gone here","path":".github/workflows/gone.yml","state":"active"},
            {"id":13,"name":"Old","path":".github/workflows/old.yml","state":"disabled_manually"}]}"#,
        )
        .await;
    host.get(WORKFLOW_FILE)
        .query("ref", "deploy/qa")
        .body(&content(WORKFLOW))
        .await;
    host.get("/repos/octocat/hello/contents/.github/workflows/release.yml")
        .query("ref", "deploy/qa")
        .body(&content(
            "name: Release
on:
  workflow_dispatch:
    inputs:
      flavor:
        description: Flavor to build
        required: true
        type: choice
        options: [aurora, aurora-qa]
jobs:
  build:
    runs-on: macos-15
",
        ))
        .await;
    let workflows = host
        .github()
        .workflows(&repository(), &branch("deploy/qa"))
        .await
        .unwrap();
    assert_eq!(workflows.len(), 1);
    let workflow = &workflows[0];
    assert_eq!(
        (workflow.id.as_str(), workflow.name.as_str()),
        ("12", "Release")
    );
    assert!(!workflow.accepts_variables);
    let input = &workflow.inputs[0];
    assert_eq!(input.kind, CodeWorkflowInputKind::Choice);
    assert_eq!(input.options, ["aurora", "aurora-qa"]);
    let disabled = "/repos/octocat/hello/contents/.github/workflows/old.yml";
    assert!(host.requests(disabled).await.is_empty());
}

fn workflow() -> CodeWorkflow {
    CodeWorkflow {
        id: "12".into(),
        name: "Release".into(),
        path: None,
        inputs: vec![],
        web_url: None,
        accepts_variables: false,
    }
}

fn input(name: &str, value: &str) -> CodeWorkflowInputValue {
    CodeWorkflowInputValue {
        name: name.into(),
        value: value.into(),
    }
}

#[tokio::test]
async fn a_dispatch_answers_the_run_github_names() {
    let host = Host::start().await;
    host.post(DISPATCH).body(r#"{"workflow_run_id":78}"#).await;
    host.get(&format!("{RUNS}/78"))
        .body(r#"{"id":78,"status":"queued","workflow_id":12}"#)
        .await;
    let started = host
        .github()
        .dispatch(
            &repository(),
            &workflow(),
            &branch("deploy/qa"),
            &[input("flavor", "aurora"), input("notes", "")],
        )
        .await
        .unwrap();
    assert_eq!(started.unwrap().id, "78");
    // An empty input is left to its default.
    assert_eq!(
        body(&host.requests(DISPATCH).await[0]),
        json!({ "ref": "deploy/qa", "inputs": { "flavor": "aurora" } })
    );
}

#[tokio::test]
async fn a_dispatch_without_an_answer_looks_for_the_new_run() {
    let host = Host::start().await;
    host.post(DISPATCH).status(204).mount().await;
    host.get(RUNS)
        .query("event", "workflow_dispatch")
        .query("branch", "deploy/qa")
        .body(
            r#"{"workflow_runs":[{"id":90,"status":"queued","workflow_id":99},
            {"id":91,"status":"queued","workflow_id":12}]}"#,
        )
        .await;
    let started = host
        .github()
        .dispatch(&repository(), &workflow(), &branch("deploy/qa"), &[])
        .await
        .unwrap();
    assert_eq!(started.unwrap().id, "91");
    assert_eq!(
        body(&host.requests(DISPATCH).await[0]),
        json!({ "ref": "deploy/qa" })
    );
    let lookup = &host.requests(RUNS).await[0];
    assert!(query(lookup, "created").unwrap().starts_with(">="));
}

#[tokio::test]
async fn a_dispatched_run_that_does_not_show_up_is_none() {
    let host = Host::start().await;
    host.post(DISPATCH).status(204).mount().await;
    host.get(RUNS).body(r#"{"workflow_runs":[]}"#).await;
    let started = host
        .github()
        .dispatch(&repository(), &workflow(), &branch("main"), &[])
        .await;
    assert_eq!(started, Ok(None));
    assert_eq!(host.requests(RUNS).await.len(), 2, "one look per delay");
}

#[tokio::test]
async fn refused_inputs_are_a_rejection() {
    let host = Host::start().await;
    host.post(DISPATCH)
        .status(422)
        .body(r#"{"message":"Unexpected inputs provided"}"#)
        .await;
    let refused = host
        .github()
        .dispatch(
            &repository(),
            &workflow(),
            &branch("main"),
            &[input("x", "1")],
        )
        .await;
    assert_eq!(
        refused,
        Err(CodeHostError::Rejected {
            host_message: Some("Unexpected inputs provided".into())
        })
    );
}
