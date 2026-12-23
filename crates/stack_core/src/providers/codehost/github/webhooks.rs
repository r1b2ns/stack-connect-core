//! Repository webhooks.

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{GitHub, FULL_PAGE};
use crate::providers::codehost::areas::webhooks::WebhooksApi;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{segment, Answer, Refusals};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::webhooks::{CodeWebhook, CodeWebhookConfig};

#[async_trait::async_trait]
impl WebhooksApi for GitHub {
    /// The first 100: GitHub takes 20 per event.
    async fn webhooks(&self, repository: &CodeHostRepository) -> Result<Vec<CodeWebhook>> {
        let url = self.repository_url(repository, "/hooks", &[("per_page", FULL_PAGE)])?;
        let hooks: Vec<HookWire> = self.http.get_json(url).await?;
        Ok(hooks.into_iter().map(Into::into).collect())
    }

    async fn create_webhook(
        &self,
        repository: &CodeHostRepository,
        config: &CodeWebhookConfig,
    ) -> Result<CodeWebhook> {
        let mut body = hook_body(config);
        body["name"] = "web".into();
        let hook: HookWire = self
            .write_hook(repository, Method::POST, "/hooks", Some(&body))
            .await?
            .json()?;
        Ok(hook.into())
    }

    async fn update_webhook(
        &self,
        repository: &CodeHostRepository,
        id: &str,
        config: &CodeWebhookConfig,
    ) -> Result<()> {
        let body = hook_body(config);
        self.write_hook(repository, Method::PATCH, &path(id), Some(&body))
            .await?;
        Ok(())
    }

    /// Without `config`, which GitHub would replace whole, secret included.
    async fn update_webhook_events(
        &self,
        repository: &CodeHostRepository,
        id: &str,
        events: &[String],
    ) -> Result<()> {
        let body = json!({ "active": true, "events": events });
        self.write_hook(repository, Method::PATCH, &path(id), Some(&body))
            .await?;
        Ok(())
    }

    async fn delete_webhook(&self, repository: &CodeHostRepository, id: &str) -> Result<()> {
        match self
            .write_hook(repository, Method::DELETE, &path(id), None)
            .await
        {
            Ok(_) | Err(CodeHostError::NotFound) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

impl GitHub {
    async fn write_hook(
        &self,
        repository: &CodeHostRepository,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Answer> {
        let url = self.repository_url(repository, path, &[])?;
        self.http
            .write(method, url, body, Refusals::default())
            .await
    }
}

fn path(id: &str) -> String {
    format!("/hooks/{}", segment(id))
}

/// JSON deliveries signed with the secret, over a checked TLS connection.
fn hook_body(config: &CodeWebhookConfig) -> Value {
    json!({
        "active": true,
        "events": config.events,
        "config": {
            "url": config.url,
            "content_type": "json",
            "secret": config.secret,
            "insecure_ssl": "0",
        },
    })
}

#[derive(Deserialize)]
struct HookWire {
    id: i64,
    active: Option<bool>,
    events: Option<Vec<String>>,
    config: Option<HookConfigWire>,
}

#[derive(Deserialize)]
struct HookConfigWire {
    url: Option<String>,
}

impl From<HookWire> for CodeWebhook {
    fn from(wire: HookWire) -> Self {
        Self {
            id: wire.id.to_string(),
            url: wire.config.and_then(|config| config.url),
            events: wire.events.unwrap_or_default(),
            is_active: wire.active.unwrap_or(false),
        }
    }
}

#[cfg(test)]
#[path = "webhooks_tests.rs"]
mod tests;
