//! A repository's settings and the rules of its branches.

use std::sync::Arc;

use crate::audit::AuditBinding;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::settings::{
    CodeBranchRules, CodeRepositorySettings, CodeSettingChange,
};

#[async_trait::async_trait]
pub(crate) trait SettingsApi: Send + Sync {
    async fn settings(&self, repository: &CodeHostRepository) -> Result<CodeRepositorySettings>;

    async fn apply_setting(
        &self,
        repository: &CodeHostRepository,
        change: &CodeSettingChange,
    ) -> Result<()>;

    async fn branch_rules(
        &self,
        repository: &CodeHostRepository,
        branch: &str,
    ) -> Result<Option<CodeBranchRules>>;

    async fn save_branch_rules(
        &self,
        repository: &CodeHostRepository,
        rules: &CodeBranchRules,
    ) -> Result<CodeBranchRules>;

    async fn remove_branch_rules(
        &self,
        repository: &CodeHostRepository,
        branch: &str,
    ) -> Result<()>;
}

/// The settings of a repository. Reached via
/// [`crate::CodeHostProvider::settings`].
#[derive(uniffi::Object)]
pub struct CodeHostRepositorySettings {
    api: Arc<dyn SettingsApi>,
    audit: AuditBinding,
}

impl CodeHostRepositorySettings {
    pub(crate) fn new(api: Arc<dyn SettingsApi>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { api, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CodeHostRepositorySettings {
    /// The settings, and what the person may change.
    pub async fn read(
        &self,
        repository: CodeHostRepository,
    ) -> Result<CodeRepositorySettings, CodeHostError> {
        self.audit
            .run("code_settings.read", self.api.settings(&repository))
            .await
    }

    /// Makes one change. Show it meanwhile with
    /// [`crate::code_settings_applying`], and go back when this fails. Renaming
    /// a repository changes its path: read it again (on GitLab it only changes
    /// the name shown).
    ///
    /// # Errors
    /// [`CodeHostError::NotApplied`] when the host took the request and kept
    /// the old value (a policy above the repository),
    /// [`CodeHostError::PlanRequired`], [`CodeHostError::MissingScope`],
    /// [`CodeHostError::NotAdmin`] and [`CodeHostError::Rejected`] when it
    /// refused, [`CodeHostError::InvalidArgument`] for a setting of another
    /// host.
    pub async fn apply(
        &self,
        repository: CodeHostRepository,
        change: CodeSettingChange,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_settings.apply",
                self.api.apply_setting(&repository, &change),
            )
            .await
    }

    /// The rules that protect a branch; `None` when nothing does.
    ///
    /// # Errors
    /// [`CodeHostError::PlanRequired`] for a private repository on GitHub's
    /// free plan.
    pub async fn branch_rules(
        &self,
        repository: CodeHostRepository,
        branch: String,
    ) -> Result<Option<CodeBranchRules>, CodeHostError> {
        self.audit
            .run(
                "code_settings.branch_rules",
                self.api.branch_rules(&repository, &branch),
            )
            .await
    }

    /// Protects a branch with `rules`, replacing those it had, and returns
    /// them as the host then has them. GitLab takes the old ones off first and
    /// gets them back when it refuses the new ones; after a lost connection,
    /// read them again. On Azure DevOps only the policies that change are
    /// written: one shared with other branches changes for them too, and one
    /// turned off is only taken off this branch.
    ///
    /// # Errors
    /// As [`Self::branch_rules`] and [`Self::apply`].
    pub async fn save_branch_rules(
        &self,
        repository: CodeHostRepository,
        rules: CodeBranchRules,
    ) -> Result<CodeBranchRules, CodeHostError> {
        self.audit
            .run(
                "code_settings.save_branch_rules",
                self.api.save_branch_rules(&repository, &rules),
            )
            .await
    }

    /// Stops protecting a branch: on Azure DevOps, takes every policy off it.
    ///
    /// # Errors
    /// As [`Self::apply`].
    pub async fn remove_branch_rules(
        &self,
        repository: CodeHostRepository,
        branch: String,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_settings.remove_branch_rules",
                self.api.remove_branch_rules(&repository, &branch),
            )
            .await
    }
}
