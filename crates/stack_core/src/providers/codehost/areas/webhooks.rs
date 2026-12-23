//! The webhooks of a repository, which feed push notifications.

use std::sync::Arc;

use super::unsupported;
use crate::audit::AuditBinding;
use crate::logging::{self, target};
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::kind::{CodeHostCapability, CodeHostKind};
use crate::providers::codehost::logic::relay_webhooks::RelayWebhookPlan;
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::webhooks::{
    code_webhook_is_up_to_date, without_security_events, CodeProjectWebhookCleanup, CodeWebhook,
    CodeWebhookConfig, CodeWebhookTarget,
};

#[async_trait::async_trait]
pub(crate) trait WebhooksApi: Send + Sync {
    async fn webhooks(&self, repository: &CodeHostRepository) -> Result<Vec<CodeWebhook>>;

    async fn create_webhook(
        &self,
        repository: &CodeHostRepository,
        config: &CodeWebhookConfig,
    ) -> Result<CodeWebhook>;

    async fn update_webhook(
        &self,
        repository: &CodeHostRepository,
        id: &str,
        config: &CodeWebhookConfig,
    ) -> Result<()>;

    async fn update_webhook_events(
        &self,
        repository: &CodeHostRepository,
        id: &str,
        events: &[String],
    ) -> Result<()>;

    /// One that is already gone counts as deleted.
    async fn delete_webhook(&self, repository: &CodeHostRepository, id: &str) -> Result<()>;

    async fn webhook_target(&self, _repository: &CodeHostRepository) -> Result<CodeWebhookTarget> {
        unsupported(CodeHostCapability::ProjectWebhooks)
    }

    async fn ensure_project_webhook(
        &self,
        _project_id: &str,
        _config: &CodeWebhookConfig,
    ) -> Result<()> {
        unsupported(CodeHostCapability::ProjectWebhooks)
    }

    async fn can_delete_project_webhooks(&self, _project_id: &str) -> Result<bool> {
        unsupported(CodeHostCapability::ProjectWebhooks)
    }

    async fn remove_stale_project_webhooks(
        &self,
        _project_id: &str,
        _cleanup: &CodeProjectWebhookCleanup,
    ) -> Result<u32> {
        unsupported(CodeHostCapability::ProjectWebhooks)
    }
}

/// GitHub hides what a token may not manage behind a 404.
fn is_permission_refusal(error: &CodeHostError) -> bool {
    matches!(error, CodeHostError::MissingScope | CodeHostError::NotFound)
}

/// Puts one webhook with `config` on the repository: see
/// [`CodeHostWebhooks::ensure`].
async fn ensure(
    api: &dyn WebhooksApi,
    repository: &CodeHostRepository,
    config: &CodeWebhookConfig,
) -> Result<()> {
    let existing = match api.webhooks(repository).await {
        // A token may create one without listing them.
        Err(error)
            if repository.host != CodeHostKind::AzureDevOps && is_permission_refusal(&error) =>
        {
            Vec::new()
        }
        other => other?,
    };
    let plan = RelayWebhookPlan::new(&config.url, &existing, repository.host);
    let without_security = CodeWebhookConfig {
        events: without_security_events(&config.events),
        ..config.clone()
    };
    let replaced = match put(api, repository, &plan, config).await {
        // A repository without the security features refuses the whole list.
        Err(CodeHostError::Rejected { .. })
            if without_security.events.len() < config.events.len() =>
        {
            put(api, repository, &plan, &without_security).await?
        }
        other => other?,
    };
    for leftover in replaced.into_iter().chain(plan.delete.iter().copied()) {
        // The right one is in place: these only fail to deliver.
        if let Err(error) = api.delete_webhook(repository, &leftover.id).await {
            logging::warn(target::CODE_HOST, || {
                format!("a webhook no longer in use was not deleted: {error}")
            });
        }
    }
    Ok(())
}

/// Updates the webhook of `plan`, or creates one. Returns the leftover it
/// could not reuse.
async fn put<'a>(
    api: &dyn WebhooksApi,
    repository: &CodeHostRepository,
    plan: &RelayWebhookPlan<'a>,
    config: &CodeWebhookConfig,
) -> Result<Option<&'a CodeWebhook>> {
    let Some(webhook) = plan.update else {
        api.create_webhook(repository, config).await?;
        return Ok(None);
    };
    match api.update_webhook(repository, &webhook.id, config).await {
        Err(error) if plan.reuses_leftover && is_permission_refusal(&error) => {
            api.create_webhook(repository, config).await?;
            Ok(Some(webhook))
        }
        other => other.map(|()| None),
    }
}

