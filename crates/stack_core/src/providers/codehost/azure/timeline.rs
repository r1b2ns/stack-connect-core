//! The timeline of a build: its stages, phases, jobs and steps as one flat
//! list of records, each naming its parent.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;

use crate::providers::codehost::date;
use crate::providers::codehost::model::pipelines::{
    CodePipelineJob, CodePipelineJobHold, CodePipelineRun, CodePipelineStatus, CodePipelineStep,
};

/// Stage, phase and job, with room for more. A record that names itself, or a
/// loop, ends the walk.
const MAX_ANCESTORS: usize = 8;

#[derive(Default, Deserialize)]
pub(super) struct TimelineWire {
    #[serde(default)]
    pub(super) records: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RecordWire {
    id: String,
    parent_id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    name: Option<String>,
    /// How the API names a stage; `name` is what people see.
    identifier: Option<String>,
    order: Option<i64>,
    state: Option<String>,
    result: Option<String>,
    start_time: Option<String>,
    finish_time: Option<String>,
    log: Option<LogRefWire>,
    issues: Option<Vec<IssueWire>>,
}

#[derive(Debug, Clone, Deserialize)]
struct LogRefWire {
    id: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
struct IssueWire {
    #[serde(rename = "type")]
    kind: Option<String>,
    message: Option<String>,
}

impl RecordWire {
    fn is(&self, kind: &str) -> bool {
        self.kind.as_deref() == Some(kind)
    }

    fn status(&self) -> CodePipelineStatus {
        match self.state.as_deref() {
            Some("completed") => match self.result.as_deref() {
                Some("succeeded" | "succeededWithIssues") => CodePipelineStatus::Succeeded,
                Some("failed") => CodePipelineStatus::Failed,
                Some("canceled" | "abandoned") => CodePipelineStatus::Cancelled,
                Some("skipped") => CodePipelineStatus::Skipped,
                _ => CodePipelineStatus::Neutral,
            },
            Some("inProgress") => CodePipelineStatus::Running,
            _ => CodePipelineStatus::Queued,
        }
    }
}

/// How the API names the stages that failed, in order.
pub(super) fn failed_stages(records: &[RecordWire]) -> Vec<String> {
    let mut stages: Vec<&RecordWire> = records
        .iter()
        .filter(|record| record.is("Stage") && record.result.as_deref() == Some("failed"))
        .collect();
    stages.sort_by_key(|stage| stage.order);
    stages
        .into_iter()
        .filter_map(|stage| stage.identifier.clone().or_else(|| stage.name.clone()))
        .collect()
}

/// The jobs of `run`, all of it: stage by stage and, in each, phase by phase,
/// with their tasks as steps. A phase without a job yet and a stage without
/// either (not started) are placeholders. A build without stages (a classic
/// one) has its jobs in order.
pub(super) fn jobs(records: &[RecordWire], run: &CodePipelineRun) -> Vec<CodePipelineJob> {
    let tree = Tree::new(records);
    let mut listed = HashSet::new();
    let mut jobs = Vec::new();
    for stage in tree.of_kind("Stage") {
        let stage_jobs = tree.in_stage("Job", stage);
        let context = Stage {
            record: stage,
            awaits_approval: tree
                .in_stage("Checkpoint.Approval", stage)
                .iter()
                .any(|check| check.state.as_deref() != Some("completed")),
        };
        let before = jobs.len();
        let phases = tree.in_stage("Phase", stage);
        for phase in &phases {
            let mut of_phase = stage_jobs
                .iter()
                .filter(|job| job.parent_id.as_ref() == Some(&phase.id))
                .peekable();
            if of_phase.peek().is_none() {
                jobs.push(placeholder(phase, &context, run));
            }
            jobs.extend(of_phase.map(|job| tree.job(job, Some(&context), run)));
        }
        let is_in_phase = |job: &RecordWire| {
            phases
                .iter()
                .any(|phase| job.parent_id.as_ref() == Some(&phase.id))
        };
        jobs.extend(
            stage_jobs
                .iter()
                .filter(|job| !is_in_phase(job))
                .map(|job| tree.job(job, Some(&context), run)),
        );
        if jobs.len() == before {
            jobs.push(placeholder(stage, &context, run));
        }
        listed.extend(stage_jobs.iter().map(|job| job.id.as_str()));
    }
    // Without a stage: all of them on a classic build.
    jobs.extend(
        tree.of_kind("Job")
            .into_iter()
            .filter(|job| !listed.contains(job.id.as_str()))
            .map(|job| tree.job(job, None, run)),
    );
    jobs
}

struct Tree<'a> {
    records: &'a [RecordWire],
    by_id: HashMap<&'a str, &'a RecordWire>,
}

/// The stage a job is in.
struct Stage<'a> {
    record: &'a RecordWire,
    /// One of its approvals is open.
    awaits_approval: bool,
}

