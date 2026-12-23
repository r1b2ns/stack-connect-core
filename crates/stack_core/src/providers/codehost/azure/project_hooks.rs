//! The webhook a whole project shares: the events of its pipelines cannot be
//! narrowed to a repository, so one set of subscriptions carries them.

use std::collections::HashSet;

use reqwest::Url;
use serde::Deserialize;

use super::hooks::{known_events, HookScope};
use super::{is_same_id, AzureDevOps};
use crate::logging::{self, target};
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::segment;
use crate::providers::codehost::model::count;
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::webhooks::{
    CodeProjectWebhookCleanup, CodeWebhookConfig, CodeWebhookTarget,
};

/// The security namespace of the subscriptions, and its permission to delete
/// one: found by name, the id is of each organization.
const NAMESPACE: &str = "ServiceHooks";
const DELETE_ACTION: &str = "DeleteSubscriptions";

impl AzureDevOps {
    /// Who the viewer is is best effort.
    pub(super) async fn target_of(
        &self,
        repository: &CodeHostRepository,
    ) -> Result<CodeWebhookTarget> {
        let (ids, connection) = tokio::join!(self.repository_ids(repository), self.connection());
        let (ids, connection) = (ids?, connection.unwrap_or_default());
        let lowercase = |name: Option<String>| -> Vec<String> {
            name.map(|name| name.to_lowercase()).into_iter().collect()
        };
        Ok(CodeWebhookTarget {
            repository_id: ids.repository_id,
            project_id: ids.project_id,
            default_branch: ids.default_branch,
            actor_ids: lowercase(connection.user_id()),
            actor_logins: lowercase(connection.account()),
        })
    }

    /// Those already there stay: they carry the same secret.
    pub(super) async fn ensure_for_project(
        &self,
        project_id: &str,
        config: &CodeWebhookConfig,
    ) -> Result<()> {
        let current = self.subscriptions().await?;
        let mut missing = known_events(&config.events);
        missing.retain(|event| !event.is_of_repository);
        let mut stale = Vec::new();
        let mut seen = HashSet::new();
        for subscription in &current {
            let event = subscription.event_type.as_deref();
            if subscription.url() != Some(&config.url) {
                continue;
            }
            if subscription.is_active() && seen.insert(event) {
                missing.retain(|missing| Some(missing.name) != event);
            } else {
                stale.extend(subscription.id.as_deref());
            }
        }
        let scope = HookScope {
            project_id,
            repository_id: None,
        };
        self.subscribe(&missing, scope, config).await?;
        self.unsubscribe_quietly(&stale).await;
        Ok(())
    }

    pub(super) async fn can_unsubscribe_in(&self, project_id: &str) -> Result<bool> {
        let namespaces: Vec<NamespaceWire> = self
            .get_list(self.url("/_apis/securitynamespaces", &[])?)
            .await?;
        let (namespace, bit) = namespaces
            .iter()
            .find_map(NamespaceWire::delete_permission)
            .ok_or_else(|| {
                CodeHostError::invalid_response("the service hooks have no permission to delete")
            })?;
        let path = format!("/_apis/permissions/{}/{bit}", segment(namespace));
        let token = format!("PublisherSecurity/{project_id}");
        let answer: Vec<bool> = self
            .get_list(self.url(&path, &[("tokens", &token)])?)
            .await?;
        answer
            .first()
            .copied()
            .ok_or_else(|| CodeHostError::invalid_response("the permission check has no answer"))
    }

    /// Never another tool's subscription, nor a teammate's: one is only stale
    /// when it delivers to an address the app knows it had, or to the relay
    /// and the viewer made it.
    pub(super) async fn remove_stale_in(
        &self,
        project_id: &str,
        cleanup: &CodeProjectWebhookCleanup,
    ) -> Result<u32> {
        let (subscriptions, viewer) = tokio::join!(self.subscriptions(), self.viewer_id(None));
        let subscriptions = subscriptions?;
        let relay = cleanup
            .relay_url
            .as_deref()
            .and_then(|url| Url::parse(url.trim()).ok());
        let is_among = |urls: &[String], url: &str| urls.iter().any(|it| it == url);
        let stale: Vec<&str> = subscriptions
            .iter()
            .filter(|subscription| is_same_id(subscription.project_id(), Some(project_id)))
            .filter(|subscription| {
                let Some(url) = subscription.url() else {
                    return false;
                };
                if is_among(&cleanup.keeping, url) {
                    return false;
                }
                let is_own = || is_same_id(subscription.creator_id(), viewer.as_deref());
                is_among(&cleanup.previous_urls, url)
                    || (relay
                        .as_ref()
                        .is_some_and(|relay| is_relay_address(url, relay))
                        && is_own())
            })
            .filter_map(|subscription| subscription.id.as_deref())
            .collect();
        let refused = self.unsubscribe(&stale).await?;
        if refused > 0 {
            // The relay no longer knows them: Azure DevOps disables one whose
            // delivery is refused.
            logging::warn(target::CODE_HOST, || {
                format!("azureDevOps: {refused} stale subscriptions could not be deleted")
            });
        }
        Ok(count(stale.len() - refused))
    }
}

/// Whether `address` is one the relay at `relay` gives for Azure DevOps:
/// `/ci/azure/<id>`, or `/ci/azure-project/<id>` for a project.
fn is_relay_address(address: &str, relay: &Url) -> bool {
    let Ok(url) = Url::parse(address.trim()) else {
        return false;
    };
    let segments: Vec<&str> = url.path_segments().into_iter().flatten().collect();
    url.origin() == relay.origin()
        && matches!(segments[..], ["ci", "azure" | "azure-project", id] if !id.is_empty())
}

// MARK: - Wire types

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NamespaceWire {
    namespace_id: Option<String>,
    name: Option<String>,
    actions: Option<Vec<ActionWire>>,
}

#[derive(Deserialize)]
struct ActionWire {
    bit: Option<i64>,
    name: Option<String>,
}

impl NamespaceWire {
    /// Its id and the bit of the permission, when it is the one of the
    /// subscriptions.
    fn delete_permission(&self) -> Option<(&str, i64)> {
        let is = |name: &Option<String>, wanted: &str| {
            name.as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
        };
        if !is(&self.name, NAMESPACE) {
            return None;
        }
        let action = self
            .actions
            .iter()
            .flatten()
            .find(|action| is(&action.name, DELETE_ACTION))?;
        let id = self.namespace_id.as_deref().filter(|id| !id.is_empty())?;
        Some((id, action.bit.filter(|bit| *bit > 0)?))
    }
}

#[cfg(test)]
#[path = "project_hooks_tests.rs"]
mod tests;
