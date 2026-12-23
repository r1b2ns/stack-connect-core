//! Service hook subscriptions, what a webhook is made of here: one for each
//! event, all of the organization, each narrowed to a project and, for the
//! events of Git, to a repository.
//!
//! They take Service Hooks with Read & write, and the "View subscriptions" and
//! "Edit subscriptions" permissions of the project; deleting one also "Delete
//! subscriptions". The first is of the token
//! ([`CodeHostError::MissingScope`]), the others of the person
//! ([`CodeHostError::NotAdmin`]).

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::AzureDevOps;
use crate::logging::{self, target};
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::segment;
use crate::providers::codehost::model::webhooks::CodeWebhookConfig;

const SUBSCRIPTIONS: &str = "/_apis/hooks/subscriptions";
/// Who delivers: Azure DevOps' own web hooks, as an HTTP POST.
const CONSUMER: &str = "webHooks";
const CONSUMER_ACTION: &str = "httpRequest";
/// The user name of the Basic authentication each delivery carries; the
/// password is the secret.
const DELIVERY_USER: &str = "stackconnect";

/// An event a subscription can be of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct HookEvent {
    pub(super) name: &'static str,
    publisher: &'static str,
    version: &'static str,
    /// Those of a pipeline can only be narrowed to a project.
    pub(super) is_of_repository: bool,
}

const fn of_pipelines(name: &'static str) -> HookEvent {
    HookEvent {
        name,
        publisher: "pipelines",
        version: "5.1-preview.1",
        is_of_repository: false,
    }
}

const fn of_git(name: &'static str, version: &'static str) -> HookEvent {
    HookEvent {
        name,
        publisher: "tfs",
        version,
        is_of_repository: true,
    }
}

/// Every event, in the order they are made.
const EVENTS: [HookEvent; 11] = [
    of_pipelines("ms.vss-pipelines.run-state-changed-event"),
    of_pipelines("ms.vss-pipelines.stage-state-changed-event"),
    of_pipelines("ms.vss-pipelines.job-state-changed-event"),
    HookEvent {
        name: "build.complete",
        publisher: "tfs",
        version: "2.0",
        is_of_repository: false,
    },
    of_pipelines("ms.vss-pipelinechecks-events.approval-pending"),
    of_pipelines("ms.vss-pipelinechecks-events.approval-completed"),
    of_git("git.pullrequest.created", "1.0"),
    of_git("git.pullrequest.updated", "1.0"),
    of_git("git.pullrequest.merged", "1.0"),
    of_git("ms.vss-code.git-pullrequest-comment-event", "2.0"),
    of_git("git.push", "1.0"),
];

/// The known events among `names`, once each.
pub(super) fn known_events(names: &[String]) -> Vec<HookEvent> {
    EVENTS
        .into_iter()
        .filter(|event| names.iter().any(|name| name == event.name))
        .collect()
}

/// What a subscription is narrowed to.
#[derive(Debug, Clone, Copy)]
pub(super) struct HookScope<'a> {
    pub(super) project_id: &'a str,
    /// For the events of Git.
    pub(super) repository_id: Option<&'a str>,
}

/// How the organization names the inputs of the Basic authentication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BasicAuthInputs {
    /// `basicAuthUsername` and `basicAuthPassword`.
    Separate,
    /// `basicAuthCredentials`, as `user:password`.
    Combined,
}

impl AzureDevOps {
    /// Every subscription of the organization that delivers to an address.
    pub(super) async fn subscriptions(&self) -> Result<Vec<SubscriptionWire>> {
        let query = [
            ("consumerId", CONSUMER),
            ("consumerActionId", CONSUMER_ACTION),
        ];
        let url = self.url(SUBSCRIPTIONS, &query)?;
        self.read_scoped(self.get_list(url)).await
    }

    /// One subscription for each of `events`, or none: when one is refused,
    /// those made before it are deleted.
    pub(super) async fn subscribe(
        &self,
        events: &[HookEvent],
        scope: HookScope<'_>,
        config: &CodeWebhookConfig,
    ) -> Result<Vec<SubscriptionWire>> {
        if events.is_empty() {
            return Ok(Vec::new());
        }
        let auth = self.basic_auth_inputs().await?;
        let mut made: Vec<SubscriptionWire> = Vec::new();
        for event in events {
            let body = subscription_body(*event, scope, config, auth);
            match self.create_subscription(&body).await {
                Ok(subscription) => made.push(subscription),
                Err(error) => {
                    let ids: Vec<&str> =
                        made.iter().filter_map(|made| made.id.as_deref()).collect();
                    self.unsubscribe_quietly(&ids).await;
                    return Err(error);
                }
            }
        }
        Ok(made)
    }

    async fn create_subscription(&self, body: &Value) -> Result<SubscriptionWire> {
        let url = self.url(SUBSCRIPTIONS, &[])?;
        match self.write(Method::POST, url, Some(body)).await {
            // The token lists them: it is the person who may not make one.
            Err(CodeHostError::MissingScope) => Err(CodeHostError::NotAdmin),
            other => other?.json(),
        }
    }

