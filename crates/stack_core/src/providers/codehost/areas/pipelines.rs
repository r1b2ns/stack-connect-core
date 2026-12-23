//! CI: runs, their jobs and logs, running and stopping them.

use std::sync::Arc;

use crate::audit::AuditBinding;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::model::history::CodeRef;
use crate::providers::codehost::model::pipelines::{
    CodeCommitStatus, CodePipelineJob, CodePipelineRun, CodePipelineRunPage, CodeRunFilter,
    CodeWorkflow, CodeWorkflowInputValue,
};
use crate::providers::codehost::model::repository::CodeHostRepository;

#[async_trait::async_trait]
pub(crate) trait PipelinesApi: Send + Sync {
    async fn latest_run(
        &self,
        repository: &CodeHostRepository,
        reference: Option<&CodeRef>,
    ) -> Result<Option<CodePipelineRun>>;

    async fn runs(
        &self,
        repository: &CodeHostRepository,
        filter: &CodeRunFilter,
        cursor: Option<&str>,
    ) -> Result<CodePipelineRunPage>;

    async fn recent_runs(
        &self,
        repository: &CodeHostRepository,
        since_ms: i64,
    ) -> Result<Vec<CodePipelineRun>>;

    async fn run(
        &self,
        repository: &CodeHostRepository,
        id: &str,
    ) -> Result<Option<CodePipelineRun>>;

