//! Builds: reading, retrying, cancelling and starting them, and their logs.
//!
//! A write takes Build with Read & execute.

use std::collections::HashSet;

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::builds::BuildWire;
use super::timeline::{self, RecordWire, TimelineWire};
use super::{full_ref, lossy, web_link, AzureDevOps, LinksWire, BRANCH_REF};
use crate::providers::codehost::areas::pipelines::PipelinesApi;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::segment;
use crate::providers::codehost::logic::log_excerpt::{code_log_excerpt, LINES as EXCERPT_LINES};
use crate::providers::codehost::logic::natural_order;
use crate::providers::codehost::logic::runs::statuses_by_commit;
use crate::providers::codehost::model::history::{CodeRef, CodeRefKind};
use crate::providers::codehost::model::non_blank;
use crate::providers::codehost::model::pipelines::{
    CodeCommitStatus, CodePipelineJob, CodePipelineRun, CodePipelineRunPage, CodePipelineStatus,
    CodeRunFilter, CodeRunStatusFilter, CodeWorkflow, CodeWorkflowInputValue,
};
use crate::providers::codehost::model::repository::CodeHostRepository;

const RUNS_PER_PAGE: &str = "30";
/// Builds cannot be asked for by commit: larger pages are looked through, at
/// most this many per call.
const COMMIT_RUNS_PER_PAGE: &str = "100";
const COMMIT_RUNS_PAGES: usize = 3;
/// Of a definition: a file of the repository, not the classic designer.
const YAML_PROCESS: i64 = 2;

#[async_trait::async_trait]
impl PipelinesApi for AzureDevOps {
    async fn latest_run(
        &self,
        repository: &CodeHostRepository,
        reference: Option<&CodeRef>,
    ) -> Result<Option<CodePipelineRun>> {
        let default = repository.default_branch.as_ref().map(|name| CodeRef {
            name: name.clone(),
            kind: CodeRefKind::Branch,
        });
        let branch = reference.or(default.as_ref()).map(full_ref);
        let mut query = vec![("$top", "1")];
        query.extend(branch.as_deref().map(|branch| ("branchName", branch)));
        Ok(self.builds(repository, &query).await?.into_iter().next())
    }

    /// "Started by me" goes by identity id; without one, by name among the
    /// page read.
    async fn runs(
        &self,
        repository: &CodeHostRepository,
        filter: &CodeRunFilter,
        cursor: Option<&str>,
    ) -> Result<CodePipelineRunPage> {
        let commit = filter.commit_sha.as_deref();
        let branch = filter.reference.as_ref().map(full_ref);
        let requester = filter
            .requested_by
            .as_ref()
            .and_then(|user| non_blank(user.id.as_deref()));
        let mut query = vec![(
            "$top",
            commit.map_or(RUNS_PER_PAGE, |_| COMMIT_RUNS_PER_PAGE),
        )];
        query.extend(branch.as_deref().map(|branch| ("branchName", branch)));
        query.extend(requester.as_deref().map(|id| ("requestedFor", id)));
        query.extend(filter.status.map(|status| match status {
            CodeRunStatusFilter::Failed => ("resultFilter", "failed"),
            CodeRunStatusFilter::InProgress => ("statusFilter", "inProgress,notStarted"),
        }));

        let is_wanted = |run: &CodePipelineRun| {
            let is_of_commit = commit.is_none_or(|wanted| {
                run.commit_sha
                    .as_deref()
                    .is_some_and(|sha| sha.eq_ignore_ascii_case(wanted))
            });
            let is_requested = match &filter.requested_by {
                Some(user) if requester.is_none() => run
                    .author
                    .as_deref()
                    .is_some_and(|name| user.is_named(name)),
                _ => true,
            };
            is_of_commit && is_requested
        };
        let mut next = non_blank(cursor);
        let mut items: Vec<CodePipelineRun> = Vec::new();
        for _ in 0..COMMIT_RUNS_PAGES {
            let mut query = query.clone();
            query.extend(next.as_deref().map(|token| ("continuationToken", token)));
            let (page, token) = self
                .get_page::<BuildWire>(self.builds_url(repository, &query)?)
                .await?;
            next = token;
            items.extend(page.into_iter().map(Into::into).filter(is_wanted));
            if commit.is_none() || !items.is_empty() || next.is_none() {
                break;
            }
        }
        Ok(CodePipelineRunPage {
            items,
            next_cursor: next,
        })
    }

