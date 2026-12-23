//! The connected code host account.

use std::sync::Arc;

use reqwest::Url;

use super::areas::contents::CodeHostContents;
use super::areas::deployments::CodeHostDeployments;
use super::areas::feed::CodeHostFeed;
use super::areas::history::CodeHostHistory;
use super::areas::issues::CodeHostIssues;
use super::areas::pipelines::CodeHostPipelines;
use super::areas::pull_requests::CodeHostPullRequests;
use super::areas::releases::CodeHostReleases;
use super::areas::repositories::CodeHostRepositories;
use super::areas::settings::CodeHostRepositorySettings;
use super::areas::webhooks::CodeHostWebhooks;
use super::areas::CodeHostApi;
use super::azure::{AzureDevOps, SITE};
use super::error::CodeHostError;
use super::github::{GitHub, DEFAULT_BASE_URL};
use super::gitlab::GitLab;
use super::kind::{CodeHostCapability, CodeHostKind};
use super::logic::instance_address::{code_instance_address, CodeInstanceAddress};
use super::logic::organization::organization_in;
use super::model::CodeHostUser;
use crate::audit::{AuditBinding, AuditTarget};
use crate::error::StackError;
use crate::ports::{CredentialStore, DebugLogger};

/// The credential keys the host's store answers, per account.
const TOKEN_KEY: &str = "token";
const BASE_URL_KEY: &str = "baseUrl";
const INSTANCE_URL_KEY: &str = "instanceUrl";
const ORGANIZATION_KEY: &str = "organization";

