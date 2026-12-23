//! A build, which is what a pipeline's run is read as.

use reqwest::Url;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{short_branch, web_link, AzureDevOps, Identity, LinksWire};
use crate::providers::codehost::date;
use crate::providers::codehost::error::Result;
use crate::providers::codehost::model::pipelines::{
    CodePipelineRun, CodePipelineStatus, CodePipelineTrigger,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{first_line, non_blank};

impl AzureDevOps {
    /// The builds of the repository, the last queued first.
    pub(super) fn builds_url(
        &self,
        repository: &CodeHostRepository,
        query: &[(&str, &str)],
    ) -> Result<Url> {
        let mut all = vec![
            ("repositoryId", repository.external_id.as_str()),
            ("repositoryType", "TfsGit"),
            ("queryOrder", "queueTimeDescending"),
        ];
        all.extend(query);
        self.project_url(repository, "/build/builds", &all)
    }

    pub(super) async fn builds(
        &self,
        repository: &CodeHostRepository,
        query: &[(&str, &str)],
    ) -> Result<Vec<CodePipelineRun>> {
        let builds: Vec<BuildWire> = self.get_list(self.builds_url(repository, query)?).await?;
        Ok(builds.into_iter().map(Into::into).collect())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BuildWire {
    pub(super) id: i64,
    pub(super) build_number: Option<String>,
    status: Option<String>,
    result: Option<String>,
    queue_time: Option<String>,
    start_time: Option<String>,
    pub(super) finish_time: Option<String>,
    source_branch: Option<String>,
    source_version: Option<String>,
    pub(super) definition: Option<DefinitionRefWire>,
    pub(super) repository: Option<NamedWire>,
    requested_for: Option<Identity>,
    /// `ci.message`, `pr.number`…: its values are text, mostly.
    trigger_info: Option<Map<String, Value>>,
    reason: Option<String>,
    #[serde(rename = "_links")]
    pub(super) links: Option<LinksWire>,
}

#[derive(Deserialize)]
pub(super) struct DefinitionRefWire {
    id: Option<i64>,
    pub(super) name: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct NamedWire {
    pub(super) name: Option<String>,
}

impl From<BuildWire> for CodePipelineRun {
    fn from(wire: BuildWire) -> Self {
        let status = status(wire.status.as_deref(), wire.result.as_deref());
        let info = |key: &str| {
            let text = wire.trigger_info.as_ref()?.get(key)?.as_str()?;
            non_blank(Some(text))
        };
        let (definition_id, definition_name) = wire
            .definition
            .map_or((None, None), |definition| (definition.id, definition.name));
        Self {
            id: wire.id.to_string(),
            name: definition_name.or_else(|| wire.build_number.clone()),
            branch: wire
                .source_branch
                .map(|branch| short_branch(&branch).to_string()),
            commit_sha: wire.source_version,
            status,
            raw_status: wire.result.or(wire.status).unwrap_or_default(),
            started_at_ms: date::parse_ms(wire.start_time.as_deref())
                .or_else(|| date::parse_ms(wire.queue_time.as_deref())),
            finished_at_ms: date::parse_ms(wire.finish_time.as_deref()),
            web_url: web_link(wire.links),
            workflow_id: definition_id.map(|id| id.to_string()),
            title: info("ci.message").map(|message| first_line(&message)),
            author: super::name_of(wire.requested_for),
            run_number: wire.build_number,
            trigger: wire.reason.as_deref().map(trigger),
            pull_request_number: info("pr.number").and_then(|number| number.parse().ok()),
            workflow_path: None,
        }
    }
}

fn status(status: Option<&str>, result: Option<&str>) -> CodePipelineStatus {
    match status {
        Some("completed") => match result {
            Some("succeeded") => CodePipelineStatus::Succeeded,
            Some("failed") => CodePipelineStatus::Failed,
            Some("canceled") => CodePipelineStatus::Cancelled,
            // partiallySucceeded, and what a later version adds.
            _ => CodePipelineStatus::Neutral,
        },
        Some("inProgress" | "cancelling") => CodePipelineStatus::Running,
        // notStarted, postponed.
        _ => CodePipelineStatus::Queued,
    }
}

fn trigger(reason: &str) -> CodePipelineTrigger {
    match reason {
        "individualCI" | "batchedCI" => CodePipelineTrigger::Push,
        "pullRequest" => CodePipelineTrigger::PullRequest,
        "manual" => CodePipelineTrigger::Manual,
        "schedule" => CodePipelineTrigger::Schedule,
        _ => CodePipelineTrigger::Other,
    }
}
