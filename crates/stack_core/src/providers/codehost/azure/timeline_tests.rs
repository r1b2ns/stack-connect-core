use serde_json::{json, Value};

use super::*;
use crate::providers::codehost::model::pipelines::testing::run;
use CodePipelineJobHold::{ManualApproval, PreviousStage};
use CodePipelineStatus::{Failed, Queued, Running, Skipped, Succeeded};

fn records(records: Value) -> Vec<RecordWire> {
    serde_json::from_value(records).unwrap()
}

fn listed(records: Value) -> Vec<CodePipelineJob> {
    jobs(&self::records(records), &run("7", Running))
}

type Row = (
    Option<String>,
    String,
    CodePipelineStatus,
    Option<CodePipelineJobHold>,
    bool,
);

fn rows(jobs: Vec<CodePipelineJob>) -> Vec<Row> {
    jobs.into_iter()
        .map(|job| {
            (
                job.stage,
                job.name,
                job.status,
                job.hold,
                job.is_placeholder,
            )
        })
        .collect()
}

fn row(
    stage: &str,
    name: &str,
    status: CodePipelineStatus,
    hold: Option<CodePipelineJobHold>,
    is_placeholder: bool,
) -> Row {
    (
        Some(stage.into()),
        name.into(),
        status,
        hold,
        is_placeholder,
    )
}

#[test]
fn a_run_is_listed_whole_stage_by_stage() {
    let jobs = listed(json!([
        { "id": "s3", "type": "Stage", "name": "Release", "order": 3, "state": "pending" },
        { "id": "s2", "type": "Stage", "name": "Beta", "order": 2, "state": "pending" },
        { "id": "s1", "type": "Stage", "name": "Build", "order": 1, "state": "completed", "result": "succeeded" },
        { "id": "p1", "parentId": "s1", "type": "Phase", "name": "Android", "order": 1, "state": "completed", "result": "succeeded" },
        { "id": "j1", "parentId": "p1", "type": "Job", "name": "Assemble", "order": 1, "state": "completed", "result": "succeededWithIssues" },
        { "id": "p2", "parentId": "s2", "type": "Phase", "name": "Upload", "order": 1, "state": "pending" },
        { "id": "c2", "parentId": "s2", "type": "Checkpoint", "state": "inProgress" },
        { "id": "a2", "parentId": "c2", "type": "Checkpoint.Approval", "state": "inProgress" },
    ]));
    assert_eq!(
        rows(jobs),
        [
            row("Build", "Assemble", Succeeded, None, false),
            row("Beta", "Upload", Queued, Some(ManualApproval), true),
            row("Release", "Release", Queued, Some(PreviousStage), true),
        ]
    );
}

#[test]
fn what_a_stage_ended_without_is_skipped() {
    let jobs = listed(json!([
        { "id": "s1", "type": "Stage", "name": "Build", "order": 1, "state": "completed", "result": "failed" },
        { "id": "p1", "parentId": "s1", "type": "Phase", "name": "Android", "order": 1, "state": "pending" },
        { "id": "s2", "type": "Stage", "name": "Beta", "order": 2, "state": "completed", "result": "skipped" },
        { "id": "p2", "parentId": "s2", "type": "Phase", "name": "Upload", "order": 1, "state": "completed", "result": "succeeded" },
        { "id": "s3", "type": "Stage", "name": "Live", "order": 3, "state": "inProgress" },
        { "id": "j3", "parentId": "s3", "type": "Job", "name": "Deploy", "order": 1, "state": "pending" },
        { "id": "a3", "parentId": "s3", "type": "Checkpoint.Approval", "state": "completed" },
    ]));
    assert_eq!(
        rows(jobs),
        [
            row("Build", "Android", Skipped, None, true),
            row("Beta", "Upload", Skipped, None, true),
            row("Live", "Deploy", Queued, None, false),
        ]
    );
}

#[test]
fn a_classic_build_has_jobs_and_no_stage() {
    let jobs = listed(json!([
        { "id": "j2", "type": "Job", "name": "Second", "order": 2, "state": "inProgress" },
        { "id": "j1", "type": "Job", "name": "First", "order": 1, "state": "completed", "result": "failed",
          "startTime": "2026-12-01T10:00:00Z", "finishTime": "2026-12-01T10:01:00Z" },
        { "id": "t2", "parentId": "j1", "type": "Task", "name": "Test", "order": 2, "state": "completed",
          "result": "failed", "log": { "id": 12 },
          "issues": [{ "type": "warning", "message": "slow" }, { "type": "error", "message": "2 tests failed" }] },
        { "id": "t1", "parentId": "j1", "type": "Task", "name": "Checkout", "order": 1, "state": "completed",
          "result": "succeeded", "log": null, "issues": null },
    ]));
    assert_eq!(jobs.len(), 2);
    let first = &jobs[0];
    assert_eq!((first.name.as_str(), &first.stage), ("First", &None));
    assert_eq!(
        (first.status, first.raw_status.as_str()),
        (Failed, "failed")
    );
    assert_eq!(first.run_id, "7");
    assert_eq!(
        first.finished_at_ms.unwrap() - first.started_at_ms.unwrap(),
        60_000
    );
    let steps: Vec<_> = first
        .steps
        .iter()
        .map(|step| (step.number, step.name.as_str(), step.status))
        .collect();
    assert_eq!(steps, [(1, "Checkout", Succeeded), (2, "Test", Failed)]);
    assert_eq!(first.steps[1].log_id.as_deref(), Some("12"));
    assert_eq!(first.steps[1].error_messages, ["2 tests failed"]);
    assert_eq!(jobs[1].status, Running);
}

/// What the host answers is not trusted to be a tree.
#[test]
fn records_that_name_each_other_end() {
    let jobs = listed(json!([
        { "id": "a", "parentId": "b", "type": "Job", "name": "A" },
        { "id": "b", "parentId": "a", "type": "Phase", "name": "B" },
        { "id": "c", "parentId": "c", "type": "Job", "name": "C" },
        { "id": "d", "parentId": "gone", "type": "Job" },
    ]));
    let names: Vec<_> = jobs.iter().map(|job| job.name.as_str()).collect();
    assert_eq!(names, ["A", "C", ""]);
}

#[test]
fn the_failed_stages_go_by_their_identifier() {
    let records = records(json!([
        { "id": "3", "type": "Stage", "name": "Release", "order": 3, "result": "failed" },
        { "id": "1", "type": "Stage", "name": "Build all", "identifier": "build", "order": 1, "result": "failed" },
        { "id": "2", "type": "Stage", "name": "Beta", "order": 2, "result": "succeeded" },
        { "id": "4", "type": "Job", "name": "Job", "order": 0, "result": "failed" },
    ]));
    assert_eq!(failed_stages(&records), ["build", "Release"]);
}

#[test]
fn every_state_and_result_has_a_status() {
    use CodePipelineStatus::{Cancelled, Neutral};
    for (state, result, expected) in [
        ("completed", Some("canceled"), Cancelled),
        ("completed", Some("abandoned"), Cancelled),
        ("completed", Some("skipped"), Skipped),
        ("completed", Some("new one"), Neutral),
        ("completed", None, Neutral),
        ("inProgress", None, Running),
        ("pending", None, Queued),
    ] {
        let records = records(json!([{ "id": "1", "state": state, "result": result }]));
        assert_eq!(records[0].status(), expected, "{state} {result:?}");
    }
}
