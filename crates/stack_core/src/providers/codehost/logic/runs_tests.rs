use super::*;
use crate::providers::codehost::model::pipelines::testing;
use CodePipelineJobHold::{ManualApproval, PreviousStage};
use CodePipelineStatus as Status;

fn run(status: Status) -> CodePipelineRun {
    testing::run("r", status)
}

fn job(name: &str, stage: Option<&str>, status: Status) -> CodePipelineJob {
    CodePipelineJob {
        stage: stage.map(str::to_string),
        ..testing::job(name, name, status)
    }
}

fn held(name: &str, stage: &str, hold: CodePipelineJobHold) -> CodePipelineJob {
    CodePipelineJob {
        hold: Some(hold),
        ..job(name, Some(stage), Status::Queued)
    }
}

fn state(job: CodePipelineJob, run_status: Status) -> CodeJobState {
    state_of(&job, &run(run_status))
}

#[test]
fn a_job_of_a_live_run_says_what_it_waits_for() {
    for (job, expected) in [
        (job("a", None, Status::Queued), CodeJobState::Queued),
        (held("a", "s", PreviousStage), CodeJobState::Waiting),
        (held("a", "s", ManualApproval), CodeJobState::Manual),
        (job("a", None, Status::Running), CodeJobState::Running),
        (job("a", None, Status::Skipped), CodeJobState::Skipped),
        (job("a", None, Status::Neutral), CodeJobState::Neutral),
    ] {
        assert_eq!(state(job, Status::Running), expected);
    }
}

#[test]
fn a_job_of_a_finished_run_may_not_have_run() {
    use CodeJobState::{Cancelled, Manual, NotRun, Skipped};
    assert_eq!(
        state(job("a", None, Status::Skipped), Status::Failed),
        NotRun
    );
    assert_eq!(state(held("a", "s", PreviousStage), Status::Failed), NotRun);
    assert_eq!(
        state(held("a", "s", ManualApproval), Status::Failed),
        Manual
    );
    assert_eq!(
        state(job("a", None, Status::Cancelled), Status::Cancelled),
        Cancelled
    );
    assert_eq!(
        state(job("a", None, Status::Skipped), Status::Succeeded),
        Skipped
    );
}

#[test]
fn a_failed_run_says_which_stages_did_not_run() {
    let overview = code_run_overview(
        run(Status::Failed),
        vec![
            job("build", Some("Build"), Status::Succeeded),
            job("lint", Some("Build"), Status::Succeeded),
            job("unit", Some("Test"), Status::Succeeded),
            job("phone", Some("Test"), Status::Failed),
            job("tablet", Some("Test"), Status::Failed),
            job("archive", Some("Deploy"), Status::Skipped),
            job("notify", Some("Deploy"), Status::Skipped),
        ],
    );
    let stages: Vec<_> = overview
        .stages
        .iter()
        .map(|stage| (stage.name.as_deref().unwrap(), stage.state))
        .collect();
    assert_eq!(
        stages,
        [
            ("Build", CodeJobState::Succeeded),
            ("Test", CodeJobState::Failed),
            ("Deploy", CodeJobState::NotRun)
        ]
    );
    assert_eq!(
        overview.job_count,
        Some(CodeRunJobCount::Failed {
            failed: 2,
            total: 7
        })
    );
    assert_eq!(overview.not_run_stages, ["Deploy"]);
}

#[test]
fn a_live_run_counts_its_finished_jobs() {
    let overview = code_run_overview(
        run(Status::Running),
        vec![
            job("build", Some("Build"), Status::Succeeded),
            job("unit", Some("Test"), Status::Running),
            job("ui", Some("Test"), Status::Queued),
            held("upload", "Deploy", PreviousStage),
            held("promote", "Deploy", ManualApproval),
            held("release", "Release", ManualApproval),
        ],
    );
    let states: Vec<_> = overview.stages.iter().map(|stage| stage.state).collect();
    use CodeJobState::{Manual, Running, Succeeded, Waiting};
    assert_eq!(states, [Succeeded, Running, Waiting, Manual]);
    assert_eq!(
        overview.job_count,
        Some(CodeRunJobCount::Finished {
            finished: 1,
            total: 6
        })
    );
    assert!(overview.not_run_stages.is_empty());
}

#[test]
fn stages_keep_their_first_place_and_jobs_without_one_share_a_group() {
    let overview = code_run_overview(
        run(Status::Succeeded),
        vec![
            job("a", Some("test"), Status::Succeeded),
            job("b", Some("build"), Status::Succeeded),
            job("c", Some("test"), Status::Succeeded),
        ],
    );
    let names: Vec<_> = overview.stages.iter().map(|s| s.jobs.len()).collect();
    assert_eq!(names, [2, 1]);
    assert_eq!(
        overview.job_count,
        Some(CodeRunJobCount::Total { total: 3 })
    );

    let flat = code_run_overview(
        run(Status::Running),
        vec![
            job("a", None, Status::Running),
            job("b", None, Status::Queued),
        ],
    );
    assert_eq!(flat.stages.len(), 1);
    assert_eq!(flat.stages[0].name, None);
    assert_eq!(
        code_run_overview(run(Status::Queued), vec![]).job_count,
        None
    );
}

