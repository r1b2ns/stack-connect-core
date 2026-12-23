use super::*;
use crate::providers::codehost::gitlab::test_support::{
    at, body, branch, ms, query, repository, user, Host,
};
use crate::providers::codehost::model::pipelines::testing::{job, run};
use crate::providers::codehost::model::pipelines::CodePipelineJobHold;

fn pipeline(id: i64, status: &str, reference: &str, created: &str) -> String {
    format!(
        r#"{{"id":{id},"iid":{id},"status":"{status}","ref":"{reference}","sha":"abc","source":"push",
            "created_at":"{created}","updated_at":"2026-12-01T12:00:00Z",
            "web_url":"https://gitlab.com/northwind/app/-/pipelines/{id}"}}"#
    )
}

const T10: &str = "2026-12-01T10:00:00Z";
const T11: &str = "2026-12-01T11:00:00Z";

#[test]
fn every_status_and_source_has_its_meaning() {
    for (raw, expected) in [
        ("running", CodePipelineStatus::Running),
        ("created", CodePipelineStatus::Queued),
        ("waiting_for_resource", CodePipelineStatus::Queued),
        ("preparing", CodePipelineStatus::Queued),
        ("pending", CodePipelineStatus::Queued),
        ("scheduled", CodePipelineStatus::Queued),
        ("success", CodePipelineStatus::Succeeded),
        ("failed", CodePipelineStatus::Failed),
        ("canceled", CodePipelineStatus::Cancelled),
        ("canceling", CodePipelineStatus::Cancelled),
        ("skipped", CodePipelineStatus::Skipped),
        ("manual", CodePipelineStatus::Neutral),
        ("something new", CodePipelineStatus::Neutral),
    ] {
        assert_eq!(status(raw), expected, "{raw}");
    }
    for (source, expected) in [
        ("push", CodePipelineTrigger::Push),
        ("merge_request_event", CodePipelineTrigger::PullRequest),
        ("web", CodePipelineTrigger::Manual),
        ("schedule", CodePipelineTrigger::Schedule),
        ("api", CodePipelineTrigger::Other),
    ] {
        assert_eq!(trigger(source), expected, "{source}");
    }
    assert_eq!(
        merge_request_number("refs/merge-requests/12/head"),
        Some(12)
    );
    assert_eq!(merge_request_number("refs/merge-requests/x/head"), None);
    assert_eq!(merge_request_number("main"), None);
}

#[tokio::test]
async fn the_latest_run_comes_with_its_times_and_author() {
    let host = Host::start().await;
    host.get(&at("/pipelines"))
        .query("ref", "main")
        .body(&format!("[{}]", pipeline(9, "success", "main", T10)))
        .await;
    let gitlab = host.gitlab();
    // Its detail cannot be read: the list's answer stands.
    let listed = gitlab.latest_run(&repository(), None).await.unwrap();
    let listed = listed.unwrap();
    assert_eq!(listed.started_at_ms, ms(T10));
    assert_eq!(listed.finished_at_ms, ms("2026-12-01T12:00:00Z"));
    assert_eq!(listed.author, None);

    host.get(&at("/pipelines/9"))
        .body(
            r#"{"id":9,"iid":3,"status":"success","ref":"main","started_at":"2026-12-01T10:01:00Z",
                "finished_at":"2026-12-01T10:05:00Z","updated_at":"2026-12-02T00:00:00Z","user":{"username":"ana"}}"#,
        )
        .await;
    let run = gitlab.latest_run(&repository(), None).await.unwrap();
    let run = run.unwrap();
    assert_eq!(run.started_at_ms, ms("2026-12-01T10:01:00Z"));
    assert_eq!(run.finished_at_ms, ms("2026-12-01T10:05:00Z"));
    assert_eq!(run.author.as_deref(), Some("ana"));
    assert_eq!(run.run_number.as_deref(), Some("3"));

    host.get(&at("/pipelines"))
        .query("ref", "empty")
        .body("[]")
        .await;
    let none = gitlab
        .latest_run(&repository(), Some(&branch("empty")))
        .await;
    assert_eq!(none, Ok(None));
}