    /// Deletes each of `ids`; one already gone counts as deleted. One the
    /// person may not delete does not stop the others: how many those were.
    pub(super) async fn unsubscribe(&self, ids: &[&str]) -> Result<usize> {
        let mut refused = 0;
        for id in ids {
            let url = self.url(&format!("{SUBSCRIPTIONS}/{}", segment(id)), &[])?;
            match self.write(Method::DELETE, url, None).await {
                Ok(_) | Err(CodeHostError::NotFound) => {}
                Err(CodeHostError::MissingScope) => refused += 1,
                Err(error) => return Err(error),
            }
        }
        Ok(refused)
    }

    /// [`Self::unsubscribe`] for what is no longer needed: a failure is only
    /// logged.
    pub(super) async fn unsubscribe_quietly(&self, ids: &[&str]) {
        let left = match self.unsubscribe(ids).await {
            Ok(0) => return,
            Ok(refused) => format!("{refused} refused"),
            Err(error) => error.to_string(),
        };
        logging::warn(target::CODE_HOST, || {
            format!("azureDevOps: subscriptions no longer in use were not deleted: {left}")
        });
    }

    /// Asked of the organization: the names are documented in two ways. When
    /// they cannot be read, or are neither, the separate ones.
    async fn basic_auth_inputs(&self) -> Result<BasicAuthInputs> {
        let path = format!("/_apis/hooks/consumers/{CONSUMER}/actions/{CONSUMER_ACTION}");
        let action = self
            .read_scoped(self.get_json::<ConsumerActionWire>(self.url(&path, &[])?))
            .await;
        let inputs = match action {
            Err(error) if error.is_account_wide() || error == CodeHostError::MissingScope => {
                return Err(error)
            }
            other => other
                .ok()
                .and_then(|action| action.input_descriptors)
                .unwrap_or_default(),
        };
        let has = |id: &str| inputs.iter().any(|input| input.id.as_deref() == Some(id));
        Ok(
            if has("basicAuthCredentials") && !has("basicAuthPassword") {
                BasicAuthInputs::Combined
            } else {
                BasicAuthInputs::Separate
            },
        )
    }
}

fn subscription_body(
    event: HookEvent,
    scope: HookScope<'_>,
    config: &CodeWebhookConfig,
    auth: BasicAuthInputs,
) -> Value {
    let mut publisher = json!({ "projectId": scope.project_id });
    if let Some(repository) = scope.repository_id.filter(|_| event.is_of_repository) {
        publisher["repository"] = repository.into();
    }
    let mut consumer = json!({
        "url": config.url,
        "resourceDetailsToSend": "all",
        "messagesToSend": "none",
        "detailedMessagesToSend": "none",
    });
    match auth {
        BasicAuthInputs::Separate => {
            consumer["basicAuthUsername"] = DELIVERY_USER.into();
            consumer["basicAuthPassword"] = config.secret.as_str().into();
        }
        BasicAuthInputs::Combined => {
            consumer["basicAuthCredentials"] = format!("{DELIVERY_USER}:{}", config.secret).into();
        }
    }
    json!({
        "publisherId": event.publisher,
        "eventType": event.name,
        "resourceVersion": event.version,
        "consumerId": CONSUMER,
        "consumerActionId": CONSUMER_ACTION,
        "publisherInputs": publisher,
        "consumerInputs": consumer,
    })
}

// MARK: - Wire types

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SubscriptionWire {
    pub(super) id: Option<String>,
    pub(super) event_type: Option<String>,
    status: Option<String>,
    #[serde(default)]
    consumer_inputs: Option<Map<String, Value>>,
    #[serde(default)]
    publisher_inputs: Option<Map<String, Value>>,
    created_by: Option<super::Identity>,
}

impl SubscriptionWire {
    /// Where it delivers.
    pub(super) fn url(&self) -> Option<&str> {
        let url = self.consumer_inputs.as_ref()?.get("url")?.as_str()?;
        (!url.is_empty()).then_some(url)
    }

    pub(super) fn project_id(&self) -> Option<&str> {
        self.publisher_inputs.as_ref()?.get("projectId")?.as_str()
    }

    pub(super) fn creator_id(&self) -> Option<&str> {
        self.created_by.as_ref()?.id.as_deref()
    }

    /// One that failed is on probation, still delivering, before it is
    /// disabled.
    pub(super) fn is_active(&self) -> bool {
        self.status.as_deref().is_none_or(|status| {
            ["enabled", "onProbation"]
                .iter()
                .any(|active| active.eq_ignore_ascii_case(status))
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConsumerActionWire {
    input_descriptors: Option<Vec<InputWire>>,
}

#[derive(Deserialize)]
struct InputWire {
    id: Option<String>,
}
