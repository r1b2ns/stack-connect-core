//! How a run reads from its jobs: what each job is doing, the stages it is
//! made of, how far it got, and one status for several runs.

use std::collections::{HashMap, HashSet};

use crate::providers::codehost::model::count;
use crate::providers::codehost::model::pipelines::{
    CodeCommitStatus, CodePipelineJob, CodePipelineJobHold, CodePipelineRun, CodePipelineStatus,
};

/// The most segments of a run's progress: past it the last ones fold into one.
const MAX_SEGMENTS: usize = 6;

/// What a job of a run is doing: its status, why it is held, and whether the
/// run is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeJobState {
    Succeeded,
    Failed,
    Running,
    /// About to start.
    Queued,
    /// It waits for an earlier stage, or for the jobs it needs.
    Waiting,
    /// It waits for someone to start or approve it.
    Manual,
    /// It never ran and will not: the run is over.
    NotRun,
    Cancelled,
    /// A condition skipped it while the run passed.
    Skipped,
    Neutral,
}

impl CodeJobState {
    fn is_finished(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Skipped | Self::Neutral
        )
    }
}

/// A job and what it is doing.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeRunJob {
    pub job: CodePipelineJob,
    pub state: CodeJobState,
}

/// The jobs of a stage, in the host's order.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeRunStage {
    /// `None` for the jobs of a host without stages (GitHub).
    pub name: Option<String>,
    pub jobs: Vec<CodeRunJob>,
    /// One state for all of it: a failure first (an allowed one does not
    /// count), then what is live, then what waits.
    pub state: CodeJobState,
}

/// The jobs a run's header counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CodeRunJobCount {
    /// The run failed.
    Failed {
        failed: u32,
        total: u32,
    },
    /// The run is live, or was cancelled.
    Finished {
        finished: u32,
        total: u32,
    },
    Total {
        total: u32,
    },
}

/// A run as its detail shows it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeRunOverview {
    /// In order of first appearance.
    pub stages: Vec<CodeRunStage>,
    /// `None` when the run has no job yet.
    pub job_count: Option<CodeRunJobCount>,
    /// The stages where nothing ran, once the run is over.
    pub not_run_stages: Vec<String>,
}

/// One stage of a run's progress, or one job on a host without stages.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeRunSegment {
    /// `None` for the folded tail.
    pub name: Option<String>,
    pub state: CodeJobState,
    /// The job it is at, when that says more than `name`.
    pub job: Option<String>,
    /// How many stages (or jobs) the folded tail holds.
    pub folded_count: Option<u32>,
}

/// How far a live run is, in at most six segments.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeRunProgress {
    pub run_id: String,
    pub segments: Vec<CodeRunSegment>,
    /// Whether the segments are stages; else they are jobs.
    pub is_stages: bool,
    /// The segment the run is at: running, else failed, else waiting for
    /// approval, else the next to start. `None` when all are finished.
    pub current_index: Option<u32>,
    /// Nothing runs and something waits for someone to approve it.
    pub is_awaiting_approval: bool,
}

/// `run` and its `jobs` grouped by stage, with what each one is doing.
#[uniffi::export]
pub fn code_run_overview(run: CodePipelineRun, jobs: Vec<CodePipelineJob>) -> CodeRunOverview {
    overview(&run, jobs)
}

/// How far `run` is, from its `jobs`.
#[uniffi::export]
pub fn code_run_progress(run: CodePipelineRun, jobs: Vec<CodePipelineJob>) -> CodeRunProgress {
    let stages = overview(&run, jobs).stages;
    let is_stages = stages.iter().any(|stage| stage.name.is_some());
    let items: Vec<Item> = if is_stages {
        stages.into_iter().map(Item::from_stage).collect()
    } else {
        stages
            .into_iter()
            .flat_map(|stage| stage.jobs)
            .map(Item::from_job)
            .collect()
    };
    let segments = folded(items);
    let current_index = first_in_order(
        &segments,
        |segment| segment.state,
        &[
            &[CodeJobState::Running],
            &[CodeJobState::Failed],
            &[CodeJobState::Manual],
            &[CodeJobState::Queued, CodeJobState::Waiting],
        ],
    );
    let has = |state| segments.iter().any(|segment| segment.state == state);
    CodeRunProgress {
        run_id: run.id,
        is_stages,
        current_index: current_index.map(count),
        is_awaiting_approval: !has(CodeJobState::Running) && has(CodeJobState::Manual),
        segments,
    }
}