#[tokio::test]
async fn the_filters_go_to_gitlab() {
    let host = Host::start().await;
    host.get(&at("/pipelines"))
        .status(200)
        .has_next()
        .body(&format!("[{}]", pipeline(9, "failed", "main", T10)))
        .await;
    let filter = CodeRunFilter {
        reference: Some(branch("main")),
        status: Some(CodeRunStatusFilter::Failed),
        requested_by: Some(user("ana")),
        commit_sha: Some("abc".into()),
    };
    let page = host
        .gitlab()
        .runs(&repository(), &filter, Some("2"))
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.next_cursor.as_deref(), Some("3"));
    let request = &host.requests(&at("/pipelines")).await[0];
    for (name, value) in [
        ("ref", "main"),
        ("status", "failed"),
        ("username", "ana"),
        ("sha", "abc"),
        ("page", "2"),
        ("per_page", "30"),
    ] {
        assert_eq!(query(request, name).as_deref(), Some(value), "{name}");
    }
}

#[tokio::test]
async fn in_progress_is_what_runs_and_what_waits_once_each() {
    let host = Host::start().await;
    host.get(&at("/pipelines"))
        .query("status", "running")
        .body(&format!(
            "[{},{}]",
            pipeline(1, "running", "main", T10),
            pipeline(2, "running", "fix", T10)
        ))
        .await;
    host.get(&at("/pipelines"))
        .query("status", "pending")
        .body(&format!(
            "[{},{}]",
            pipeline(3, "pending", "main", T11),
            pipeline(2, "pending", "fix", T10)
        ))
        .await;
    let filter = CodeRunFilter {
        status: Some(CodeRunStatusFilter::InProgress),
        ..CodeRunFilter::default()
    };
    let page = host.gitlab().runs(&repository(), &filter, None).await;
    let page = page.unwrap();
    let ids: Vec<_> = page.items.iter().map(|run| run.id.as_str()).collect();
    assert_eq!(ids, ["3", "1", "2"]);
    // Their last update is not an end.
    assert!(page.items.iter().all(|run| run.finished_at_ms.is_none()));
    assert_eq!(page.next_cursor, None);
}

#[tokio::test]
async fn a_sync_reads_the_details_of_what_it_shows() {
    let host = Host::start().await;
    host.get(&at("/pipelines"))
        .body(&format!(
            "[{},{},{},{}]",
            pipeline(4, "success", "main", T10),
            // Neither live nor the latest of its branch.
            pipeline(3, "failed", "main", T10),
            pipeline(2, "running", "main", T10),
            pipeline(1, "success", "fix", T10),
        ))
        .await;
    for id in [4, 2] {
        host.get(&at(&format!("/pipelines/{id}")))
            .body(&format!(
                r#"{{"id":{id},"status":"running","started_at":"2026-12-01T10:0{id}:00Z","user":{{"username":"ana"}}}}"#
            ))
            .await;
    }
    // The detail of 1 cannot be read.
    host.get(&at("/pipelines/1")).status(500).mount().await;
    let since = ms("2026-12-01T09:00:00Z").unwrap();
    let gitlab = host.gitlab();
    let runs = gitlab.recent_runs(&repository(), since).await.unwrap();
    let seen: Vec<_> = runs
        .iter()
        .map(|run| (run.id.as_str(), run.author.is_some()))
        .collect();
    assert_eq!(seen, [("4", true), ("2", true), ("3", false), ("1", false)]);
    assert!(host.requests(&at("/pipelines/3")).await.is_empty());
    let request = &host.requests(&at("/pipelines")).await[0];
    let updated_after = query(request, "updated_after");
    assert_eq!(ms(&updated_after.unwrap()), Some(since));
}

#[tokio::test]
async fn a_sync_stops_when_gitlab_limits_it() {
    let host = Host::start().await;
    host.get(&at("/pipelines"))
        .body(&format!("[{}]", pipeline(4, "running", "main", T10)))
        .await;
    host.get(&at("/pipelines/4"))
        .status(429)
        .header("retry-after", "30")
        .mount()
        .await;
    let result = host.gitlab().recent_runs(&repository(), 0).await;
    let limited = CodeHostError::RateLimited {
        retry_after_secs: Some(30),
    };
    assert_eq!(result, Err(limited));
}