#[test]
fn a_stage_is_as_its_most_telling_job() {
    let stage = |jobs, status| code_run_overview(run(status), jobs).stages[0].state;
    let allowed = CodePipelineJob {
        allows_failure: true,
        ..job("a", Some("s"), Status::Failed)
    };
    let passed = job("b", Some("s"), Status::Succeeded);
    assert_eq!(
        stage(vec![allowed, passed.clone()], Status::Succeeded),
        CodeJobState::Succeeded
    );
    let skipped = job("a", Some("s"), Status::Skipped);
    assert_eq!(
        stage(vec![skipped], Status::Succeeded),
        CodeJobState::Skipped
    );
    let cancelled = job("a", Some("s"), Status::Cancelled);
    assert_eq!(
        stage(vec![cancelled, passed], Status::Cancelled),
        CodeJobState::Cancelled
    );
}

#[test]
fn progress_has_a_segment_per_stage_with_the_job_it_is_at() {
    let progress = code_run_progress(
        run(Status::Running),
        vec![
            job("build", Some("Build"), Status::Succeeded),
            job("ui tests", Some("Test"), Status::Running),
            held("upload", "Deploy", PreviousStage),
        ],
    );
    assert!(progress.is_stages && !progress.is_awaiting_approval);
    assert_eq!(progress.current_index, Some(1));
    assert_eq!(progress.segments[1].job.as_deref(), Some("ui tests"));
    assert_eq!(progress.segments[0].job, None);
}

#[test]
fn progress_folds_its_tail() {
    let mut jobs: Vec<_> = (0..5)
        .map(|n| job(&format!("job {n}"), None, Status::Succeeded))
        .collect();
    jobs.push(job("job 5", None, Status::Running));
    let six = code_run_progress(run(Status::Running), jobs.clone());
    assert_eq!(six.segments.len(), 6);
    assert_eq!(six.segments[5].folded_count, None);

    jobs.push(job("job 6", None, Status::Queued));
    let seven = code_run_progress(run(Status::Running), jobs);
    assert_eq!(seven.segments.len(), 6);
    let tail = &seven.segments[5];
    assert_eq!((tail.name.as_deref(), tail.folded_count), (None, Some(2)));
    assert_eq!(tail.state, CodeJobState::Running);
    assert_eq!(tail.job.as_deref(), Some("job 5"));
    assert!(!seven.is_stages);
}

#[test]
fn a_run_with_only_a_manual_job_left_awaits_approval() {
    let progress = code_run_progress(
        run(Status::Running),
        vec![
            job("build", Some("Build"), Status::Succeeded),
            held("deploy", "Deploy", ManualApproval),
        ],
    );
    assert!(progress.is_awaiting_approval);
    assert_eq!(progress.current_index, Some(1));
}

#[test]
fn the_worst_status_wins() {
    use Status::{Cancelled, Failed, Queued, Running, Skipped, Succeeded};
    assert_eq!(
        code_combined_status(vec![Succeeded, Running, Failed]),
        Some(Failed)
    );
    assert_eq!(code_combined_status(vec![Queued, Succeeded]), Some(Queued));
    assert_eq!(
        code_combined_status(vec![Succeeded, Cancelled]),
        Some(Cancelled)
    );
    assert_eq!(code_combined_status(vec![Skipped]), Some(Skipped));
    assert_eq!(code_combined_status(vec![]), None);
}

#[test]
fn a_commit_takes_the_latest_run_of_each_workflow() {
    let of = |workflow: &str, sha: &str, started, status| CodePipelineRun {
        workflow_id: Some(workflow.into()),
        commit_sha: Some(sha.into()),
        started_at_ms: Some(started),
        ..run(status)
    };
    let runs = [
        of("ci", "AAA", 2, Status::Succeeded),
        of("ci", "aaa", 1, Status::Failed),
        of("lint", "aaa", 1, Status::Succeeded),
        of("ci", "bbb", 1, Status::Failed),
    ];
    let shas = ["aaa".to_string(), "bbb".into(), "ccc".into(), "aaa".into()];
    let statuses: Vec<_> = statuses_by_commit(&runs, &shas)
        .into_iter()
        .map(|status| (status.commit_sha, status.status))
        .collect();
    assert_eq!(
        statuses,
        [
            ("aaa".to_string(), Status::Succeeded),
            ("bbb".to_string(), Status::Failed)
        ]
    );
}