/// See [`CodeHostWebhooks::align_events`].
async fn align_events(
    api: &dyn WebhooksApi,
    repository: &CodeHostRepository,
    url: &str,
    events: &[String],
) -> Result<bool> {
    let webhooks = api.webhooks(repository).await?;
    let outdated = webhooks
        .iter()
        .find(|webhook| webhook.url.as_deref() == Some(url))
        .filter(|webhook| !code_webhook_is_up_to_date(webhook.events.clone(), events.to_vec()));
    let Some(webhook) = outdated else {
        return Ok(false);
    };
    let without_security = without_security_events(events);
    match api
        .update_webhook_events(repository, &webhook.id, events)
        .await
    {
        Err(CodeHostError::Rejected { .. }) if without_security.len() < events.len() => {
            api.update_webhook_events(repository, &webhook.id, &without_security)
                .await?;
        }
        // Those it could not take off only deliver what nobody asked for.
        Err(CodeHostError::NotAdmin) => logging::warn(target::CODE_HOST, || {
            "the events no longer wanted could not be taken off a webhook".to_string()
        }),
        other => other?,
    }
    Ok(true)
}

/// See [`CodeHostWebhooks::remove_by_url`].
async fn remove_by_url(
    api: &dyn WebhooksApi,
    repository: &CodeHostRepository,
    url: &str,
) -> Result<()> {
    for webhook in api.webhooks(repository).await? {
        if webhook.url.as_deref() == Some(url) {
            api.delete_webhook(repository, &webhook.id).await?;
        }
    }
    Ok(())
}

/// The webhooks of a repository. Reached via
/// [`crate::CodeHostProvider::webhooks`]. Managing them takes the admin role
/// and, on GitHub, `admin:repo_hook` (classic token) or "Webhooks: Read and
/// write" (fine-grained). Without either GitHub answers
/// [`CodeHostError::NotFound`]. On GitLab it takes the `api` scope and the
/// Maintainer role, else [`CodeHostError::MissingScope`].
///
/// On Azure DevOps a webhook is a group of service hook subscriptions, one for
/// each event, that deliver to one address. The token needs "Service Hooks:
/// Read & write", else [`CodeHostError::MissingScope`]; the person, the
/// permissions of the project on its subscriptions, else
/// [`CodeHostError::NotAdmin`]. Each delivery carries the secret as the
/// password of a Basic authentication.
///
/// The events to ask for are in [`crate::code_webhook_events`].
#[derive(uniffi::Object)]
pub struct CodeHostWebhooks {
    api: Arc<dyn WebhooksApi>,
    audit: AuditBinding,
}

impl CodeHostWebhooks {
    pub(crate) fn new(api: Arc<dyn WebhooksApi>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { api, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CodeHostWebhooks {
    /// The webhooks of the repository. Their secrets are never readable.
    pub async fn list(
        &self,
        repository: CodeHostRepository,
    ) -> Result<Vec<CodeWebhook>, CodeHostError> {
        self.audit
            .run("code_webhooks.list", self.api.webhooks(&repository))
            .await
    }

    /// Creates a webhook.
    ///
    /// # Errors
    /// [`CodeHostError::Rejected`] when the host refuses it (an event it does
    /// not have, one that already delivers there).
    pub async fn create(
        &self,
        repository: CodeHostRepository,
        config: CodeWebhookConfig,
    ) -> Result<CodeWebhook, CodeHostError> {
        self.audit
            .run(
                "code_webhooks.create",
                self.api.create_webhook(&repository, &config),
            )
            .await
    }

    /// Replaces everything a webhook is made of, secret included, and turns it
    /// on. On Azure DevOps the subscriptions already in place keep their secret.
    pub async fn update(
        &self,
        repository: CodeHostRepository,
        webhook_id: String,
        config: CodeWebhookConfig,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_webhooks.update",
                self.api.update_webhook(&repository, &webhook_id, &config),
            )
            .await
    }

    /// Changes the events of a webhook, keeping its secret, and turns it on.
    /// Azure DevOps only takes events off: a new one is
    /// [`CodeHostError::Rejected`], since it needs the secret.
    pub async fn update_events(
        &self,
        repository: CodeHostRepository,
        webhook_id: String,
        events: Vec<String>,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_webhooks.update_events",
                self.api
                    .update_webhook_events(&repository, &webhook_id, &events),
            )
            .await
    }

    /// Deletes a webhook. One that is already gone counts as deleted.
    pub async fn delete(
        &self,
        repository: CodeHostRepository,
        webhook_id: String,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_webhooks.delete",
                self.api.delete_webhook(&repository, &webhook_id),
            )
            .await
    }