#[test]
fn details_are_read_for_ten_at_most_the_live_ones_first() {
    let pipelines: Vec<PipelineWire> = (0..20)
        .map(|id| {
            let status = if id >= 15 { "running" } else { "success" };
            let wire = pipeline(id, status, &format!("branch-{id}"), T10);
            serde_json::from_str(&wire).unwrap()
        })
        .collect();
    assert_eq!(
        needing_details(&pipelines),
        [15, 16, 17, 18, 19, 0, 1, 2, 3, 4]
    );
}

#[tokio::test]
async fn jobs_come_stage_by_stage_the_latest_of_each_name() {
    let host = Host::start().await;
    host.get(&at("/pipelines/9/jobs"))
        .query("include_retried", "true")
        .body(
            r#"[{"id":30,"name":"deploy","stage":"deploy","status":"manual","allow_failure":true},
                {"id":20,"name":"unit","stage":"test","status":"created"},
                {"id":10,"name":"compile","stage":"build","status":"failed"},
                {"id":40,"name":"compile","stage":"build","status":"success",
                 "started_at":"2026-12-01T10:00:00Z","finished_at":"2026-12-01T10:02:00Z",
                 "web_url":"https://gitlab.com/northwind/app/-/jobs/40"}]"#,
        )
        .await;
    host.get(&at("/pipelines/9/bridges"))
        .body(
            r#"[{"id":21,"name":"e2e","stage":"test","status":"success","web_url":"https://gitlab.com/bridge",
                 "downstream_pipeline":{"id":77,"status":"running","web_url":"https://gitlab.com/downstream"}},
                {"id":22,"name":"later","stage":"test","status":"created","downstream_pipeline":null}]"#,
        )
        .await;
    let jobs = host
        .gitlab()
        .jobs(&repository(), &run("9", CodePipelineStatus::Running))
        .await
        .unwrap();
    let names: Vec<_> = jobs.iter().map(|job| job.name.as_str()).collect();
    assert_eq!(names, ["compile", "unit", "e2e", "later", "deploy"]);
    // The retry, which has the higher id, does not move its stage.
    assert_eq!(jobs[0].id, "40");
    assert_eq!(jobs[0].status, CodePipelineStatus::Succeeded);
    assert_eq!(jobs[1].status, CodePipelineStatus::Queued);
    assert_eq!(jobs[1].hold, Some(CodePipelineJobHold::PreviousStage));
    assert_eq!(jobs[2].status, CodePipelineStatus::Running);
    assert_eq!(
        jobs[2].web_url.as_deref(),
        Some("https://gitlab.com/downstream")
    );
    assert_eq!(jobs[4].hold, Some(CodePipelineJobHold::ManualApproval));
    assert!(jobs[4].allows_failure);
    assert!(jobs.iter().all(|job| job.run_id == "9"));
}

#[tokio::test]
async fn jobs_do_not_need_the_bridges() {
    let host = Host::start().await;
    host.get(&at("/pipelines/9/jobs"))
        .body(r#"[{"id":1,"name":"unit","status":"running"}]"#)
        .await;
    let wanted = run("9", CodePipelineStatus::Running);
    let jobs = host.gitlab().jobs(&repository(), &wanted).await.unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].stage, None);
}

#[tokio::test]
async fn a_failed_job_shows_the_end_of_its_log() {
    let host = Host::start().await;
    host.get(&at("/jobs/40/trace"))
        .body("Compiling\nerror: missing symbol\n")
        .await;
    let gitlab = host.gitlab();
    let failed = |id| job(id, "unit", CodePipelineStatus::Failed);
    let log = gitlab.failing_log(&repository(), &failed("40")).await;
    assert!(log.unwrap().unwrap().contains("error: missing symbol"));
    let gone = gitlab.failing_log(&repository(), &failed("41")).await;
    assert_eq!(gone, Ok(None));
}

#[tokio::test]
async fn the_status_of_commits_takes_one_call_with_a_branch() {
    let host = Host::start().await;
    host.get(&at("/pipelines"))
        .body(&format!("[{}]", pipeline(9, "failed", "main", T10)))
        .await;
    let gitlab = host.gitlab();
    let shas = ["abc".to_string(), "def".to_string()];
    let statuses = gitlab
        .commit_statuses(&repository(), &shas, Some(&branch("main")))
        .await
        .unwrap();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].status, CodePipelineStatus::Failed);
    assert_eq!(host.all_requests().await.len(), 1);
    gitlab
        .commit_statuses(&repository(), &shas, None)
        .await
        .unwrap();
    assert_eq!(host.all_requests().await.len(), 3);
    let none = gitlab.commit_statuses(&repository(), &[], None).await;
    assert_eq!(none, Ok(Vec::new()));
    assert_eq!(host.all_requests().await.len(), 3);
}

