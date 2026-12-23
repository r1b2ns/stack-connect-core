//! CI runs, their jobs, the workflows that can be started by hand and the
//! deployments waiting for someone.

use super::history::CodeRef;
use super::CodeHostUser;

/// Where a run, a job or a step is: its state and, once finished, how it
/// ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodePipelineStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Skipped,
    /// Finished, neither green nor red: GitHub `neutral` and
    /// `action_required`, GitLab `manual`, Azure DevOps `partiallySucceeded`.
    Neutral,
}

impl CodePipelineStatus {
    /// Queued or running.
    pub(crate) fn is_live(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodePipelineTrigger {
    Push,
    PullRequest,
    /// Started by hand.
    Manual,
    Schedule,
    Other,
}

/// A GitHub Actions run, a GitLab pipeline or an Azure DevOps build.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodePipelineRun {
    pub id: String,
    /// The workflow or definition name.
    pub name: Option<String>,
    pub branch: Option<String>,
    pub commit_sha: Option<String>,
    pub status: CodePipelineStatus,
    /// The host's own words (`in_progress`, `timed_out`).
    pub raw_status: String,
    pub started_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
    pub web_url: Option<String>,
    /// The workflow or definition it belongs to (GitHub, Azure DevOps).
    pub workflow_id: Option<String>,
    /// What triggered it, in people's words: the commit's first line.
    pub title: Option<String>,
    pub author: Option<String>,
    /// The number people see.
    pub run_number: Option<String>,
    pub trigger: Option<CodePipelineTrigger>,
    /// The pull request it ran for.
    pub pull_request_number: Option<i64>,
    /// GitHub: the workflow file it ran.
    pub workflow_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodePipelineRunPage {
    pub items: Vec<CodePipelineRun>,
    /// Asks for the next page; `None` on the last one. Opaque.
    pub next_cursor: Option<String>,
}

/// Why a queued job is not running yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodePipelineJobHold {
    /// It waits for an earlier stage, or for the jobs it needs.
    PreviousStage,
    /// It waits for someone to start or approve it.
    ManualApproval,
}

/// One job of a run. Jobs not started yet are listed too.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodePipelineJob {
    pub id: String,
    pub run_id: String,
    pub name: String,
    /// GitLab, Azure DevOps.
    pub stage: Option<String>,
    pub status: CodePipelineStatus,
    pub raw_status: String,
    pub started_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
    pub web_url: Option<String>,
    /// In order; empty on GitLab.
    pub steps: Vec<CodePipelineStep>,
    /// GitLab: its failure does not fail the run.
    pub allows_failure: bool,
    /// `None` when it is just queued, or started.
    pub hold: Option<CodePipelineJobHold>,
    /// GitHub: the names of the jobs it needs.
    pub waits_for: Vec<String>,
    /// The host has no such job yet: it comes from the workflow file (GitHub)
    /// or the timeline (Azure DevOps), and has no log.
    pub is_placeholder: bool,
    /// GitHub: which attempt of the run it belongs to.
    pub attempt: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodePipelineStep {
    /// GitHub's step number, from 1; the record's order on Azure DevOps.
    pub number: i64,
    pub name: String,
    pub status: CodePipelineStatus,
    /// Azure DevOps: the step's log.
    pub log_id: Option<String>,
    /// Azure DevOps: why it failed.
    pub error_messages: Vec<String>,
}

/// What the runs list is narrowed by; an empty one is every run.
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct CodeRunFilter {
    #[uniffi(default = None)]
    pub reference: Option<CodeRef>,
    #[uniffi(default = None)]
    pub status: Option<CodeRunStatusFilter>,
    /// Only the runs this user started.
    #[uniffi(default = None)]
    pub requested_by: Option<CodeHostUser>,
    /// Only the runs of this commit (its full SHA).
    #[uniffi(default = None)]
    pub commit_sha: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeRunStatusFilter {
    Failed,
    /// Running or queued.
    InProgress,
}

/// A commit's combined CI status.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeCommitStatus {
    pub commit_sha: String,
    pub status: CodePipelineStatus,
}

/// A workflow (GitHub), the project's pipeline (GitLab) or a definition
/// (Azure DevOps) that can be started by hand.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeWorkflow {
    pub id: String,
    pub name: String,
    pub path: Option<String>,
    pub inputs: Vec<CodeWorkflowInput>,
    pub web_url: Option<String>,
    /// It takes free variables besides `inputs` (GitLab, Azure DevOps).
    pub accepts_variables: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeWorkflowInput {
    pub name: String,
    pub summary: Option<String>,
    pub kind: CodeWorkflowInputKind,
    pub default_value: Option<String>,
    /// The values of a choice; empty otherwise.
    pub options: Vec<String>,
    pub is_required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeWorkflowInputKind {
    /// Free text, environments included.
    Text,
    /// One of the options.
    Choice,
    Boolean,
    /// A number, typed as text.
    Number,
}

/// One value a workflow is started with.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeWorkflowInputValue {
    pub name: String,
    pub value: String,
}

/// A deployment of a run waiting for a reviewer of its environment (GitHub).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodePendingDeployment {
    /// What the review is sent with.
    pub environment_id: i64,
    pub environment_name: String,
    /// The viewer is one of the environment's reviewers.
    pub viewer_can_approve: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeDeploymentDecision {
    Approved,
    Rejected,
}

/// Whether a deployment waits for approvals (GitLab).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeDeploymentApprovalStatus {
    /// The host's own word (`blocked`, `running`).
    pub raw_status: String,
    /// Approvals still missing.
    pub pending_approvals: u32,
    /// It waits: for approvals, or for its manual job.
    pub is_blocked: bool,
    /// It waits for approvals. Blocked without missing any, only its manual
    /// job has to be started.
    pub awaits_approval: bool,
}