/// One status for several runs, of a commit say: failed first, then live,
/// then the rest. `None` when there is none.
#[uniffi::export]
pub fn code_combined_status(statuses: Vec<CodePipelineStatus>) -> Option<CodePipelineStatus> {
    use CodePipelineStatus::{Cancelled, Failed, Neutral, Queued, Running, Skipped, Succeeded};
    [
        Failed, Running, Queued, Cancelled, Succeeded, Neutral, Skipped,
    ]
    .into_iter()
    .find(|status| statuses.contains(status))
}

/// The latest run of each workflow, latest first.
pub(crate) fn latest_per_workflow(runs: Vec<CodePipelineRun>) -> Vec<CodePipelineRun> {
    let mut runs = runs;
    runs.sort_by_key(|run| std::cmp::Reverse(run.started_at_ms));
    let mut seen = HashSet::new();
    runs.retain(|run| {
        let workflow = run.workflow_id.as_ref().or(run.name.as_ref());
        seen.insert(workflow.unwrap_or(&run.id).clone())
    });
    runs
}

/// The combined status of each commit of `shas` among `runs`, from the latest
/// run of each workflow; commits without runs are left out.
pub(crate) fn statuses_by_commit(
    runs: &[CodePipelineRun],
    shas: &[String],
) -> Vec<CodeCommitStatus> {
    let mut latest: HashMap<(String, &str), &CodePipelineRun> = HashMap::new();
    for run in runs {
        let Some(sha) = run.commit_sha.as_deref() else {
            continue;
        };
        let workflow = run
            .workflow_id
            .as_deref()
            .or(run.name.as_deref())
            .unwrap_or("pipeline");
        latest
            .entry((sha.to_lowercase(), workflow))
            .and_modify(|current| {
                if run.started_at_ms > current.started_at_ms {
                    *current = run;
                }
            })
            .or_insert(run);
    }
    let mut seen = HashSet::new();
    shas.iter()
        .filter(|sha| seen.insert(sha.as_str()))
        .filter_map(|sha| {
            let wanted = sha.to_lowercase();
            let statuses = latest
                .iter()
                .filter(|((sha, _), _)| *sha == wanted)
                .map(|(_, run)| run.status)
                .collect();
            Some(CodeCommitStatus {
                commit_sha: sha.clone(),
                status: code_combined_status(statuses)?,
            })
        })
        .collect()
}

fn state_of(job: &CodePipelineJob, run: &CodePipelineRun) -> CodeJobState {
    let run_is_over = !run.status.is_live();
    let run_did_not_pass = matches!(
        run.status,
        CodePipelineStatus::Failed | CodePipelineStatus::Cancelled
    );
    match job.status {
        CodePipelineStatus::Running => CodeJobState::Running,
        CodePipelineStatus::Queued => match job.hold {
            // It can still be started, even once the run is over.
            Some(CodePipelineJobHold::ManualApproval) => CodeJobState::Manual,
            _ if run_is_over => CodeJobState::NotRun,
            Some(CodePipelineJobHold::PreviousStage) => CodeJobState::Waiting,
            None => CodeJobState::Queued,
        },
        CodePipelineStatus::Succeeded => CodeJobState::Succeeded,
        CodePipelineStatus::Failed => CodeJobState::Failed,
        CodePipelineStatus::Cancelled => CodeJobState::Cancelled,
        CodePipelineStatus::Skipped if run_did_not_pass => CodeJobState::NotRun,
        CodePipelineStatus::Skipped => CodeJobState::Skipped,
        CodePipelineStatus::Neutral => CodeJobState::Neutral,
    }
}