#[tokio::test]
async fn a_retry_and_a_cancel_stay_in_the_pipeline() {
    let host = Host::start().await;
    host.post(&at("/pipelines/9/retry"))
        .status(201)
        .body("{}")
        .await;
    host.post(&at("/pipelines/9/cancel"))
        .status(403)
        .body(r#"{"message":"403 Forbidden"}"#)
        .await;
    let gitlab = host.gitlab();
    let failed = run("9", CodePipelineStatus::Failed);
    let retried = gitlab.rerun_failed_jobs(&repository(), &failed).await;
    assert_eq!(retried, Ok(()));
    let cancelled = gitlab.cancel(&repository(), &failed).await;
    assert_eq!(cancelled, Err(CodeHostError::MissingScope));
}

#[tokio::test]
async fn running_everything_again_is_a_new_pipeline() {
    let host = Host::start().await;
    host.post(&at("/pipeline"))
        .status(201)
        .body(&pipeline(10, "created", "main", T10))
        .await;
    host.post(&at("/merge_requests/7/pipelines"))
        .status(201)
        .body(&pipeline(11, "created", "refs/merge-requests/7/head", T10))
        .await;
    let gitlab = host.gitlab();
    let mut finished = run("9", CodePipelineStatus::Failed);
    let started = gitlab.rerun(&repository(), &finished).await.unwrap();
    assert_eq!(started.unwrap().id, "10");
    let sent = body(&host.requests(&at("/pipeline")).await[0]);
    assert_eq!(sent, json!({ "ref": "main", "variables": [] }));

    finished.pull_request_number = Some(7);
    let started = gitlab.rerun(&repository(), &finished).await.unwrap();
    assert_eq!(started.unwrap().pull_request_number, Some(7));

    (finished.pull_request_number, finished.branch) = (None, None);
    let refused = gitlab.rerun(&repository(), &finished).await;
    assert!(matches!(
        refused,
        Err(CodeHostError::InvalidArgument { .. })
    ));
}

#[tokio::test]
async fn the_pipeline_is_started_with_variables() {
    let host = Host::start().await;
    host.post(&at("/pipeline"))
        .status(201)
        .body(&pipeline(10, "created", "release/1", T10))
        .await;
    let gitlab = host.gitlab();
    let reference = branch("release/1");
    let workflows = gitlab.workflows(&repository(), &reference).await.unwrap();
    assert_eq!(workflows.len(), 1);
    assert!(workflows[0].accepts_variables && workflows[0].inputs.is_empty());
    let value = |name: &str, value: &str| CodeWorkflowInputValue {
        name: name.into(),
        value: value.into(),
    };
    let inputs = [
        value("TARGET", "beta"),
        value(" ", "ignored"),
        value("EMPTY", ""),
        value("TARGET", "store"),
    ];
    let started = gitlab
        .dispatch(&repository(), &workflows[0], &reference, &inputs)
        .await
        .unwrap();
    assert_eq!(started.unwrap().id, "10");
    let sent = body(&host.requests(&at("/pipeline")).await[0]);
    assert_eq!(
        sent,
        json!({
            "ref": "release/1",
            "variables": [
                { "key": "EMPTY", "value": "" },
                { "key": "TARGET", "value": "store" },
            ],
        })
    );
}

#[tokio::test]
async fn a_pipeline_gitlab_does_not_start_says_why() {
    let host = Host::start().await;
    host.post(&at("/pipeline"))
        .status(400)
        .body(r#"{"message":{"base":["Reference not found"]}}"#)
        .await;
    let result = host
        .gitlab()
        .rerun(&repository(), &run("9", CodePipelineStatus::Failed))
        .await;
    let Err(CodeHostError::Rejected { host_message }) = result else {
        panic!("{result:?}");
    };
    assert!(host_message.unwrap().contains("Reference not found"));
}
