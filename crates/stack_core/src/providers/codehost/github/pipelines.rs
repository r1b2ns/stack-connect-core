//! Actions: runs, jobs, logs, re-runs, cancelling and starting workflows.
//!
//! Every write takes "Actions: Read and write" on a fine-grained token and the
//! `repo` scope on a classic one.

use std::collections::{BTreeMap, HashSet};

use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::json;

use super::workflow_jobs::{self, WorkflowJob};
use super::{login, Account, GitHub, FULL_PAGE};
use crate::logging::{self, target};
use crate::providers::codehost::areas::pipelines::PipelinesApi;
use crate::providers::codehost::concurrency::join_all;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{segment, Refusals};
use crate::providers::codehost::logic::log_excerpt::code_log_excerpt;
use crate::providers::codehost::logic::runs::statuses_by_commit;
use crate::providers::codehost::logic::workflow_inputs::code_workflow_inputs;
use crate::providers::codehost::model::history::CodeRef;
use crate::providers::codehost::model::pipelines::{
    CodeCommitStatus, CodePipelineJob, CodePipelineJobHold, CodePipelineRun, CodePipelineRunPage,
    CodePipelineStatus, CodePipelineStep, CodePipelineTrigger, CodeRunFilter, CodeRunStatusFilter,
    CodeWorkflow, CodeWorkflowInputValue,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{first_line, non_blank, web_url};

const RUNS_PER_PAGE: u32 = 30;
/// Commits whose runs are read one by one, when they share no branch.
const COMMIT_LOOKUPS: usize = 10;
/// Workflow files read to find those that can be started by hand.
const WORKFLOW_LOOKUPS: usize = 20;
/// A run created this long before the dispatch may still be it: the two clocks
/// differ.
const CLOCK_SKEW_MS: i64 = 60_000;

#[async_trait::async_trait]
impl PipelinesApi for GitHub {
    async fn latest_run(
        &self,
        repository: &CodeHostRepository,
        reference: Option<&CodeRef>,
    ) -> Result<Option<CodePipelineRun>> {
        let mut query = vec![("per_page", "1")];
        let branch = reference
            .map(|reference| reference.name.as_str())
            .or(repository.default_branch.as_deref());
        query.extend(branch.map(|branch| ("branch", branch)));
        let runs = self.run_list(repository, &query).await?;
        Ok(runs.into_iter().next())
    }

    async fn runs(
        &self,
        repository: &CodeHostRepository,
        filter: &CodeRunFilter,
        cursor: Option<&str>,
    ) -> Result<CodePipelineRunPage> {
        let mut query = Vec::new();
        if let Some(reference) = &filter.reference {
            query.push(("branch", reference.name.as_str()));
        }
        if let Some(user) = &filter.requested_by {
            query.push(("actor", user.login.as_str()));
        }
        if let Some(sha) = &filter.commit_sha {
            query.push(("head_sha", sha.as_str()));
        }
        match filter.status {
            Some(CodeRunStatusFilter::InProgress) => {
                return self.runs_in_progress(repository, &query).await
            }
            Some(CodeRunStatusFilter::Failed) => query.push(("status", "failure")),
            None => {}
        }

        let page = super::page_number(cursor);
        let (page_text, size) = (page.to_string(), RUNS_PER_PAGE.to_string());
        query.extend([("per_page", size.as_str()), ("page", page_text.as_str())]);
        let answer = self
            .http
            .get(self.repository_url(repository, "/actions/runs", &query)?)
            .await?;
        let runs: RunsWire = answer.json()?;
        let has_more = answer.has_next_page()
            || runs
                .total_count
                .is_some_and(|total| u64::from(page) * u64::from(RUNS_PER_PAGE) < total);
        Ok(CodePipelineRunPage {
            items: runs.workflow_runs.into_iter().map(Into::into).collect(),
            next_cursor: has_more.then(|| page.saturating_add(1).to_string()),
        })
    }

    async fn recent_runs(
        &self,
        repository: &CodeHostRepository,
        since_ms: i64,
    ) -> Result<Vec<CodePipelineRun>> {
        let created = format!(">={}", date::to_iso8601(since_ms));
        self.run_list(
            repository,
            &[("created", &created), ("per_page", FULL_PAGE)],
        )
        .await
    }

    async fn run(
        &self,
        repository: &CodeHostRepository,
        id: &str,
    ) -> Result<Option<CodePipelineRun>> {
        let url = self.repository_url(repository, &run_path(id, ""), &[])?;
        match self.http.get_json::<RunWire>(url).await {
            Ok(run) => Ok(Some(run.into())),
            Err(CodeHostError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// GitHub only lists the jobs it created: while the run is live, those of
    /// its workflow file join as placeholders. A finished run lists them all.
    async fn jobs(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Result<Vec<CodePipelineJob>> {
        let url = self.repository_url(
            repository,
            &run_path(&run.id, "/jobs"),
            &[("filter", "latest"), ("per_page", FULL_PAGE)],
        )?;
        let list: JobsWire = self.http.get_json(url).await?;
        let listed: Vec<CodePipelineJob> = list
            .jobs
            .into_iter()
            .map(|job| job.into_job(&run.id))
            .collect();
        if !run.status.is_live() {
            return Ok(listed);
        }
        Ok(match self.workflow_file_jobs(repository, run).await {
            Some(workflow) => workflow_jobs::merge(listed, &workflow, run),
            None => listed,
        })
    }

    async fn failing_log(
        &self,
        repository: &CodeHostRepository,
        job: &CodePipelineJob,
    ) -> Result<Option<String>> {
        let job_path = format!("/actions/jobs/{}", segment(&job.id));
        let failed_step = job
            .steps
            .iter()
            .find(|step| step.status == CodePipelineStatus::Failed);
        if let Some(step) = failed_step {
            let path = format!("{job_path}/steps/{}/logs", step.number);
            let url = self.repository_url(repository, &path, &[])?;
            if let Some(log) = self.log(url).await? {
                return Ok(code_log_excerpt(log));
            }
            // An older Enterprise Server has no log per step.
        }
        let url = self.repository_url(repository, &format!("{job_path}/logs"), &[])?;
        Ok(self.log(url).await?.and_then(code_log_excerpt))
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
        let runs = if let Some(reference) = reference {
            self.run_list(
                repository,
                &[("branch", &reference.name), ("per_page", FULL_PAGE)],
            )
            .await?
        } else {
            let lookups = shas.iter().take(COMMIT_LOOKUPS).map(|sha| async move {
                self.run_list(repository, &[("head_sha", sha), ("per_page", "20")])
                    .await
            });
            let answers: Result<Vec<_>> = join_all(lookups).await.into_iter().collect();
            answers?.into_iter().flatten().collect()
        };
        Ok(statuses_by_commit(&runs, shas))
    }

    async fn rerun_failed_jobs(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Result<()> {
        self.run_action(repository, run, "/rerun-failed-jobs").await
    }

    /// A new attempt of the same run.
    async fn rerun(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Result<Option<CodePipelineRun>> {
        self.run_action(repository, run, "/rerun").await?;
        Ok(None)
    }

    async fn cancel(&self, repository: &CodeHostRepository, run: &CodePipelineRun) -> Result<()> {
        self.run_action(repository, run, "/cancel").await
    }

    /// The active workflows whose file declares `workflow_dispatch` at
    /// `reference`. One whose file cannot be read or followed is left out.
    async fn workflows(
        &self,
        repository: &CodeHostRepository,
        reference: &CodeRef,
    ) -> Result<Vec<CodeWorkflow>> {
        let url =
            self.repository_url(repository, "/actions/workflows", &[("per_page", FULL_PAGE)])?;
        let list: WorkflowsWire = self.http.get_json(url).await?;
        let lookups = list
            .workflows
            .into_iter()
            .filter(|workflow| workflow.state.as_deref() == Some("active"))
            .filter_map(|workflow| Some((non_blank(workflow.path.as_deref())?, workflow)))
            .take(WORKFLOW_LOOKUPS)
            .map(|(path, workflow)| async move {
                let file = self
                    .content(repository, &path, &reference.name)
                    .await
                    .ok()?;
                let inputs = code_workflow_inputs(file.text()?)?;
                Some(CodeWorkflow {
                    id: workflow.id.to_string(),
                    name: workflow.name.unwrap_or_else(|| path.clone()),
                    path: Some(path),
                    inputs,
                    web_url: web_url(workflow.html_url.as_deref()),
                    accepts_variables: false,
                })
            });
        Ok(join_all(lookups).await.into_iter().flatten().collect())
    }

    /// github.com answers with the run's id; an older Enterprise Server with
    /// nothing: the new run is looked for.
    async fn dispatch(
        &self,
        repository: &CodeHostRepository,
        workflow: &CodeWorkflow,
        reference: &CodeRef,
        inputs: &[CodeWorkflowInputValue],
    ) -> Result<Option<CodePipelineRun>> {
        let started_at_ms = self.http.now_ms();
        let values: BTreeMap<&str, &str> = inputs
            .iter()
            .filter(|input| !input.value.is_empty())
            .map(|input| (input.name.as_str(), input.value.as_str()))
            .collect();
        let mut body = json!({ "ref": reference.name });
        if !values.is_empty() {
            body["inputs"] = json!(values);
        }
        let path = format!("/actions/workflows/{}/dispatches", segment(&workflow.id));
        let answer = self
            .http
            .write(
                Method::POST,
                self.repository_url(repository, &path, &[])?,
                Some(&body),
                Refusals::default(),
            )
            .await?;
        let run_id = answer
            .json::<DispatchedWire>()
            .ok()
            .and_then(|answer| answer.workflow_run_id);
        if let Some(run_id) = run_id {
            // It was started: failing to read it is not a failure.
            return Ok(self
                .run(repository, &run_id.to_string())
                .await
                .unwrap_or_default());
        }
        Ok(self
            .find_dispatched_run(repository, workflow, reference, started_at_ms)
            .await)
    }
}

impl GitHub {
    async fn run_list(
        &self,
        repository: &CodeHostRepository,
        query: &[(&str, &str)],
    ) -> Result<Vec<CodePipelineRun>> {
        let url = self.repository_url(repository, "/actions/runs", query)?;
        let runs: RunsWire = self.http.get_json(url).await?;
        Ok(runs.workflow_runs.into_iter().map(Into::into).collect())
    }

    /// GitHub takes one status per call: what runs and what is queued.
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
        let (running_query, queued_query) = (with_status("in_progress"), with_status("queued"));
        let (running, queued) = tokio::join!(
            self.run_list(repository, &running_query),
            self.run_list(repository, &queued_query),
        );
        let mut seen = HashSet::new();
        let mut items: Vec<CodePipelineRun> = running?
            .into_iter()
            .chain(queued?)
            .filter(|run| seen.insert(run.id.clone()))
            .collect();
        items.sort_by_key(|run| std::cmp::Reverse(run.started_at_ms));
        Ok(CodePipelineRunPage {
            items,
            next_cursor: None,
        })
    }

    /// The runs of the commit at `sha`, the first page.
    pub(super) async fn runs_of_commit(
        &self,
        repository: &CodeHostRepository,
        sha: &str,
    ) -> Result<Vec<CodePipelineRun>> {
        let filter = CodeRunFilter {
            commit_sha: Some(sha.to_string()),
            ..CodeRunFilter::default()
        };
        Ok(self.runs(repository, &filter, None).await?.items)
    }

    async fn run_action(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
        action: &str,
    ) -> Result<()> {
        let url = self.repository_url(repository, &run_path(&run.id, action), &[])?;
        self.http
            .write(Method::POST, url, None, Refusals::default())
            .await?;
        Ok(())
    }

    /// The log at `url`; `None` when it is gone.
    async fn log(&self, url: Url) -> Result<Option<String>> {
        match self.http.get_log(url).await {
            Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            Err(CodeHostError::NotFound | CodeHostError::Server { status: 410 }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The jobs of the run's workflow file at its commit; `None` when it
    /// cannot be read or followed.
    async fn workflow_file_jobs(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Option<Vec<WorkflowJob>> {
        let (mut path, mut sha) = (run.workflow_path.clone(), run.commit_sha.clone());
        if path.is_none() || sha.is_none() {
            // A run the app stored without them.
            let fresh = self.run(repository, &run.id).await.ok().flatten();
            path = path.or_else(|| fresh.as_ref()?.workflow_path.clone());
            sha = sha.or_else(|| fresh.as_ref()?.commit_sha.clone());
        }
        let (path, sha) = (non_blank(path.as_deref())?, non_blank(sha.as_deref())?);
        let key = format!("{}|{path}|{sha}", repository.full_path);
        if let Some(known) = self.workflow_jobs.get(&key) {
            return known;
        }
        let jobs = match self.content(repository, &path, &sha).await {
            Ok(file) => file.text().as_deref().and_then(workflow_jobs::parse),
            Err(CodeHostError::NotFound) => None,
            Err(_) => {
                // A rate limit, the network, a token that cannot read
                // contents: ask again next time.
                logging::debug(target::CODE_HOST, || {
                    "github: a workflow file could not be read".to_string()
                });
                return None;
            }
        };
        self.workflow_jobs.put(key, jobs.clone());
        jobs
    }

    /// The new run of `workflow`, looked for after each delay.
    async fn find_dispatched_run(
        &self,
        repository: &CodeHostRepository,
        workflow: &CodeWorkflow,
        reference: &CodeRef,
        since_ms: i64,
    ) -> Option<CodePipelineRun> {
        let created = format!(
            ">={}",
            date::to_iso8601(since_ms.saturating_sub(CLOCK_SKEW_MS))
        );
        let query = [
            ("event", "workflow_dispatch"),
            ("branch", reference.name.as_str()),
            ("created", created.as_str()),
            ("per_page", "10"),
        ];
        for delay in &self.delays.dispatch {
            tokio::time::sleep(*delay).await;
            let runs = self.run_list(repository, &query).await.unwrap_or_default();
            let found = runs
                .into_iter()
                .find(|run| run.workflow_id.as_ref() == Some(&workflow.id));
            if found.is_some() {
                return found;
            }
        }
        None
    }
}

fn run_path(id: &str, suffix: &str) -> String {
    format!("/actions/runs/{}{suffix}", segment(id))
}

/// GitHub's status and conclusion as one.
fn status(status: Option<&str>, conclusion: Option<&str>) -> CodePipelineStatus {
    match status {
        Some("completed") => match conclusion {
            Some("success") => CodePipelineStatus::Succeeded,
            Some("failure" | "timed_out" | "startup_failure") => CodePipelineStatus::Failed,
            Some("cancelled") => CodePipelineStatus::Cancelled,
            Some("skipped" | "stale") => CodePipelineStatus::Skipped,
            _ => CodePipelineStatus::Neutral,
        },
        Some("in_progress") => CodePipelineStatus::Running,
        // queued, requested, waiting, pending.
        _ => CodePipelineStatus::Queued,
    }
}

fn trigger(event: &str) -> CodePipelineTrigger {
    match event {
        "push" => CodePipelineTrigger::Push,
        "pull_request" | "pull_request_target" => CodePipelineTrigger::PullRequest,
        "workflow_dispatch" => CodePipelineTrigger::Manual,
        "schedule" => CodePipelineTrigger::Schedule,
        _ => CodePipelineTrigger::Other,
    }
}

// MARK: - Wire types

#[derive(Deserialize)]
struct RunsWire {
    workflow_runs: Vec<RunWire>,
    total_count: Option<u64>,
}

#[derive(Deserialize)]
struct RunWire {
    id: i64,
    name: Option<String>,
    head_branch: Option<String>,
    head_sha: Option<String>,
    status: Option<String>,
    conclusion: Option<String>,
    run_started_at: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
    html_url: Option<String>,
    workflow_id: Option<i64>,
    display_title: Option<String>,
    actor: Option<Account>,
    triggering_actor: Option<Account>,
    head_commit: Option<HeadCommitWire>,
    run_number: Option<i64>,
    event: Option<String>,
    path: Option<String>,
    pull_requests: Option<Vec<RunPullRequestWire>>,
}

#[derive(Deserialize)]
struct HeadCommitWire {
    message: Option<String>,
}

#[derive(Deserialize)]
struct RunPullRequestWire {
    number: Option<i64>,
}

impl From<RunWire> for CodePipelineRun {
    fn from(wire: RunWire) -> Self {
        let status = status(wire.status.as_deref(), wire.conclusion.as_deref());
        let commit_title = || first_line(wire.head_commit.as_ref()?.message.as_deref()?).into();
        Self {
            id: wire.id.to_string(),
            name: wire.name,
            branch: wire.head_branch,
            commit_sha: wire.head_sha,
            status,
            title: wire
                .display_title
                .or_else(commit_title)
                .filter(|title| !title.is_empty()),
            raw_status: wire.conclusion.or(wire.status).unwrap_or_default(),
            started_at_ms: date::parse_ms(wire.run_started_at.as_deref())
                .or_else(|| date::parse_ms(wire.created_at.as_deref())),
            finished_at_ms: date::parse_ms(wire.updated_at.as_deref())
                .filter(|_| !status.is_live()),
            web_url: web_url(wire.html_url.as_deref()),
            workflow_id: wire.workflow_id.map(|id| id.to_string()),
            author: login(wire.actor).or_else(|| login(wire.triggering_actor)),
            run_number: wire.run_number.map(|number| number.to_string()),
            trigger: wire.event.as_deref().map(trigger),
            pull_request_number: wire
                .pull_requests
                .unwrap_or_default()
                .into_iter()
                .find_map(|pull_request| pull_request.number),
            workflow_path: wire.path.filter(|path| !path.is_empty()),
        }
    }
}

#[derive(Deserialize)]
struct JobsWire {
    jobs: Vec<JobWire>,
}

#[derive(Deserialize)]
struct JobWire {
    id: i64,
    name: String,
    status: Option<String>,
    conclusion: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
    html_url: Option<String>,
    steps: Option<Vec<StepWire>>,
    run_attempt: Option<u32>,
}

#[derive(Deserialize)]
struct StepWire {
    name: String,
    status: Option<String>,
    conclusion: Option<String>,
    number: i64,
}

impl JobWire {
    fn into_job(self, run_id: &str) -> CodePipelineJob {
        let mut steps: Vec<CodePipelineStep> = self
            .steps
            .unwrap_or_default()
            .into_iter()
            .map(|step| CodePipelineStep {
                number: step.number,
                status: status(step.status.as_deref(), step.conclusion.as_deref()),
                name: step.name,
                log_id: None,
                error_messages: Vec::new(),
            })
            .collect();
        steps.sort_by_key(|step| step.number);
        CodePipelineJob {
            id: self.id.to_string(),
            run_id: run_id.to_string(),
            name: self.name,
            stage: None,
            status: status(self.status.as_deref(), self.conclusion.as_deref()),
            // A protection rule of the environment waits for a reviewer.
            hold: (self.status.as_deref() == Some("waiting"))
                .then_some(CodePipelineJobHold::ManualApproval),
            raw_status: self.conclusion.or(self.status).unwrap_or_default(),
            started_at_ms: date::parse_ms(self.started_at.as_deref()),
            finished_at_ms: date::parse_ms(self.completed_at.as_deref()),
            web_url: web_url(self.html_url.as_deref()),
            steps,
            allows_failure: false,
            waits_for: Vec::new(),
            is_placeholder: false,
            attempt: self.run_attempt,
        }
    }
}

#[derive(Deserialize)]
struct WorkflowsWire {
    workflows: Vec<WorkflowWire>,
}

#[derive(Deserialize)]
struct WorkflowWire {
    id: i64,
    name: Option<String>,
    path: Option<String>,
    state: Option<String>,
    html_url: Option<String>,
}

#[derive(Deserialize)]
struct DispatchedWire {
    workflow_run_id: Option<i64>,
}

#[cfg(test)]
#[path = "pipelines_tests.rs"]
mod tests;
