//! Pipelines: reading, retrying, cancelling and starting them, and their logs.
//!
//! A write takes the `api` scope and the Developer role.

use std::collections::{BTreeMap, HashSet};

use reqwest::Method;
use serde::Deserialize;
use serde_json::json;

use super::jobs::{self, BridgeWire, JobWire};
use super::{next_cursor, page_number, page_url, GitLab, FULL_PAGE};
use crate::logging::{self, target};
use crate::providers::codehost::areas::pipelines::PipelinesApi;
use crate::providers::codehost::concurrency::join_all;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{segment, MAX_PAGES};
use crate::providers::codehost::logic::log_excerpt::code_log_excerpt;
use crate::providers::codehost::logic::runs::statuses_by_commit;
use crate::providers::codehost::model::history::CodeRef;
use crate::providers::codehost::model::pipelines::{
    CodeCommitStatus, CodePipelineJob, CodePipelineRun, CodePipelineRunPage, CodePipelineStatus,
    CodePipelineTrigger, CodeRunFilter, CodeRunStatusFilter, CodeWorkflow, CodeWorkflowInputValue,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{non_blank, web_url};

const RUNS_PER_PAGE: &str = "30";
/// Commits whose pipelines are read one by one, when they share no branch.
const COMMIT_LOOKUPS: usize = 10;
/// Pipelines whose times and author a sync reads: the list has neither.
const DETAIL_LOOKUPS: usize = 10;
/// A project has one pipeline to start: this is its id as a workflow.
const PIPELINE_WORKFLOW: &str = "pipeline";
const PIPELINE_FILE: &str = ".gitlab-ci.yml";

#[async_trait::async_trait]
impl PipelinesApi for GitLab {
    async fn latest_run(
        &self,
        repository: &CodeHostRepository,
        reference: Option<&CodeRef>,
    ) -> Result<Option<CodePipelineRun>> {
        let mut query = vec![("order_by", "id"), ("sort", "desc"), ("per_page", "1")];
        let branch = reference
            .map(|reference| reference.name.as_str())
            .or(repository.default_branch.as_deref());
        query.extend(branch.map(|branch| ("ref", branch)));
        let Some(latest) = self.pipelines(repository, &query).await?.into_iter().next() else {
            return Ok(None);
        };
        // Its times and author are only in its own answer.
        let detail = self.run(repository, &latest.id.to_string()).await;
        Ok(Some(match detail {
            Ok(Some(run)) => run,
            _ => latest.into(),
        }))
    }

    /// The list has no author: "started by me" is asked for by username.
    async fn runs(
        &self,
        repository: &CodeHostRepository,
        filter: &CodeRunFilter,
        cursor: Option<&str>,
    ) -> Result<CodePipelineRunPage> {
        let mut query = vec![("order_by", "id"), ("sort", "desc")];
        if let Some(reference) = &filter.reference {
            query.push(("ref", reference.name.as_str()));
        }
        if let Some(user) = &filter.requested_by {
            query.push(("username", user.login.as_str()));
        }
        if let Some(sha) = &filter.commit_sha {
            query.push(("sha", sha.as_str()));
        }
        match filter.status {
            Some(CodeRunStatusFilter::InProgress) => {
                return self.runs_in_progress(repository, &query).await
            }
            Some(CodeRunStatusFilter::Failed) => query.push(("status", "failed")),
            None => {}
        }

        let page = page_number(cursor);
        let page_text = page.to_string();
        query.extend([("per_page", RUNS_PER_PAGE), ("page", page_text.as_str())]);
        let answer = self
            .http
            .get(self.project_url(repository, "/pipelines", &query)?)
            .await?;
        let pipelines: Vec<PipelineWire> = answer.json()?;
        Ok(CodePipelineRunPage {
            items: pipelines.into_iter().map(Into::into).collect(),
            next_cursor: next_cursor(&answer, page),
        })
    }

    /// Those updated since: a long one that started before is among them. The
    /// live ones and the latest of each branch come with their times and
    /// author, at most 10; the others with what the list says.
    async fn recent_runs(
        &self,
        repository: &CodeHostRepository,
        since_ms: i64,
    ) -> Result<Vec<CodePipelineRun>> {
        let query = [
            ("updated_after", &*date::to_iso8601(since_ms)),
            ("order_by", "updated_at"),
            ("sort", "desc"),
            ("per_page", FULL_PAGE),
        ];
        let pipelines = self.pipelines(repository, &query).await?;
        let detailed = needing_details(&pipelines);
        let details = detailed.iter().map(|id| async move {
            let detail = self.run(repository, &id.to_string()).await;
            (*id, detail)
        });
        let mut runs: Vec<CodePipelineRun> = pipelines.into_iter().map(Into::into).collect();
        for (id, detail) in join_all(details).await {
            match detail {
                Ok(Some(detail)) => {
                    let id = id.to_string();
                    if let Some(run) = runs.iter_mut().find(|run| run.id == id) {
                        *run = detail;
                    }
                }
                Err(error @ CodeHostError::RateLimited { .. }) => return Err(error),
                // The list's own dates stand for them.
                Ok(None) | Err(_) => {}
            }
        }
        runs.sort_by_key(|run| std::cmp::Reverse(run.started_at_ms));
        Ok(runs)
    }

    async fn run(
        &self,
        repository: &CodeHostRepository,
        id: &str,
    ) -> Result<Option<CodePipelineRun>> {
        let url = self.project_url(repository, &pipeline_path(id, ""), &[])?;
        match self.http.get_json::<PipelineWire>(url).await {
            Ok(pipeline) => Ok(Some(pipeline.into())),
            Err(CodeHostError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Every job, those not started included, stage by stage. The jobs that
    /// start another pipeline (bridges) come with that pipeline's status, when
    /// they can be read.
    async fn jobs(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Result<Vec<CodePipelineJob>> {
        let jobs_url = self.project_url(
            repository,
            &pipeline_path(&run.id, "/jobs"),
            &[("per_page", FULL_PAGE), ("include_retried", "true")],
        )?;
        let bridges_url = self.project_url(
            repository,
            &pipeline_path(&run.id, "/bridges"),
            &[("per_page", FULL_PAGE)],
        )?;
        let (jobs, bridges) = tokio::join!(
            self.http.get_all::<JobWire>(jobs_url, MAX_PAGES),
            self.http.get_all::<BridgeWire>(bridges_url, MAX_PAGES),
        );
        let bridges = bridges.unwrap_or_else(|error| {
            logging::debug(target::CODE_HOST, || {
                format!("gitlab: the bridges of a pipeline could not be read: {error}")
            });
            Vec::new()
        });
        Ok(jobs::in_run_order(jobs?, bridges, &run.id))
    }

    /// The end of the job's log: GitLab's jobs have no steps.
    async fn failing_log(
        &self,
        repository: &CodeHostRepository,
        job: &CodePipelineJob,
    ) -> Result<Option<String>> {
        let path = format!("/jobs/{}/trace", segment(&job.id));
        let url = self.project_url(repository, &path, &[])?;
        match self.http.get_log(url).await {
            Ok(bytes) => Ok(code_log_excerpt(
                String::from_utf8_lossy(&bytes).into_owned(),
            )),
            Err(CodeHostError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn commit_statuses(
        &self,
        repository: &CodeHostRepository,
        shas: &[String],
        reference: Option<&CodeRef>,
    ) -> Result<Vec<CodeCommitStatus>> {
        if shas.is_empty() {
            return Ok(Vec::new());
        }
        let pipelines = if let Some(reference) = reference {
            let query = [("ref", reference.name.as_str()), ("per_page", FULL_PAGE)];
            self.pipelines(repository, &query).await?
        } else {
            let lookups = shas.iter().take(COMMIT_LOOKUPS).map(|sha| async move {
                self.pipelines(repository, &[("sha", sha), ("per_page", "20")])
                    .await
            });
            let answers: Result<Vec<_>> = join_all(lookups).await.into_iter().collect();
            answers?.into_iter().flatten().collect()
        };
        let runs: Vec<CodePipelineRun> = pipelines.into_iter().map(Into::into).collect();
        Ok(statuses_by_commit(&runs, shas))
    }

    /// In the same pipeline; the cancelled ones too.
    async fn rerun_failed_jobs(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Result<()> {
        let path = pipeline_path(&run.id, "/retry");
        self.write(Method::POST, repository, &path, None).await?;
        Ok(())
    }

    /// Another pipeline: of the merge request it ran for, else on its branch.
    async fn rerun(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Result<Option<CodePipelineRun>> {
        if let Some(number) = run.pull_request_number {
            let path = format!("/merge_requests/{number}/pipelines");
            let answer = self.write(Method::POST, repository, &path, None).await?;
            return Ok(Some(answer.json::<PipelineWire>()?.into()));
        }
        let reference = non_blank(run.branch.as_deref())
            .ok_or_else(|| CodeHostError::invalid_argument("the run has no branch"))?;
        self.start_pipeline(repository, &reference, &BTreeMap::new())
            .await
    }

    async fn cancel(&self, repository: &CodeHostRepository, run: &CodePipelineRun) -> Result<()> {
        let path = pipeline_path(&run.id, "/cancel");
        self.write(Method::POST, repository, &path, None).await?;
        Ok(())
    }

    /// One entry, the project's pipeline, without asking: it takes variables,
    /// not inputs.
    async fn workflows(
        &self,
        repository: &CodeHostRepository,
        _reference: &CodeRef,
    ) -> Result<Vec<CodeWorkflow>> {
        Ok(vec![CodeWorkflow {
            id: PIPELINE_WORKFLOW.into(),
            name: "Pipeline".into(),
            path: Some(PIPELINE_FILE.into()),
            inputs: Vec::new(),
            web_url: page_url(repository.web_url.as_deref(), "-/pipelines/new"),
            accepts_variables: true,
        }])
    }

    async fn dispatch(
        &self,
        repository: &CodeHostRepository,
        _workflow: &CodeWorkflow,
        reference: &CodeRef,
        inputs: &[CodeWorkflowInputValue],
    ) -> Result<Option<CodePipelineRun>> {
        let variables = inputs
            .iter()
            .map(|input| (input.name.trim(), input.value.as_str()))
            .filter(|(name, _)| !name.is_empty())
            .collect();
        self.start_pipeline(repository, &reference.name, &variables)
            .await
    }
}

impl GitLab {
    async fn pipelines(
        &self,
        repository: &CodeHostRepository,
        query: &[(&str, &str)],
    ) -> Result<Vec<PipelineWire>> {
        let url = self.project_url(repository, "/pipelines", query)?;
        self.http.get_json(url).await
    }

    /// GitLab takes one status per call: what runs and what is about to.
    async fn runs_in_progress(
        &self,
        repository: &CodeHostRepository,
        query: &[(&str, &str)],
    ) -> Result<CodePipelineRunPage> {
        let with_status = |status| {
            let mut query = query.to_vec();
            query.extend([("status", status), ("per_page", FULL_PAGE)]);
            query
        };
        let (running_query, pending_query) = (with_status("running"), with_status("pending"));
        let (running, pending) = tokio::join!(
            self.pipelines(repository, &running_query),
            self.pipelines(repository, &pending_query),
        );
        // One that started between the two answers is in both.
        let mut seen = HashSet::new();
        let mut items: Vec<CodePipelineRun> = running?
            .into_iter()
            .chain(pending?)
            .filter(|pipeline| seen.insert(pipeline.id))
            .map(Into::into)
            .collect();
        items.sort_by_key(|run| std::cmp::Reverse(run.started_at_ms));
        Ok(CodePipelineRunPage {
            items,
            next_cursor: None,
        })
    }

    async fn start_pipeline(
        &self,
        repository: &CodeHostRepository,
        reference: &str,
        variables: &BTreeMap<&str, &str>,
    ) -> Result<Option<CodePipelineRun>> {
        let variables: Vec<_> = variables
            .iter()
            .map(|(key, value)| json!({ "key": key, "value": value }))
            .collect();
        let body = json!({ "ref": reference, "variables": variables });
        let answer = self
            .write(Method::POST, repository, "/pipeline", Some(&body))
            .await?;
        Ok(Some(answer.json::<PipelineWire>()?.into()))
    }
}

/// The live pipelines, then the latest of each branch: what a sync shows.
fn needing_details(pipelines: &[PipelineWire]) -> Vec<i64> {
    let mut branches = HashSet::new();
    let latest: Vec<i64> = pipelines
        .iter()
        .filter(|pipeline| branches.insert(pipeline.reference.as_deref()))
        .map(|pipeline| pipeline.id)
        .collect();
    let mut seen = HashSet::new();
    pipelines
        .iter()
        .filter(|pipeline| status(&pipeline.status).is_live())
        .map(|pipeline| pipeline.id)
        .chain(latest)
        .filter(|id| seen.insert(*id))
        .take(DETAIL_LOOKUPS)
        .collect()
}

fn pipeline_path(id: &str, suffix: &str) -> String {
    format!("/pipelines/{}{suffix}", segment(id))
}

/// What a pipeline's status means, and a job's once it started.
pub(super) fn status(raw: &str) -> CodePipelineStatus {
    match raw {
        "running" => CodePipelineStatus::Running,
        "created" | "waiting_for_resource" | "preparing" | "pending" | "scheduled" => {
            CodePipelineStatus::Queued
        }
        "success" => CodePipelineStatus::Succeeded,
        "failed" => CodePipelineStatus::Failed,
        "canceled" | "canceling" => CodePipelineStatus::Cancelled,
        "skipped" => CodePipelineStatus::Skipped,
        // manual, and what a later GitLab adds.
        _ => CodePipelineStatus::Neutral,
    }
}

fn trigger(source: &str) -> CodePipelineTrigger {
    match source {
        "push" => CodePipelineTrigger::Push,
        "merge_request_event" | "external_pull_request_event" => CodePipelineTrigger::PullRequest,
        "web" => CodePipelineTrigger::Manual,
        "schedule" => CodePipelineTrigger::Schedule,
        _ => CodePipelineTrigger::Other,
    }
}

/// `refs/merge-requests/12/head`, the ref of a merge request's pipeline: 12.
fn merge_request_number(reference: &str) -> Option<i64> {
    reference
        .strip_prefix("refs/merge-requests/")?
        .split('/')
        .next()?
        .parse()
        .ok()
}

// MARK: - Wire types

#[derive(Deserialize)]
pub(super) struct PipelineWire {
    id: i64,
    iid: Option<i64>,
    name: Option<String>,
    #[serde(rename = "ref")]
    reference: Option<String>,
    sha: Option<String>,
    status: String,
    source: Option<String>,
    web_url: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
    /// These three only come with one pipeline, not in a list.
    started_at: Option<String>,
    finished_at: Option<String>,
    user: Option<super::Person>,
}

impl From<PipelineWire> for CodePipelineRun {
    fn from(wire: PipelineWire) -> Self {
        let status = status(&wire.status);
        let started_at = date::parse_ms(wire.started_at.as_deref());
        // In a list, its last update stands for its end.
        let last_update = || {
            date::parse_ms(wire.updated_at.as_deref())
                .filter(|_| !status.is_live() && started_at.is_none())
        };
        Self {
            id: wire.id.to_string(),
            name: wire.name,
            pull_request_number: wire.reference.as_deref().and_then(merge_request_number),
            branch: wire.reference,
            commit_sha: wire.sha,
            status,
            raw_status: wire.status,
            started_at_ms: started_at.or_else(|| date::parse_ms(wire.created_at.as_deref())),
            finished_at_ms: date::parse_ms(wire.finished_at.as_deref()).or_else(last_update),
            web_url: web_url(wire.web_url.as_deref()),
            workflow_id: None,
            title: None,
            author: super::username(wire.user),
            run_number: wire.iid.map(|number| number.to_string()),
            trigger: wire.source.as_deref().map(trigger),
            workflow_path: None,
        }
    }
}

#[cfg(test)]
#[path = "pipelines_tests.rs"]
mod tests;
