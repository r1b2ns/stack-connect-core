//! Project webhooks. Managing them takes the `api` scope and the Maintainer
//! role: GitLab answers 403 otherwise.
//!
//! An event is one of GitLab's flags (`pipeline_events`), on or off. The
//! secret comes back in `X-Gitlab-Token` with every delivery.

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{GitLab, FULL_PAGE};
use crate::providers::codehost::areas::webhooks::WebhooksApi;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::segment;
use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::webhooks::{all_events, CodeWebhook, CodeWebhookConfig};

#[async_trait::async_trait]
impl WebhooksApi for GitLab {
    /// The first 100.
    async fn webhooks(&self, repository: &CodeHostRepository) -> Result<Vec<CodeWebhook>> {
        let url = self.project_url(repository, "/hooks", &[("per_page", FULL_PAGE)])?;
        let hooks: Vec<HookWire> = self.http.get_json(url).await?;
        Ok(hooks.into_iter().map(Into::into).collect())
    }

    async fn create_webhook(
        &self,
        repository: &CodeHostRepository,
        config: &CodeWebhookConfig,
    ) -> Result<CodeWebhook> {
        let body = hook_body(&config.url, Some(&config.secret), &config.events);
        let created: HookWire = self
            .write(Method::POST, repository, "/hooks", Some(&body))
            .await?
            .json()?;
        Ok(created.into())
    }

    async fn update_webhook(
        &self,
        repository: &CodeHostRepository,
        id: &str,
        config: &CodeWebhookConfig,
    ) -> Result<()> {
        let body = hook_body(&config.url, Some(&config.secret), &config.events);
        self.write(Method::PUT, repository, &hook_path(id), Some(&body))
            .await?;
        Ok(())
    }

    /// GitLab wants the URL again, and keeps the secret when it is left out.
    async fn update_webhook_events(
        &self,
        repository: &CodeHostRepository,
        id: &str,
        events: &[String],
    ) -> Result<()> {
        let url = self.project_url(repository, &hook_path(id), &[])?;
        let hook: HookWire = self.http.get_json(url).await?;
        let address = hook
            .url
            .filter(|address| !address.is_empty())
            .ok_or_else(|| CodeHostError::invalid_response("the webhook has no address"))?;
        let body = hook_body(&address, None, events);
        self.write(Method::PUT, repository, &hook_path(id), Some(&body))
            .await?;
        Ok(())
    }

    async fn delete_webhook(&self, repository: &CodeHostRepository, id: &str) -> Result<()> {
        match self
            .write(Method::DELETE, repository, &hook_path(id), None)
            .await
        {
            Err(CodeHostError::NotFound) => Ok(()),
            other => other.map(|_| ()),
        }
    }
}

fn hook_path(id: &str) -> String {
    format!("/hooks/{}", segment(id))
}

/// Every flag is set, on or off: the ones left out would keep their value, or
/// GitLab's default, which has pushes on. The certificate is always checked.
fn hook_body(url: &str, secret: Option<&str>, events: &[String]) -> Value {
    let mut body = json!({
        "url": url,
        "push_events": false,
        "enable_ssl_verification": true,
    });
    if let Some(secret) = secret {
        body["token"] = secret.into();
    }
    for flag in all_events(CodeHostKind::GitLab) {
        body[flag] = events.iter().any(|event| event == flag).into();
    }
    body
}

#[derive(Deserialize)]
struct HookWire {
    id: i64,
    url: Option<String>,
    /// Until when GitLab stopped calling one that kept failing.
    disabled_until: Option<String>,
    /// The flags are among them.
    #[serde(flatten)]
    fields: Map<String, Value>,
}

impl From<HookWire> for CodeWebhook {
    fn from(wire: HookWire) -> Self {
        Self {
            id: wire.id.to_string(),
            url: wire.url,
            events: all_events(CodeHostKind::GitLab)
                .filter(|flag| wire.fields.get(*flag) == Some(&Value::Bool(true)))
                .map(str::to_string)
                .collect(),
            is_active: wire.disabled_until.is_none(),
        }
    }
}

#[cfg(test)]
#[path = "webhooks_tests.rs"]
mod tests;
