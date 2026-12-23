use super::*;
use crate::providers::codehost::azure::test_support::*;
use crate::providers::codehost::model::pipelines::testing::{job, run};
use crate::providers::codehost::model::pipelines::{CodePipelineStep, CodePipelineTrigger};

const BUILD: &str = r#"{"id":42,"buildNumber":"20261201.3","status":"completed","result":"failed",
    "queueTime":"2026-12-01T10:00:00Z","startTime":"2026-12-01T10:01:00Z","finishTime":"2026-12-01T10:05:00Z",
    "sourceBranch":"refs/heads/main","sourceVersion":"abc","definition":{"id":5,"name":"CI"},
    "requestedFor":{"displayName":"Ana Lima","uniqueName":"ana@example.com","id":"a"},
    "triggerInfo":{"ci.message":"Fix login\n\nMore","pr.number":"12","ci.triggerRepository":null},
    "reason":"individualCI","_links":{"web":{"href":"https://dev.azure.com/northwind/_build/results?buildId=42"}}}"#;

fn builds() -> String {
    project("/build/builds")
}

fn build(suffix: &str) -> String {
    project(&format!("/build/builds/42{suffix}"))
}

#[tokio::test]
async fn a_build_is_a_run() {
    let host = Host::start().await;
    host.get(&build("")).body(BUILD).await;
    let azure = host.azure();
    let run = azure.run(&repository(), "42").await.unwrap().unwrap();
    assert_eq!(run.id, "42");
    assert_eq!(run.name.as_deref(), Some("CI"));
    assert_eq!(run.run_number.as_deref(), Some("20261201.3"));
    assert_eq!(run.workflow_id.as_deref(), Some("5"));
    assert_eq!(run.branch.as_deref(), Some("main"));
    assert_eq!(run.commit_sha.as_deref(), Some("abc"));
    assert_eq!(run.status, CodePipelineStatus::Failed);
    assert_eq!(run.raw_status, "failed");
    assert_eq!(run.started_at_ms, ms("2026-12-01T10:01:00Z"));
    assert_eq!(run.finished_at_ms, ms("2026-12-01T10:05:00Z"));
    assert_eq!(run.title.as_deref(), Some("Fix login"));
    assert_eq!(run.author.as_deref(), Some("Ana Lima"));
    assert_eq!(run.trigger, Some(CodePipelineTrigger::Push));
    assert_eq!(run.pull_request_number, Some(12));
    assert!(run.web_url.unwrap().ends_with("buildId=42"));
    assert_eq!(azure.run(&repository(), "43").await, Ok(None));
}

#[tokio::test]
async fn statuses_and_triggers_are_mapped() {
    use CodePipelineStatus::{Cancelled, Neutral, Queued, Running, Succeeded};
    use CodePipelineTrigger::{Manual, Other, PullRequest, Push, Schedule};
    for (status, result, reason, expected, trigger) in [
        ("completed", "succeeded", "manual", Succeeded, Manual),
        ("completed", "canceled", "schedule", Cancelled, Schedule),
        (
            "completed",
            "partiallySucceeded",
            "batchedCI",
            Neutral,
            Push,
        ),
        ("inProgress", "none", "pullRequest", Running, PullRequest),
        ("cancelling", "none", "buildCompletion", Running, Other),
        ("notStarted", "none", "manual", Queued, Manual),
        ("postponed", "none", "manual", Queued, Manual),
    ] {
        let host = Host::start().await;
        host.get(&build(""))
            .body(&format!(
                r#"{{"id":42,"status":"{status}","result":"{result}","reason":"{reason}","queueTime":"2026-12-01T10:00:00Z"}}"#
            ))
            .await;
        let run = host
            .azure()
            .run(&repository(), "42")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (run.status, run.trigger),
            (expected, Some(trigger)),
            "{status}"
        );
        // Not started: when it was queued.
        assert_eq!(run.started_at_ms, ms("2026-12-01T10:00:00Z"));
    }
}

#[tokio::test]
async fn the_latest_run_is_of_the_branch_asked_for() {
    let host = Host::start().await;
    host.get(&builds()).body(&list(BUILD)).await;
    let azure = host.azure();
    let latest = azure.latest_run(&repository(), None).await.unwrap();
    assert_eq!(latest.unwrap().id, "42");
    azure
        .latest_run(&repository(), Some(&tag("v1")))
        .await
        .unwrap();
    let requests = host.requests(&builds()).await;
    let sent = |index: usize, name: &str| query(&requests[index], name).unwrap();
    assert_eq!(sent(0, "branchName"), "refs/heads/main");
    assert_eq!(sent(1, "branchName"), "refs/tags/v1");
    assert_eq!(sent(0, "repositoryId"), "repo-1");
    assert_eq!(sent(0, "repositoryType"), "TfsGit");
    assert_eq!(sent(0, "queryOrder"), "queueTimeDescending");
    assert_eq!(sent(0, "$top"), "1");
}

