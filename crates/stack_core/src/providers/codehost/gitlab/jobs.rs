//! The jobs of a pipeline, in the order they run.

use std::collections::HashMap;

use serde::Deserialize;

use super::pipelines::status;
use crate::providers::codehost::date;
use crate::providers::codehost::model::pipelines::{
    CodePipelineJob, CodePipelineJobHold, CodePipelineStatus,
};
use crate::providers::codehost::model::web_url;

#[derive(Deserialize)]
pub(super) struct JobWire {
    id: i64,
    name: String,
    stage: Option<String>,
    status: String,
    started_at: Option<String>,
    finished_at: Option<String>,
    web_url: Option<String>,
    allow_failure: Option<bool>,
}

/// A job that starts a child pipeline, or one of another project.
#[derive(Deserialize)]
pub(super) struct BridgeWire {
    #[serde(flatten)]
    job: JobWire,
    downstream_pipeline: Option<DownstreamWire>,
}

#[derive(Deserialize)]
struct DownstreamWire {
    status: Option<String>,
    web_url: Option<String>,
}

impl JobWire {
    /// Its id, which orders it, and the job.
    fn into_job(self, run_id: &str) -> (i64, CodePipelineJob) {
        // One not started yet says why.
        let (status, hold) = match self.status.as_str() {
            "created" => (
                CodePipelineStatus::Queued,
                Some(CodePipelineJobHold::PreviousStage),
            ),
            "manual" => (
                CodePipelineStatus::Queued,
                Some(CodePipelineJobHold::ManualApproval),
            ),
            other => (status(other), None),
        };
        let job = CodePipelineJob {
            id: self.id.to_string(),
            run_id: run_id.to_string(),
            name: self.name,
            stage: self.stage,
            status,
            raw_status: self.status,
            started_at_ms: date::parse_ms(self.started_at.as_deref()),
            finished_at_ms: date::parse_ms(self.finished_at.as_deref()),
            web_url: web_url(self.web_url.as_deref()),
            steps: Vec::new(),
            allows_failure: self.allow_failure.unwrap_or(false),
            hold,
            waits_for: Vec::new(),
            is_placeholder: false,
            attempt: None,
        };
        (self.id, job)
    }
}

impl BridgeWire {
    /// The pipeline it started says how it goes, once there is one.
    fn into_job(self, run_id: &str) -> (i64, CodePipelineJob) {
        let mut job = self.job;
        if let Some(downstream) = self.downstream_pipeline {
            job.status = downstream.status.unwrap_or(job.status);
            job.web_url = web_url(downstream.web_url.as_deref()).or(job.web_url);
        }
        job.into_job(run_id)
    }
}

/// `jobs` (retried ones included) and `bridges`, stage by stage, the latest
/// of each name.
///
/// The API gives stages no order. Jobs are created stage by stage with the
/// pipeline, so the lowest id of a stage tells its place; a retry gets a new,
/// higher id, which is why the retried ones count for the order.
pub(super) fn in_run_order(
    jobs: Vec<JobWire>,
    bridges: Vec<BridgeWire>,
    run_id: &str,
) -> Vec<CodePipelineJob> {
    let mut stages: HashMap<Option<String>, i64> = HashMap::new();
    let mut latest: HashMap<(Option<String>, String), (i64, CodePipelineJob)> = HashMap::new();
    let bridges = bridges.into_iter().map(|bridge| bridge.into_job(run_id));
    for (id, job) in jobs
        .into_iter()
        .map(|job| job.into_job(run_id))
        .chain(bridges)
    {
        stages
            .entry(job.stage.clone())
            .and_modify(|first| *first = id.min(*first))
            .or_insert(id);
        let key = (job.stage.clone(), job.name.clone());
        if latest.get(&key).is_none_or(|(current, _)| *current < id) {
            latest.insert(key, (id, job));
        }
    }
    let mut ordered: Vec<(i64, CodePipelineJob)> = latest.into_values().collect();
    ordered.sort_by_key(|(id, job)| (stages.get(&job.stage).copied(), *id));
    ordered.into_iter().map(|(_, job)| job).collect()
}