fn overview(run: &CodePipelineRun, jobs: Vec<CodePipelineJob>) -> CodeRunOverview {
    let mut stages: Vec<CodeRunStage> = Vec::new();
    for job in jobs {
        let job = CodeRunJob {
            state: state_of(&job, run),
            job,
        };
        match stages.iter_mut().find(|stage| stage.name == job.job.stage) {
            Some(stage) => stage.jobs.push(job),
            None => stages.push(CodeRunStage {
                name: job.job.stage.clone(),
                state: job.state,
                jobs: vec![job],
            }),
        }
    }
    for stage in &mut stages {
        stage.state = combined_state(stage.jobs.iter());
    }

    let states: Vec<CodeJobState> = stages
        .iter()
        .flat_map(|stage| &stage.jobs)
        .map(|job| job.state)
        .collect();
    let total = count(states.len());
    let job_count = (total > 0).then(|| match run.status {
        CodePipelineStatus::Failed => CodeRunJobCount::Failed {
            failed: count(
                states
                    .iter()
                    .filter(|s| **s == CodeJobState::Failed)
                    .count(),
            ),
            total,
        },
        CodePipelineStatus::Running
        | CodePipelineStatus::Queued
        | CodePipelineStatus::Cancelled => CodeRunJobCount::Finished {
            finished: count(states.iter().filter(|state| state.is_finished()).count()),
            total,
        },
        CodePipelineStatus::Succeeded
        | CodePipelineStatus::Skipped
        | CodePipelineStatus::Neutral => CodeRunJobCount::Total { total },
    });
    let not_run_stages = stages
        .iter()
        .filter(|stage| !run.status.is_live() && stage.state == CodeJobState::NotRun)
        .filter_map(|stage| stage.name.clone())
        .collect();
    CodeRunOverview {
        stages,
        job_count,
        not_run_stages,
    }
}

/// One state for several jobs (see [`CodeRunStage::state`]).
fn combined_state<'a>(jobs: impl Iterator<Item = &'a CodeRunJob>) -> CodeJobState {
    use CodeJobState::{
        Cancelled, Failed, Manual, Neutral, NotRun, Queued, Running, Skipped, Succeeded, Waiting,
    };
    let states: Vec<CodeJobState> = jobs
        .map(|job| match job.state {
            Failed if job.job.allows_failure => Neutral,
            state => state,
        })
        .collect();
    let first_of = |order: &[CodeJobState]| order.iter().find(|s| states.contains(s)).copied();
    if states.is_empty() {
        return Neutral;
    }
    if let Some(state) = first_of(&[Failed, Running, Queued, Waiting, Manual]) {
        return state;
    }
    if states.iter().all(|state| *state == NotRun) {
        return NotRun;
    }
    first_of(&[Cancelled, Succeeded, Neutral]).unwrap_or(Skipped)
}

/// The index of the first of `items` in one of the states of the first group
/// of `order` that has any.
fn first_in_order<T>(
    items: &[T],
    state: impl Fn(&T) -> CodeJobState,
    order: &[&[CodeJobState]],
) -> Option<usize> {
    order
        .iter()
        .find_map(|wanted| items.iter().position(|item| wanted.contains(&state(item))))
}

/// The name of the job a segment is at: running, else waiting for approval,
/// else failed, else the next to start.
fn active_job(jobs: &[CodeRunJob]) -> Option<String> {
    first_in_order(
        jobs,
        |job| job.state,
        &[
            &[CodeJobState::Running],
            &[CodeJobState::Manual],
            &[CodeJobState::Failed],
            &[CodeJobState::Queued, CodeJobState::Waiting],
        ],
    )
    .map(|index| jobs[index].job.name.clone())
}

/// A segment before folding, with its jobs.
struct Item {
    name: String,
    jobs: Vec<CodeRunJob>,
    state: CodeJobState,
    job: Option<String>,
}

impl Item {
    fn from_stage(stage: CodeRunStage) -> Self {
        let name = stage
            .name
            .or_else(|| stage.jobs.first().map(|job| job.job.name.clone()))
            .unwrap_or_default();
        Self {
            job: active_job(&stage.jobs).filter(|job| *job != name),
            name,
            jobs: stage.jobs,
            state: stage.state,
        }
    }

    fn from_job(job: CodeRunJob) -> Self {
        Self {
            name: job.job.name.clone(),
            state: job.state,
            jobs: vec![job],
            job: None,
        }
    }
}

fn folded(mut items: Vec<Item>) -> Vec<CodeRunSegment> {
    let tail = if items.len() > MAX_SEGMENTS {
        items.split_off(MAX_SEGMENTS - 1)
    } else {
        Vec::new()
    };
    let mut segments: Vec<CodeRunSegment> = items
        .into_iter()
        .map(|item| CodeRunSegment {
            name: Some(item.name),
            state: item.state,
            job: item.job,
            folded_count: None,
        })
        .collect();
    if !tail.is_empty() {
        let folded_count = count(tail.len());
        let jobs: Vec<CodeRunJob> = tail.into_iter().flat_map(|item| item.jobs).collect();
        segments.push(CodeRunSegment {
            name: None,
            state: combined_state(jobs.iter()),
            job: active_job(&jobs),
            folded_count: Some(folded_count),
        });
    }
    segments
}

#[cfg(test)]
#[path = "runs_tests.rs"]
mod tests;