    /// Makes one webhook deliver to the push relay as `config` says: the one
    /// that already does is updated, else one left over from a relay no longer
    /// in use, else a new one. Other leftovers of that relay are deleted, best
    /// effort; no other webhook is touched. A repository that refuses the
    /// security events gets the rest.
    ///
    /// # Errors
    /// [`CodeHostError::NotFound`] and [`CodeHostError::MissingScope`] when the
    /// token or the person may not manage webhooks.
    pub async fn ensure(
        &self,
        repository: CodeHostRepository,
        config: CodeWebhookConfig,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_webhooks.ensure",
                ensure(self.api.as_ref(), &repository, &config),
            )
            .await
    }

    /// Brings the events of the webhook that delivers to `url` in line with
    /// `events`. Whether it had to change: `false` also when there is none.
    pub async fn align_events(
        &self,
        repository: CodeHostRepository,
        url: String,
        events: Vec<String>,
    ) -> Result<bool, CodeHostError> {
        self.audit
            .run(
                "code_webhooks.align_events",
                align_events(self.api.as_ref(), &repository, &url, &events),
            )
            .await
    }

    /// Deletes the webhook that delivers to `url`. None counts as deleted.
    pub async fn remove_by_url(
        &self,
        repository: CodeHostRepository,
        url: String,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_webhooks.remove_by_url",
                remove_by_url(self.api.as_ref(), &repository, &url),
            )
            .await
    }

    /// The ids and names the deliveries of a repository, and the viewer's own
    /// among them, are told by.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on Azure DevOps.
    pub async fn target(
        &self,
        repository: CodeHostRepository,
    ) -> Result<CodeWebhookTarget, CodeHostError> {
        self.audit
            .run("code_webhooks.target", self.api.webhook_target(&repository))
            .await
    }

    /// Makes one webhook deliver the project events of `config` (see
    /// [`crate::code_webhook_project_events`]; the others are left out) for
    /// every repository of the project. One already there keeps its secret.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on Azure DevOps,
    /// [`CodeHostError::MissingScope`] when the token may not manage webhooks,
    /// [`CodeHostError::NotAdmin`] when the person may not: nothing is left
    /// half done.
    pub async fn ensure_for_project(
        &self,
        project_id: String,
        config: CodeWebhookConfig,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_webhooks.ensure_for_project",
                self.api.ensure_project_webhook(&project_id, &config),
            )
            .await
    }

    /// Whether the person may delete the webhooks of the project: ask before
    /// making any, since one they cannot delete stays.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on Azure DevOps; any other means
    /// it could not be told.
    pub async fn can_delete_for_project(&self, project_id: String) -> Result<bool, CodeHostError> {
        self.audit
            .run(
                "code_webhooks.can_delete_for_project",
                self.api.can_delete_project_webhooks(&project_id),
            )
            .await
    }

    /// Deletes the webhooks of the project left over from a relay that forgot
    /// them, never another tool's or a teammate's. How many were deleted: one
    /// the person may not delete is left, and stops once its delivery fails.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] except on Azure DevOps,
    /// [`CodeHostError::MissingScope`] when the token may not manage webhooks.
    pub async fn remove_stale_for_project(
        &self,
        project_id: String,
        cleanup: CodeProjectWebhookCleanup,
    ) -> Result<u32, CodeHostError> {
        self.audit
            .run(
                "code_webhooks.remove_stale_for_project",
                self.api
                    .remove_stale_project_webhooks(&project_id, &cleanup),
            )
            .await
    }
}