/// A deployment to approve or reject (GitLab). Name it by `deployment_id`, or
/// by the job that deploys, or by its run: the first known is used.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeDeploymentApprovalRequest {
    pub decision: CodeDeploymentDecision,
    #[uniffi(default = None)]
    pub deployment_id: Option<String>,
    /// Also the job started once nothing is missing.
    #[uniffi(default = None)]
    pub job_id: Option<String>,
    #[uniffi(default = None)]
    pub run_id: Option<String>,
    #[uniffi(default = None)]
    pub comment: Option<String>,
}

/// How [`CodeDeploymentApprovalRequest`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeDeploymentApprovalOutcome {
    Decided,
    /// It no longer waits, or someone decided first. Nothing changed.
    AlreadyDecided,
    /// It waits for its manual job, not for an approval: nothing was approved
    /// or started.
    ManualJobOnly,
    /// Approved, and its job could not be started.
    ApprovedJobNotStarted,
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A run of `main` at commit `abc`, with nothing else known.
    pub(crate) fn run(id: &str, status: CodePipelineStatus) -> CodePipelineRun {
        CodePipelineRun {
            id: id.into(),
            name: Some("CI".into()),
            branch: Some("main".into()),
            commit_sha: Some("abc".into()),
            status,
            raw_status: String::new(),
            started_at_ms: None,
            finished_at_ms: None,
            web_url: None,
            workflow_id: None,
            title: None,
            author: None,
            run_number: None,
            trigger: None,
            pull_request_number: None,
            workflow_path: None,
        }
    }

    pub(crate) fn job(id: &str, name: &str, status: CodePipelineStatus) -> CodePipelineJob {
        CodePipelineJob {
            id: id.into(),
            run_id: "r".into(),
            name: name.into(),
            stage: None,
            status,
            raw_status: String::new(),
            started_at_ms: None,
            finished_at_ms: None,
            web_url: None,
            steps: vec![],
            allows_failure: false,
            hold: None,
            waits_for: vec![],
            is_placeholder: false,
            attempt: None,
        }
    }
}