    /// Those queued since, and those queued before that still run.
    async fn recent_runs(
        &self,
        repository: &CodeHostRepository,
        since_ms: i64,
    ) -> Result<Vec<CodePipelineRun>> {
        let since = date::to_iso8601(since_ms);
        let (recent, running) = (
            [("$top", "100"), ("minTime", since.as_str())],
            [("$top", "100"), ("statusFilter", "inProgress")],
        );
        let (recent, running) = tokio::join!(
            self.builds(repository, &recent),
            self.builds(repository, &running),
        );
        let mut seen = HashSet::new();
        let mut runs: Vec<CodePipelineRun> = recent?
            .into_iter()
            .chain(running?)
            .filter(|run| seen.insert(run.id.clone()))
            .collect();
        runs.sort_by_key(|run| std::cmp::Reverse(run.started_at_ms));
        Ok(runs)
    }

    async fn run(
        &self,
        repository: &CodeHostRepository,
        id: &str,
    ) -> Result<Option<CodePipelineRun>> {
        let url = self.project_url(repository, &build_path(id, ""), &[])?;
        match self.get_json::<BuildWire>(url).await {
            Ok(build) => Ok(Some(build.into())),
            Err(CodeHostError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Every job, those of the stages not started included. A build that has
    /// not started may have none yet.
    async fn jobs(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Result<Vec<CodePipelineJob>> {
        let records = self.timeline(repository, &run.id).await?;
        Ok(timeline::jobs(&records, run))
    }

    /// Why the step that failed says it did, else the end of its log.
    async fn failing_log(
        &self,
        repository: &CodeHostRepository,
        job: &CodePipelineJob,
    ) -> Result<Option<String>> {
        let failed = job
            .steps
            .iter()
            .find(|step| step.status == CodePipelineStatus::Failed);
        let Some(step) = failed else {
            return Ok(None);
        };
        if !step.error_messages.is_empty() {
            return Ok(code_log_excerpt(step.error_messages.join("\n")));
        }
        let Some(log_id) = &step.log_id else {
            return Ok(None);
        };

        let logs_path = build_path(&job.run_id, "/logs");
        let logs: Vec<LogWire> = self
            .get_list(self.project_url(repository, &logs_path, &[])?)
            .await
            .unwrap_or_default();
        // Not the whole log when its length is known.
        let range = logs
            .iter()
            .find(|log| log.id.to_string() == *log_id)
            .and_then(|log| log.line_count)
            .filter(|lines| *lines > 0)
            .map(|lines| {
                let start = lines.saturating_sub(EXCERPT_LINES * 2) + 1;
                (start.to_string(), lines.to_string())
            });
        let query: Vec<(&str, &str)> = range
            .iter()
            .flat_map(|(start, end)| [("startLine", start.as_str()), ("endLine", end.as_str())])
            .collect();
        let log_path = format!("{logs_path}/{}", segment(log_id));
        let url = self.project_url(repository, &log_path, &query)?;
        match self.get_list::<String>(url).await {
            Ok(lines) => Ok(code_log_excerpt(lines.join("\n"))),
            Err(CodeHostError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// From the last 100 builds of `reference`, or of the repository.
    async fn commit_statuses(
        &self,
        repository: &CodeHostRepository,
        shas: &[String],
        reference: Option<&CodeRef>,
    ) -> Result<Vec<CodeCommitStatus>> {
        if shas.is_empty() {
            return Ok(Vec::new());
        }
        let branch = reference.map(full_ref);
        let mut query = vec![("$top", "100")];
        query.extend(branch.as_deref().map(|branch| ("branchName", branch)));
        let runs = self.builds(repository, &query).await?;
        Ok(statuses_by_commit(&runs, shas))
    }

    /// Each stage that failed, in the same build. A classic build has no
    /// stages to retry.
    async fn rerun_failed_jobs(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Result<()> {
        let records = self.timeline(repository, &run.id).await?;
        let stages = timeline::failed_stages(&records);
        if stages.is_empty() {
            return Err(CodeHostError::Rejected { host_message: None });
        }
        let body = json!({ "state": "retry", "forceRetryAllJobs": false });
        for stage in stages {
            let path = build_path(&run.id, &format!("/stages/{}", segment(&stage)));
            let url = self.project_url(repository, &path, &[])?;
            self.write(Method::PATCH, url, Some(&body)).await?;
        }
        Ok(())
    }

    /// Another run of its pipeline, on its branch.
    async fn rerun(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Result<Option<CodePipelineRun>> {
        let (Some(definition), Some(branch)) = (
            non_blank(run.workflow_id.as_deref()),
            non_blank(run.branch.as_deref()),
        ) else {
            return Err(CodeHostError::invalid_argument(
                "the run has no pipeline or no branch",
            ));
        };
        // A tag's and a pull request's runs keep their full ref.
        let reference = if branch.starts_with("refs/") {
            branch
        } else {
            format!("{BRANCH_REF}{branch}")
        };
        self.start_run(repository, &definition, &reference, &[])
            .await
    }

    async fn cancel(&self, repository: &CodeHostRepository, run: &CodePipelineRun) -> Result<()> {
        let url = self.project_url(repository, &build_path(&run.id, ""), &[])?;
        let body = json!({ "status": "cancelling" });
        self.write(Method::PATCH, url, Some(&body)).await?;
        Ok(())
    }

    /// The YAML pipelines of the repository that are not disabled. They take
    /// free variables, those the pipeline lets be set when it starts.
    async fn workflows(
        &self,
        repository: &CodeHostRepository,
        _reference: &CodeRef,
    ) -> Result<Vec<CodeWorkflow>> {
        let query = [
            ("repositoryId", repository.external_id.as_str()),
            ("repositoryType", "TfsGit"),
            ("includeAllProperties", "true"),
        ];
        let url = self.project_url(repository, "/build/definitions", &query)?;
        let definitions: Vec<DefinitionWire> = self.get_list(url).await?;
        let mut workflows: Vec<CodeWorkflow> = definitions
            .into_iter()
            .filter(DefinitionWire::can_start)
            .map(Into::into)
            .collect();
        workflows.sort_by(|a, b| natural_order::compare(&a.name, &b.name));
        Ok(workflows)
    }

    async fn dispatch(
        &self,
        repository: &CodeHostRepository,
        workflow: &CodeWorkflow,
        reference: &CodeRef,
        inputs: &[CodeWorkflowInputValue],
    ) -> Result<Option<CodePipelineRun>> {
        self.start_run(repository, &workflow.id, &full_ref(reference), inputs)
            .await
    }
}

impl AzureDevOps {
    /// The records of a build's timeline; none for a build without one yet,
    /// whose answer is empty.
    async fn timeline(&self, repository: &CodeHostRepository, id: &str) -> Result<Vec<RecordWire>> {
        let url = self.project_url(repository, &build_path(id, "/timeline"), &[])?;
        let answer = self.get(url).await?;
        let timeline = if answer.body.is_empty() {
            None
        } else {
            answer.json::<Option<TimelineWire>>()?
        };
        Ok(timeline
            .and_then(|timeline| timeline.records)
            .map(lossy)
            .unwrap_or_default())
    }

    /// Starts the pipeline `definition` at `reference`, a full ref. The run is
    /// then read as a build; `None` when it could not be.
    async fn start_run(
        &self,
        repository: &CodeHostRepository,
        definition: &str,
        reference: &str,
        inputs: &[CodeWorkflowInputValue],
    ) -> Result<Option<CodePipelineRun>> {
        let mut body = json!({
            "resources": { "repositories": { "self": { "refName": reference } } },
        });
        let variables: Map<String, Value> = inputs
            .iter()
            .map(|input| (input.name.trim(), &input.value))
            .filter(|(name, _)| !name.is_empty())
            .map(|(name, value)| (name.to_string(), json!({ "value": value })))
            .collect();
        if !variables.is_empty() {
            body["variables"] = variables.into();
        }
        let path = format!("/pipelines/{}/runs", segment(definition));
        let url = self.project_url(repository, &path, &[])?;
        let started: StartedWire = self.write(Method::POST, url, Some(&body)).await?.json()?;
        // It started: a failure to read it is no failure to start it.
        Ok(self
            .run(repository, &started.id.to_string())
            .await
            .unwrap_or_default())
    }
}

fn build_path(id: &str, suffix: &str) -> String {
    format!("/build/builds/{}{suffix}", segment(id))
}

// MARK: - Wire types

/// A run of a pipeline has the id of its build.
#[derive(Deserialize)]
struct StartedWire {
    id: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogWire {
    id: i64,
    line_count: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DefinitionWire {
    id: i64,
    name: Option<String>,
    queue_status: Option<String>,
    process: Option<ProcessWire>,
    #[serde(rename = "_links")]
    links: Option<LinksWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProcessWire {
    #[serde(rename = "type")]
    kind: Option<i64>,
    yaml_filename: Option<String>,
}

impl DefinitionWire {
    fn can_start(&self) -> bool {
        let kind = self.process.as_ref().and_then(|process| process.kind);
        self.queue_status.as_deref() != Some("disabled")
            && kind.is_none_or(|kind| kind == YAML_PROCESS)
    }
}

impl From<DefinitionWire> for CodeWorkflow {
    fn from(wire: DefinitionWire) -> Self {
        let id = wire.id.to_string();
        Self {
            name: wire.name.unwrap_or_else(|| id.clone()),
            id,
            path: wire.process.and_then(|process| process.yaml_filename),
            inputs: Vec::new(),
            web_url: web_link(wire.links),
            accepts_variables: true,
        }
    }
}

#[cfg(test)]
#[path = "pipelines_tests.rs"]
mod tests;
