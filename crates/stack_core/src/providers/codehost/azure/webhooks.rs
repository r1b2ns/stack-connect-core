//! The webhook of a repository: the group of subscriptions that deliver to
//! one address (see [`super::hooks`]). Its id is all of theirs.

use std::collections::{BTreeSet, HashSet};

use super::hooks::{known_events, HookScope, SubscriptionWire};
use super::AzureDevOps;
use crate::providers::codehost::areas::webhooks::WebhooksApi;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::webhooks::{
    all_events, CodeProjectWebhookCleanup, CodeWebhook, CodeWebhookConfig, CodeWebhookTarget,
};

#[async_trait::async_trait]
impl WebhooksApi for AzureDevOps {
    /// Those of the whole organization.
    async fn webhooks(&self, _repository: &CodeHostRepository) -> Result<Vec<CodeWebhook>> {
        let subscriptions = self.subscriptions().await?;
        let mut seen = HashSet::new();
        Ok(subscriptions
            .iter()
            .filter_map(SubscriptionWire::url)
            .filter(|url| seen.insert(*url))
            .map(|url| {
                let group: Vec<&SubscriptionWire> = subscriptions
                    .iter()
                    .filter(|subscription| subscription.url() == Some(url))
                    .collect();
                webhook(url, &group)
            })
            .collect())
    }

    async fn create_webhook(
        &self,
        repository: &CodeHostRepository,
        config: &CodeWebhookConfig,
    ) -> Result<CodeWebhook> {
        let events = known_events(&config.events);
        if events.is_empty() {
            return Err(CodeHostError::invalid_argument(
                "none of the events is one of Azure DevOps",
            ));
        }
        let ids = self.repository_ids(repository).await?;
        let scope = HookScope {
            project_id: &ids.project_id,
            repository_id: Some(&ids.repository_id),
        };
        let made = self.subscribe(&events, scope, config).await?;
        Ok(webhook(&config.url, &made.iter().collect::<Vec<_>>()))
    }

    /// Makes the subscriptions that are missing at the address, then deletes
    /// the others and the copies. Those that stay keep their secret.
    async fn update_webhook(
        &self,
        repository: &CodeHostRepository,
        id: &str,
        config: &CodeWebhookConfig,
    ) -> Result<()> {
        let ids = subscription_ids(id);
        let current: Vec<SubscriptionWire> = self
            .subscriptions()
            .await?
            .into_iter()
            .filter(|subscription| {
                subscription.url() == Some(&config.url)
                    || subscription
                        .id
                        .as_deref()
                        .is_some_and(|id| ids.contains(&id))
            })
            .collect();
        let mut missing = known_events(&config.events);
        let mut stale = Vec::new();
        for subscription in &current {
            let place = missing.iter().position(|event| {
                // One that is disabled delivers nothing: another takes its place.
                subscription.url() == Some(&config.url)
                    && subscription.is_active()
                    && subscription.event_type.as_deref() == Some(event.name)
            });
            match place {
                Some(place) => {
                    missing.remove(place);
                }
                None => stale.extend(subscription.id.as_deref()),
            }
        }
        if !missing.is_empty() {
            let ids = self.repository_ids(repository).await?;
            let scope = HookScope {
                project_id: &ids.project_id,
                repository_id: Some(&ids.repository_id),
            };
            self.subscribe(&missing, scope, config).await?;
        }
        // What is wanted is in place: the others only deliver too much.
        self.unsubscribe_quietly(&stale).await;
        Ok(())
    }

    /// Only takes events off: a new one needs the secret.
    async fn update_webhook_events(
        &self,
        _repository: &CodeHostRepository,
        id: &str,
        events: &[String],
    ) -> Result<()> {
        let ids = subscription_ids(id);
        let mut current = self.subscriptions().await?;
        current.retain(|subscription| {
            subscription
                .id
                .as_deref()
                .is_some_and(|id| ids.contains(&id))
        });
        let has = |event: &String| {
            current
                .iter()
                .any(|subscription| subscription.event_type.as_ref() == Some(event))
        };
        if !events.iter().all(has) {
            return Err(CodeHostError::Rejected { host_message: None });
        }
        let stale: Vec<&str> = current
            .iter()
            .filter(|subscription| {
                subscription
                    .event_type
                    .as_ref()
                    .is_some_and(|event| !events.contains(event))
            })
            .filter_map(|subscription| subscription.id.as_deref())
            .collect();
        refusals(self.unsubscribe(&stale).await?)
    }

    async fn delete_webhook(&self, _repository: &CodeHostRepository, id: &str) -> Result<()> {
        refusals(self.unsubscribe(&subscription_ids(id)).await?)
    }

    async fn webhook_target(&self, repository: &CodeHostRepository) -> Result<CodeWebhookTarget> {
        self.target_of(repository).await
    }

    async fn ensure_project_webhook(
        &self,
        project_id: &str,
        config: &CodeWebhookConfig,
    ) -> Result<()> {
        self.ensure_for_project(project_id, config).await
    }

    async fn can_delete_project_webhooks(&self, project_id: &str) -> Result<bool> {
        self.can_unsubscribe_in(project_id).await
    }

    async fn remove_stale_project_webhooks(
        &self,
        project_id: &str,
        cleanup: &CodeProjectWebhookCleanup,
    ) -> Result<u32> {
        self.remove_stale_in(project_id, cleanup).await
    }
}

/// An error when the person may not delete some of them.
fn refusals(refused: usize) -> Result<()> {
    if refused > 0 {
        return Err(CodeHostError::NotAdmin);
    }
    Ok(())
}

fn subscription_ids(webhook_id: &str) -> Vec<&str> {
    webhook_id
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .collect()
}

fn webhook(url: &str, subscriptions: &[&SubscriptionWire]) -> CodeWebhook {
    let events: BTreeSet<&str> = subscriptions
        .iter()
        .filter_map(|subscription| subscription.event_type.as_deref())
        .collect();
    let known: Vec<&str> = all_events(CodeHostKind::AzureDevOps)
        .filter(|event| events.contains(event))
        .collect();
    let others = events
        .iter()
        .copied()
        .filter(|event| !known.contains(event));
    let ids: Vec<&str> = subscriptions
        .iter()
        .filter_map(|subscription| subscription.id.as_deref())
        .collect();
    CodeWebhook {
        id: ids.join(","),
        url: Some(url.to_string()),
        events: known
            .iter()
            .copied()
            .chain(others)
            .map(str::to_string)
            .collect(),
        is_active: subscriptions
            .iter()
            .all(|subscription| subscription.is_active()),
    }
}

#[cfg(test)]
#[path = "webhooks_tests.rs"]
mod tests;