#[tokio::test]
async fn runs_are_filtered_by_the_host() {
    let host = Host::start().await;
    host.get(&builds())
        .status(200)
        .header("x-ms-continuationtoken", "more")
        .body(&list(BUILD))
        .await;
    let azure = host.azure();
    let filter = CodeRunFilter {
        reference: Some(branch("main")),
        status: Some(CodeRunStatusFilter::Failed),
        requested_by: Some(ana()),
        commit_sha: None,
    };
    let page = azure
        .runs(&repository(), &filter, Some("start"))
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.next_cursor.as_deref(), Some("more"));
    azure
        .runs(
            &repository(),
            &CodeRunFilter {
                status: Some(CodeRunStatusFilter::InProgress),
                ..CodeRunFilter::default()
            },
            None,
        )
        .await
        .unwrap();
    let requests = host.requests(&builds()).await;
    let sent = |index: usize, name: &str| query(&requests[index], name);
    assert_eq!(sent(0, "branchName").as_deref(), Some("refs/heads/main"));
    assert_eq!(sent(0, "resultFilter").as_deref(), Some("failed"));
    assert_eq!(sent(0, "requestedFor"), ana().id);
    assert_eq!(sent(0, "continuationToken").as_deref(), Some("start"));
    assert_eq!(sent(0, "$top").as_deref(), Some("30"));
    assert_eq!(
        sent(1, "statusFilter").as_deref(),
        Some("inProgress,notStarted")
    );
    assert_eq!(sent(1, "requestedFor"), None);
}

/// Without an id, the name is looked for in the page.
#[tokio::test]
async fn runs_of_someone_without_an_id_go_by_name() {
    let host = Host::start().await;
    host.get(&builds())
        .body(&list(&format!(
            r#"{BUILD},{{"id":43,"requestedFor":{{"displayName":"Bruno"}}}}"#
        )))
        .await;
    let filter = CodeRunFilter {
        requested_by: Some(user("ana lima")),
        ..CodeRunFilter::default()
    };
    let page = host
        .azure()
        .runs(&repository(), &filter, None)
        .await
        .unwrap();
    let ids: Vec<_> = page.items.iter().map(|run| run.id.as_str()).collect();
    assert_eq!(ids, ["42"]);
}