    async fn jobs(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Result<Vec<CodePipelineJob>>;

    async fn failing_log(
        &self,
        repository: &CodeHostRepository,
        job: &CodePipelineJob,
    ) -> Result<Option<String>>;

    async fn commit_statuses(
        &self,
        repository: &CodeHostRepository,
        shas: &[String],
        reference: Option<&CodeRef>,
    ) -> Result<Vec<CodeCommitStatus>>;

    async fn rerun_failed_jobs(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Result<()>;

    async fn rerun(
        &self,
        repository: &CodeHostRepository,
        run: &CodePipelineRun,
    ) -> Result<Option<CodePipelineRun>>;

    async fn cancel(&self, repository: &CodeHostRepository, run: &CodePipelineRun) -> Result<()>;

    async fn workflows(
        &self,
        repository: &CodeHostRepository,
        reference: &CodeRef,
    ) -> Result<Vec<CodeWorkflow>>;

    async fn dispatch(
        &self,
        repository: &CodeHostRepository,
        workflow: &CodeWorkflow,
        reference: &CodeRef,
        inputs: &[CodeWorkflowInputValue],
    ) -> Result<Option<CodePipelineRun>>;
}

/// The CI of a repository: Actions runs on GitHub, pipelines on GitLab, builds
/// on Azure DevOps. Reached via [`crate::CodeHostProvider::pipelines`].
#[derive(uniffi::Object)]
pub struct CodeHostPipelines {
    api: Arc<dyn PipelinesApi>,
    audit: AuditBinding,
}

impl CodeHostPipelines {
    pub(crate) fn new(api: Arc<dyn PipelinesApi>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { api, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CodeHostPipelines {
    /// The latest run on a branch or a tag (the default branch without one).
    pub async fn latest_run(
        &self,
        repository: CodeHostRepository,
        reference: Option<CodeRef>,
    ) -> Result<Option<CodePipelineRun>, CodeHostError> {
        self.audit
            .run(
                "code_pipelines.latest_run",
                self.api.latest_run(&repository, reference.as_ref()),
            )
            .await
    }

    /// The runs that match `filter`, newest first, 30 per page. In progress
    /// comes as one page (up to 200 on GitHub).
    pub async fn runs(
        &self,
        repository: CodeHostRepository,
        filter: CodeRunFilter,
        cursor: Option<String>,
    ) -> Result<CodePipelineRunPage, CodeHostError> {
        self.audit
            .run(
                "code_pipelines.runs",
                self.api.runs(&repository, &filter, cursor.as_deref()),
            )
            .await
    }

    /// The runs created since `since_ms`, on any branch: at most 100. One
    /// that started before and is still running is not among them: follow it
    /// with [`Self::run`]. On GitLab, those updated since.
    pub async fn recent_runs(
        &self,
        repository: CodeHostRepository,
        since_ms: i64,
    ) -> Result<Vec<CodePipelineRun>, CodeHostError> {
        self.audit
            .run(
                "code_pipelines.recent_runs",
                self.api.recent_runs(&repository, since_ms),
            )
            .await
    }

    /// One run; `None` when it is gone.
    pub async fn run(
        &self,
        repository: CodeHostRepository,
        run_id: String,
    ) -> Result<Option<CodePipelineRun>, CodeHostError> {
        self.audit
            .run("code_pipelines.run", self.api.run(&repository, &run_id))
            .await
    }

    /// The jobs of the latest attempt of a run, with their steps. While a
    /// GitHub run is live, the jobs of its workflow file that do not exist yet
    /// come as placeholders. A GitLab pipeline lists those it starts elsewhere
    /// too, without a log. Group them with [`crate::code_run_overview`].
    pub async fn jobs(
        &self,
        repository: CodeHostRepository,
        run: CodePipelineRun,
    ) -> Result<Vec<CodePipelineJob>, CodeHostError> {
        self.audit
            .run("code_pipelines.jobs", self.api.jobs(&repository, &run))
            .await
    }

    /// The last meaningful lines of a failed job's log (of the step that
    /// failed, when the host has it apart); `None` when the log expired.
    pub async fn failing_log(
        &self,
        repository: CodeHostRepository,
        job: CodePipelineJob,
    ) -> Result<Option<String>, CodeHostError> {
        self.audit
            .run(
                "code_pipelines.failing_log",
                self.api.failing_log(&repository, &job),
            )
            .await
    }

    /// The combined CI status of commits, for a list of them. Those without a
    /// run are left out. With `reference` this is one request; without it, one
    /// per commit, for the first 10.
    pub async fn commit_statuses(
        &self,
        repository: CodeHostRepository,
        commit_shas: Vec<String>,
        reference: Option<CodeRef>,
    ) -> Result<Vec<CodeCommitStatus>, CodeHostError> {
        self.audit
            .run(
                "code_pipelines.commit_statuses",
                self.api
                    .commit_statuses(&repository, &commit_shas, reference.as_ref()),
            )
            .await
    }

    /// Runs the failed jobs of a finished run again: the failed stages on Azure
    /// DevOps, where a classic build has none.
    ///
    /// # Errors
    /// [`CodeHostError::Rejected`] when the host does not take it (too old,
    /// still running), [`CodeHostError::MissingScope`] for a token that only
    /// reads.
    pub async fn rerun_failed_jobs(
        &self,
        repository: CodeHostRepository,
        run: CodePipelineRun,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_pipelines.rerun_failed_jobs",
                self.api.rerun_failed_jobs(&repository, &run),
            )
            .await
    }

    /// Runs everything again. Returns the new run on the hosts that start
    /// another one; `None` when it is a new attempt of the same run (GitHub).
    ///
    /// # Errors
    /// As [`Self::rerun_failed_jobs`].
    pub async fn rerun(
        &self,
        repository: CodeHostRepository,
        run: CodePipelineRun,
    ) -> Result<Option<CodePipelineRun>, CodeHostError> {
        self.audit
            .run("code_pipelines.rerun", self.api.rerun(&repository, &run))
            .await
    }

    /// Cancels a run.
    ///
    /// # Errors
    /// As [`Self::rerun_failed_jobs`]; `Rejected` when it is already over.
    pub async fn cancel(
        &self,
        repository: CodeHostRepository,
        run: CodePipelineRun,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run("code_pipelines.cancel", self.api.cancel(&repository, &run))
            .await
    }

    /// What can be started by hand at `reference`, with its inputs. GitHub:
    /// the active workflows that declare `workflow_dispatch` (the first 20
    /// files are read). Azure DevOps: the YAML pipelines of the repository.
    pub async fn workflows(
        &self,
        repository: CodeHostRepository,
        reference: CodeRef,
    ) -> Result<Vec<CodeWorkflow>, CodeHostError> {
        self.audit
            .run(
                "code_pipelines.workflows",
                self.api.workflows(&repository, &reference),
            )
            .await
    }

    /// Starts `workflow` at `reference`. A blank input is left to its default;
    /// a GitLab variable is sent as it is, blank too.
    /// Returns the new run, or `None` when it did not show up within a few
    /// seconds: it was still started.
    ///
    /// # Errors
    /// [`CodeHostError::Rejected`] when an input is not accepted.
    pub async fn dispatch(
        &self,
        repository: CodeHostRepository,
        workflow: CodeWorkflow,
        reference: CodeRef,
        inputs: Vec<CodeWorkflowInputValue>,
    ) -> Result<Option<CodePipelineRun>, CodeHostError> {
        self.audit
            .run(
                "code_pipelines.dispatch",
                self.api
                    .dispatch(&repository, &workflow, &reference, &inputs),
            )
            .await
    }
}