impl<'a> Tree<'a> {
    fn new(records: &'a [RecordWire]) -> Self {
        Self {
            records,
            by_id: records
                .iter()
                .map(|record| (record.id.as_str(), record))
                .collect(),
        }
    }

    /// The records of `kind`, in order.
    fn of_kind(&self, kind: &str) -> Vec<&'a RecordWire> {
        let mut records: Vec<&RecordWire> = self
            .records
            .iter()
            .filter(|record| record.is(kind))
            .collect();
        records.sort_by_key(|record| record.order.unwrap_or(0));
        records
    }

    fn in_stage(&self, kind: &str, stage: &RecordWire) -> Vec<&'a RecordWire> {
        let mut records = self.of_kind(kind);
        records.retain(|record| self.stage_of(record).is_some_and(|it| it.id == stage.id));
        records
    }

    fn stage_of(&self, record: &RecordWire) -> Option<&'a RecordWire> {
        let parent = |record: &RecordWire| self.by_id.get(record.parent_id.as_deref()?).copied();
        std::iter::successors(parent(record), |record| parent(record))
            .take(MAX_ANCESTORS)
            .find(|record| record.is("Stage"))
    }

    fn job(
        &self,
        record: &RecordWire,
        stage: Option<&Stage<'_>>,
        run: &CodePipelineRun,
    ) -> CodePipelineJob {
        let steps = self
            .of_kind("Task")
            .into_iter()
            .filter(|task| task.parent_id.as_ref() == Some(&record.id))
            .map(step)
            .collect();
        CodePipelineJob {
            steps,
            ..job(record, stage, run)
        }
    }
}

fn step(task: &RecordWire) -> CodePipelineStep {
    CodePipelineStep {
        number: task.order.unwrap_or(0),
        name: task.name.clone().unwrap_or_default(),
        status: task.status(),
        log_id: task
            .log
            .as_ref()
            .and_then(|log| log.id)
            .map(|id| id.to_string()),
        error_messages: task
            .issues
            .iter()
            .flatten()
            .filter(|issue| issue.kind.as_deref() == Some("error"))
            .filter_map(|issue| issue.message.clone())
            .collect(),
    }
}

fn placeholder(record: &RecordWire, stage: &Stage<'_>, run: &CodePipelineRun) -> CodePipelineJob {
    CodePipelineJob {
        is_placeholder: true,
        ..job(record, Some(stage), run)
    }
}

/// `record` as a job without its steps.
fn job(record: &RecordWire, stage: Option<&Stage<'_>>, run: &CodePipelineRun) -> CodePipelineJob {
    let stage_name = stage.and_then(|stage| stage.record.name.clone());
    let (status, hold) = standing(record, stage);
    CodePipelineJob {
        id: record.id.clone(),
        run_id: run.id.clone(),
        name: record
            .name
            .clone()
            .or_else(|| stage_name.clone())
            .unwrap_or_default(),
        stage: stage_name,
        status,
        raw_status: record
            .result
            .clone()
            .or_else(|| record.state.clone())
            .unwrap_or_default(),
        started_at_ms: date::parse_ms(record.start_time.as_deref()),
        finished_at_ms: date::parse_ms(record.finish_time.as_deref()),
        web_url: run.web_url.clone(),
        steps: Vec::new(),
        allows_failure: false,
        hold,
        waits_for: Vec::new(),
        is_placeholder: false,
        attempt: None,
    }
}

/// Where `record` is within its stage: skipped with it, or when the stage
/// ended before it; a queued one says what it waits for.
fn standing(
    record: &RecordWire,
    stage: Option<&Stage<'_>>,
) -> (CodePipelineStatus, Option<CodePipelineJobHold>) {
    let status = record.status();
    let Some(stage) = stage else {
        return (status, None);
    };
    let stage_status = stage.record.status();
    if stage_status == CodePipelineStatus::Skipped || (status.is_live() && !stage_status.is_live())
    {
        return (CodePipelineStatus::Skipped, None);
    }
    let hold = match (status, stage_status) {
        (CodePipelineStatus::Queued, _) if stage.awaits_approval => {
            Some(CodePipelineJobHold::ManualApproval)
        }
        (CodePipelineStatus::Queued, CodePipelineStatus::Queued) => {
            Some(CodePipelineJobHold::PreviousStage)
        }
        _ => None,
    };
    (status, hold)
}

#[cfg(test)]
#[path = "timeline_tests.rs"]
mod tests;