#[tokio::test]
async fn the_runs_of_a_commit_are_looked_for_page_by_page() {
    let of = |sha: &str| CodeRunFilter {
        commit_sha: Some(sha.into()),
        ..CodeRunFilter::default()
    };
    let host = Host::start().await;
    host.get(&builds())
        .query("continuationToken", "2")
        .body(&list(BUILD))
        .await;
    host.get(&builds())
        .status(200)
        .header("x-ms-continuationtoken", "2")
        .body(&list(r#"{"id":43,"sourceVersion":"other"}"#))
        .await;
    let page = host
        .azure()
        .runs(&repository(), &of("ABC"), None)
        .await
        .unwrap();
    assert_eq!(page.items[0].id, "42");
    assert_eq!(page.next_cursor, None);
    let request = &host.requests(&builds()).await[0];
    assert_eq!(query(request, "$top").as_deref(), Some("100"));

    // Three pages at most: the rest is asked for later.
    let host = Host::start().await;
    host.get(&builds())
        .status(200)
        .header("x-ms-continuationtoken", "again")
        .body(&list(r#"{"id":43,"sourceVersion":"other"}"#))
        .await;
    let page = host
        .azure()
        .runs(&repository(), &of("abc"), None)
        .await
        .unwrap();
    assert!(page.items.is_empty());
    assert_eq!(page.next_cursor.as_deref(), Some("again"));
    assert_eq!(host.all_requests().await.len(), 3);
}

#[tokio::test]
async fn recent_runs_have_those_still_running() {
    let host = Host::start().await;
    host.get(&builds())
        .query("minTime", "2026-12-01T00:00:00Z")
        .body(&list(BUILD))
        .await;
    host.get(&builds())
        .query("statusFilter", "inProgress")
        .body(&list(&format!(
            r#"{{"id":9,"status":"inProgress","startTime":"2026-11-30T10:00:00Z"}},{BUILD}"#
        )))
        .await;
    let since = ms("2026-12-01T00:00:00Z").unwrap();
    let runs = host
        .azure()
        .recent_runs(&repository(), since)
        .await
        .unwrap();
    let ids: Vec<_> = runs.iter().map(|run| run.id.as_str()).collect();
    assert_eq!(ids, ["42", "9"]);
}

#[tokio::test]
async fn a_build_that_has_not_started_has_no_jobs() {
    let of = run("42", CodePipelineStatus::Queued);
    for (status, answer) in [(204, ""), (200, "null"), (200, r#"{"records":null}"#)] {
        let host = Host::start().await;
        host.get(&build("/timeline"))
            .status(status)
            .body(answer)
            .await;
        let jobs = host.azure().jobs(&repository(), &of).await.unwrap();
        assert!(jobs.is_empty(), "{answer}");
    }
    let host = Host::start().await;
    host.get(&build("/timeline"))
        .body(r#"{"records":[{"id":"j","type":"Job","name":"Build"},{"name":"no id"}]}"#)
        .await;
    let jobs = host.azure().jobs(&repository(), &of).await.unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].name, "Build");
}

fn failed_job(messages: &[&str], log_id: Option<&str>) -> CodePipelineJob {
    CodePipelineJob {
        run_id: "42".into(),
        steps: vec![CodePipelineStep {
            number: 1,
            name: "Test".into(),
            status: CodePipelineStatus::Failed,
            log_id: log_id.map(Into::into),
            error_messages: messages.iter().map(ToString::to_string).collect(),
        }],
        ..job("j", "Build", CodePipelineStatus::Failed)
    }
}

#[tokio::test]
async fn a_failure_is_explained_by_its_messages_or_its_log() {
    let host = Host::start().await;
    let azure = host.azure();
    let repository = repository();
    let told = failed_job(&["2 tests failed", "Exit code 1"], Some("12"));
    assert_eq!(
        azure.failing_log(&repository, &told).await,
        Ok(Some("2 tests failed\nExit code 1".into()))
    );
    for silent in [
        failed_job(&[], None),
        job("j", "Build", CodePipelineStatus::Failed),
    ] {
        assert_eq!(azure.failing_log(&repository, &silent).await, Ok(None));
    }
    assert!(host.all_requests().await.is_empty());

    host.get(&build("/logs"))
        .body(&list(
            r#"{"id":11,"lineCount":9},{"id":12,"lineCount":1000}"#,
        ))
        .await;
    host.get(&build("/logs/12"))
        .query("startLine", "961")
        .query("endLine", "1000")
        .body(&list(
            r#""2026-12-01T10:00:00.0000000Z ##[error]Boom","2026-12-01T10:00:01.0000000Z bye""#,
        ))
        .await;
    assert_eq!(
        azure
            .failing_log(&repository, &failed_job(&[], Some("12")))
            .await,
        Ok(Some("Boom\nbye".into()))
    );
    // Its length is not known, and it is gone.
    assert_eq!(
        azure
            .failing_log(&repository, &failed_job(&[], Some("13")))
            .await,
        Ok(None)
    );
    let request = &host.requests(&build("/logs/13")).await[0];
    assert_eq!(query(request, "startLine"), None);
}

#[tokio::test]
async fn commits_take_their_status_from_the_builds_of_the_branch() {
    let host = Host::start().await;
    host.get(&builds())
        .query("branchName", "refs/heads/main")
        .body(&list(BUILD))
        .await;
    let azure = host.azure();
    let statuses = azure
        .commit_statuses(
            &repository(),
            &["abc".into(), "def".into()],
            Some(&branch("main")),
        )
        .await
        .unwrap();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].status, CodePipelineStatus::Failed);
    assert_eq!(
        azure.commit_statuses(&repository(), &[], None).await,
        Ok(vec![])
    );
    assert_eq!(host.all_requests().await.len(), 1);
}

#[tokio::test]
async fn failed_stages_are_retried_one_by_one() {
    let host = Host::start().await;
    host.get(&build("/timeline"))
        .body(
            r#"{"records":[{"id":"1","type":"Stage","identifier":"unit tests","order":1,"result":"failed"},
                {"id":"2","type":"Stage","identifier":"beta","order":2,"result":"failed"}]}"#,
        )
        .await;
    host.patch(&build("/stages/unit%20tests")).mount().await;
    host.patch(&build("/stages/beta")).mount().await;
    let failed = run("42", CodePipelineStatus::Failed);
    let azure = host.azure();
    azure
        .rerun_failed_jobs(&repository(), &failed)
        .await
        .unwrap();
    let request = &host.requests(&build("/stages/unit%20tests")).await[0];
    assert_eq!(
        body(request),
        json!({ "state": "retry", "forceRetryAllJobs": false })
    );
    assert_eq!(host.requests(&build("/stages/beta")).await.len(), 1);

    // A classic build.
    let host = Host::start().await;
    host.get(&build("/timeline"))
        .body(r#"{"records":[{"id":"1","type":"Job","result":"failed"}]}"#)
        .await;
    assert_eq!(
        host.azure().rerun_failed_jobs(&repository(), &failed).await,
        Err(CodeHostError::Rejected { host_message: None })
    );
}

#[tokio::test]
async fn running_again_starts_the_pipeline_on_the_same_branch() {
    let host = Host::start().await;
    host.post(&project("/pipelines/5/runs"))
        .body(r#"{"id":42,"state":"inProgress"}"#)
        .await;
    host.get(&build("")).body(BUILD).await;
    let azure = host.azure();
    for (branch, expected) in [
        ("feature/a", "refs/heads/feature/a"),
        ("refs/pull/12/merge", "refs/pull/12/merge"),
    ] {
        let of = CodePipelineRun {
            workflow_id: Some("5".into()),
            branch: Some(branch.into()),
            ..run("41", CodePipelineStatus::Failed)
        };
        let started = azure.rerun(&repository(), &of).await.unwrap().unwrap();
        assert_eq!(started.id, "42");
        let requests = host.requests(&project("/pipelines/5/runs")).await;
        assert_eq!(
            body(requests.last().unwrap()),
            json!({ "resources": { "repositories": { "self": { "refName": expected } } } })
        );
    }
    let unknown = run("41", CodePipelineStatus::Failed);
    assert!(matches!(
        azure.rerun(&repository(), &unknown).await,
        Err(CodeHostError::InvalidArgument { .. })
    ));
}

#[tokio::test]
async fn a_run_is_cancelled() {
    let host = Host::start().await;
    host.patch(&build("")).body(BUILD).await;
    host.azure()
        .cancel(&repository(), &run("42", CodePipelineStatus::Running))
        .await
        .unwrap();
    let request = &host.requests(&build("")).await[0];
    assert_eq!(body(request), json!({ "status": "cancelling" }));
}

#[tokio::test]
async fn only_yaml_pipelines_that_are_not_disabled_can_be_started() {
    let host = Host::start().await;
    host.get(&project("/build/definitions"))
        .query("includeAllProperties", "true")
        .query("repositoryId", "repo-1")
        .body(&list(
            r#"{"id":2,"name":"Release 10","queueStatus":"enabled","process":{"type":2,"yamlFilename":"ci/release.yml"},
                "_links":{"web":{"href":"https://dev.azure.com/northwind/_build/definition?definitionId=2"}}},
                {"id":1,"name":"Release 2","queueStatus":"paused"},
                {"id":3,"name":"Classic","process":{"type":1}},
                {"id":4,"name":"Old","queueStatus":"disabled","process":{"type":2}}"#,
        ))
        .await;
    let workflows = host
        .azure()
        .workflows(&repository(), &branch("main"))
        .await
        .unwrap();
    let names: Vec<_> = workflows.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(names, ["Release 2", "Release 10"]);
    let release = &workflows[1];
    assert_eq!(release.id, "2");
    assert_eq!(release.path.as_deref(), Some("ci/release.yml"));
    assert!(release.accepts_variables && release.inputs.is_empty());
    assert!(release.web_url.is_some());
}

#[tokio::test]
async fn a_pipeline_starts_with_variables() {
    let host = Host::start().await;
    host.post(&project("/pipelines/5/runs"))
        .body(r#"{"id":77}"#)
        .await;
    let workflow = CodeWorkflow {
        id: "5".into(),
        name: "CI".into(),
        path: None,
        inputs: vec![],
        web_url: None,
        accepts_variables: true,
    };
    let input = |name: &str, value: &str| CodeWorkflowInputValue {
        name: name.into(),
        value: value.into(),
    };
    let started = host
        .azure()
        .dispatch(
            &repository(),
            &workflow,
            &tag("v1"),
            &[input(" track ", "beta"), input(" ", "x")],
        )
        .await;
    // It started, and could not be read: no error.
    assert_eq!(started, Ok(None));
    let request = &host.requests(&project("/pipelines/5/runs")).await[0];
    assert_eq!(
        body(request),
        json!({ "resources": { "repositories": { "self": { "refName": "refs/tags/v1" } } },
            "variables": { "track": { "value": "beta" } } })
    );
}

#[tokio::test]
async fn a_token_that_only_reads_builds_is_told() {
    let host = Host::start().await;
    host.patch(&build("")).status(401).body("").await;
    assert_eq!(
        host.azure()
            .cancel(&repository(), &run("42", CodePipelineStatus::Running))
            .await,
        Err(CodeHostError::MissingScope)
    );
}