/// The adapter of `kind` for the account `account_id`.
///
/// # Errors
/// See [`crate::connect_code_host`].
pub(crate) fn connect(
    kind: CodeHostKind,
    account_id: &str,
    store: &dyn CredentialStore,
    debug_logger: Option<Arc<dyn DebugLogger>>,
) -> Result<Arc<dyn CodeHostApi>, StackError> {
    let secret = |key: &str| {
        store
            .secret(account_id.to_string(), key.to_string())
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let invalid =
        |key: &str| StackError::invalid_credentials(format!("`{key}` is missing or not valid"));
    match kind {
        CodeHostKind::GitHub => {
            let token = secret(TOKEN_KEY).ok_or_else(|| invalid(TOKEN_KEY))?;
            let base = secret(BASE_URL_KEY);
            let base = api_root(base.as_deref().unwrap_or(DEFAULT_BASE_URL))
                .ok_or_else(|| invalid(BASE_URL_KEY))?;
            Ok(Arc::new(GitHub::new(&token, base, debug_logger)?))
        }
        CodeHostKind::GitLab => {
            let token = secret(TOKEN_KEY).ok_or_else(|| invalid(TOKEN_KEY))?;
            let typed = secret(INSTANCE_URL_KEY).unwrap_or_default();
            let instance = match code_instance_address(typed) {
                CodeInstanceAddress::Valid { url } => api_root(&url),
                CodeInstanceAddress::Insecure | CodeInstanceAddress::Invalid => None,
            }
            .ok_or_else(|| invalid(INSTANCE_URL_KEY))?;
            Ok(Arc::new(GitLab::new(&token, &instance, debug_logger)?))
        }
        CodeHostKind::AzureDevOps => {
            let token = secret(TOKEN_KEY).ok_or_else(|| invalid(TOKEN_KEY))?;
            let organization = secret(ORGANIZATION_KEY)
                .and_then(|typed| organization_in(&typed))
                .ok_or_else(|| invalid(ORGANIZATION_KEY))?;
            let site = api_root(SITE).ok_or_else(|| invalid(ORGANIZATION_KEY))?;
            Ok(Arc::new(AzureDevOps::new(
                &token,
                organization,
                &site,
                debug_logger,
            )?))
        }
    }
}

/// `address` as the root of an API: https, without credentials, a query or a
/// fragment. The token goes with every request to it.
fn api_root(address: &str) -> Option<Url> {
    let url = Url::parse(address).ok()?;
    let is_root = url.scheme() == "https"
        && url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    is_root.then_some(url)
}

/// A connected GitHub, GitLab or Azure DevOps account, built by
/// [`crate::connect_code_host`]. Its handles share one HTTP client and what
/// was polled: keep the provider rather than reconnecting per call.
///
/// Separate from [`crate::Provider`], like [`crate::FirebaseProvider`]: a code
/// host has none of the store capabilities.
#[derive(uniffi::Object)]
pub struct CodeHostProvider {
    host: CodeHostKind,
    api: Arc<dyn CodeHostApi>,
    audit: AuditBinding,
}

impl CodeHostProvider {
    pub(crate) fn new(
        host: CodeHostKind,
        api: Arc<dyn CodeHostApi>,
        audit: Option<AuditTarget>,
    ) -> Arc<Self> {
        Arc::new(Self {
            host,
            api,
            audit: AuditBinding::new(audit),
        })
    }

    fn audit(&self) -> AuditBinding {
        AuditBinding::new(self.audit.target().cloned())
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CodeHostProvider {
    pub fn host(&self) -> CodeHostKind {
        self.host
    }

    /// What this host has beyond what every one does: hide the rest. A call
    /// for what it lacks is [`CodeHostError::Unsupported`].
    pub fn capabilities(&self) -> Vec<CodeHostCapability> {
        self.host.capabilities()
    }

    pub fn supports(&self, capability: CodeHostCapability) -> bool {
        self.host.capabilities().contains(&capability)
    }

    /// The user the token belongs to. Also how to check that a token works. On
    /// Azure DevOps the organization, as it is spelled there: store it as the
    /// account's `organization`.
    ///
    /// # Errors
    /// [`CodeHostError::InvalidToken`] when the host does not accept it,
    /// [`CodeHostError::InstanceNotFound`] when no GitLab answers at the
    /// address of the account, [`CodeHostError::OrganizationNotFound`] when
    /// Azure DevOps has no such organization. A server name that does not
    /// resolve is [`CodeHostError::Offline`]: with a connection, the address is
    /// wrong.
    pub async fn current_user(&self) -> Result<CodeHostUser, CodeHostError> {
        self.audit
            .run("code_host.current_user", self.api.current_user())
            .await
    }

    /// The account's repositories, search, stars, watching and forks.
    pub fn repositories(&self) -> Arc<CodeHostRepositories> {
        CodeHostRepositories::new(self.api.clone(), self.audit())
    }

    /// Branches, tags, commits and pushes.
    pub fn history(&self) -> Arc<CodeHostHistory> {
        CodeHostHistory::new(self.api.clone(), self.audit())
    }

    /// Directories, files and the README.
    pub fn contents(&self) -> Arc<CodeHostContents> {
        CodeHostContents::new(self.api.clone(), self.audit())
    }

    /// CI runs, jobs, logs and starting them.
    pub fn pipelines(&self) -> Arc<CodeHostPipelines> {
        CodeHostPipelines::new(self.api.clone(), self.audit())
    }

    /// Deployments that wait for an approval.
    pub fn deployments(&self) -> Arc<CodeHostDeployments> {
        CodeHostDeployments::new(self.api.clone(), self.audit())
    }

    /// Pull requests, reviews and merging.
    pub fn pull_requests(&self) -> Arc<CodeHostPullRequests> {
        CodeHostPullRequests::new(self.api.clone(), self.audit())
    }

    /// Issues and their comments.
    pub fn issues(&self) -> Arc<CodeHostIssues> {
        CodeHostIssues::new(self.api.clone(), self.audit())
    }

    /// Releases.
    pub fn releases(&self) -> Arc<CodeHostReleases> {
        CodeHostReleases::new(self.api.clone(), self.audit())
    }

    /// The activity feed and the inbox.
    pub fn feed(&self) -> Arc<CodeHostFeed> {
        CodeHostFeed::new(self.api.clone(), self.audit())
    }

    /// Repository settings and branch rules.
    pub fn settings(&self) -> Arc<CodeHostRepositorySettings> {
        CodeHostRepositorySettings::new(self.api.clone(), self.audit())
    }

    /// Repository webhooks.
    pub fn webhooks(&self) -> Arc<CodeHostWebhooks> {
        CodeHostWebhooks::new(self.api.clone(), self.audit())
    }
}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;
