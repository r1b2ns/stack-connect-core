use std::sync::Arc;

use serde_json::{json, Value};

use super::super::test_support::*;
use super::*;
use crate::audit::AuditBinding;
use crate::providers::codehost::areas::webhooks::CodeHostWebhooks;
use crate::providers::codehost::model::webhooks::{code_webhook_events, CodeWebhookAlert};

const HOOK: &str = "https://push.example.com/ci/azure/r1";
const LIST: &str = "/northwind/_apis/hooks/subscriptions";
const ACTION: &str = "/northwind/_apis/hooks/consumers/webHooks/actions/httpRequest";
const CREATED: &str = "git.pullrequest.created";
const UPDATED: &str = "git.pullrequest.updated";

fn config(events: &[&str]) -> CodeWebhookConfig {
    CodeWebhookConfig {
        url: HOOK.into(),
        secret: "whsec-test".into(),
        events: events.iter().map(ToString::to_string).collect(),
    }
}

fn subscription(id: &str, url: &str, event: &str, status: &str) -> String {
    format!(
        r#"{{"id":"{id}","eventType":"{event}","status":"{status}","consumerInputs":{{"url":"{url}"}},
            "publisherInputs":{{"projectId":"{PROJECT_ID}"}},"createdBy":{{"id":"{ANA}"}}}}"#
    )
}

async fn has_subscriptions(host: &Host, items: &[String]) {
    host.get(LIST)
        .query("consumerId", "webHooks")
        .query("consumerActionId", "httpRequest")
        .body(&list(&items.join(",")))
        .await;
}

fn one(id: &str) -> String {
    format!("{LIST}/{id}")
}

/// `METHOD last-part` of every write.
async fn writes(host: &Host) -> Vec<String> {
    let mut calls = host.calls().await;
    calls.retain(|call| !call.starts_with("GET"));
    calls
        .iter()
        .map(|call| {
            let (method, path) = call.split_once(' ').unwrap();
            format!("{method} {}", path.rsplit('/').next().unwrap())
        })
        .collect()
}

#[tokio::test]
async fn the_subscriptions_of_an_address_are_one_webhook() {
    let host = Host::start().await;
    has_subscriptions(
        &host,
        &[
            subscription("s1", HOOK, "git.push", "enabled"),
            subscription(
                "s2",
                "https://other.example.com",
                "workitem.created",
                "enabled",
            ),
            subscription("s3", HOOK, "build.complete", "onProbation"),
            subscription(
                "s4",
                "https://other.example.com",
                "git.push",
                "disabledBySystem",
            ),
            r#"{"id":"s5","eventType":"git.push"}"#.to_string(),
        ],
    )
    .await;
    let webhooks = host.azure().webhooks(&repository()).await.unwrap();
    assert_eq!(webhooks.len(), 2);
    assert_eq!(webhooks[0].id, "s1,s3");
    assert_eq!(webhooks[0].url.as_deref(), Some(HOOK));
    // In the order they are asked for.
    assert_eq!(webhooks[0].events, ["build.complete", "git.push"]);
    assert!(webhooks[0].is_active && !webhooks[1].is_active);
    assert_eq!(webhooks[1].events, ["git.push", "workitem.created"]);
}

#[tokio::test]
async fn a_token_that_may_not_list_them_is_told() {
    let host = Host::start().await;
    host.get(LIST).status(401).body("").await;
    host.has_projects().await;
    assert_eq!(
        host.azure().webhooks(&repository()).await,
        Err(CodeHostError::MissingScope)
    );
}

#[tokio::test]
async fn a_webhook_is_a_subscription_for_each_event() {
    let separate =
        json!({ "basicAuthUsername": "stackconnect", "basicAuthPassword": "whsec-test" });
    let combined = json!({ "basicAuthCredentials": "stackconnect:whsec-test" });
    for (inputs, auth) in [
        (
            r#"[{"id":"url"},{"id":"basicAuthUsername"},{"id":"basicAuthPassword"}]"#,
            &separate,
        ),
        (r#"[{"id":"basicAuthCredentials"}]"#, &combined),
        ("null", &separate),
    ] {
        let host = Host::start().await;
        host.has_repository().await;
        host.get(ACTION)
            .body(&format!(r#"{{"inputDescriptors":{inputs}}}"#))
            .await;
        host.post(LIST)
            .body_contains("git.push")
            .body(&subscription("s2", HOOK, "git.push", "enabled"))
            .await;
        host.post(LIST)
            .body(&subscription("s1", HOOK, "build.complete", "enabled"))
            .await;
        let made = host
            .azure()
            .create_webhook(
                &repository(),
                &config(&["git.push", "build.complete", "unknown"]),
            )
            .await
            .unwrap();
        assert_eq!(made.id, "s1,s2");
        let sent = host.requests(LIST).await;
        assert_eq!(sent.len(), 2);
        let mut consumer = json!({ "url": HOOK, "resourceDetailsToSend": "all",
            "messagesToSend": "none", "detailedMessagesToSend": "none" });
        for (key, value) in auth.as_object().unwrap() {
            consumer[key] = value.clone();
        }
        let expected = |event: &str, version: &str, publisher: Value| {
            json!({ "publisherId": "tfs", "eventType": event, "resourceVersion": version,
                "consumerId": "webHooks", "consumerActionId": "httpRequest",
                "publisherInputs": publisher, "consumerInputs": consumer })
        };
        // A build's cannot be narrowed to a repository.
        assert_eq!(
            body(&sent[0]),
            expected("build.complete", "2.0", json!({ "projectId": PROJECT_ID }))
        );
        assert_eq!(
            body(&sent[1]),
            expected(
                "git.push",
                "1.0",
                json!({ "projectId": PROJECT_ID, "repository": "repo-1" })
            )
        );
    }
}

#[test]
fn every_event_the_app_asks_for_is_known() {
    let every: Vec<String> = all_events(CodeHostKind::AzureDevOps)
        .map(str::to_string)
        .collect();
    let known: Vec<&str> = known_events(&every).iter().map(|it| it.name).collect();
    assert_eq!(known, every);
    let of_repository = crate::code_webhook_repository_events(
        CodeHostKind::AzureDevOps,
        code_webhook_events(CodeHostKind::AzureDevOps, vec![CodeWebhookAlert::Release]),
    );
    assert_eq!(of_repository, ["git.push"]);
    assert!(known_events(&every)
        .iter()
        .all(|it| it.is_of_repository != is_project_event(it.name)));
}

fn is_project_event(name: &str) -> bool {
    !crate::code_webhook_project_events(CodeHostKind::AzureDevOps, vec![name.into()]).is_empty()
}

/// All of them, or none: the ones made are deleted when one is refused.
#[tokio::test]
async fn a_refused_event_undoes_the_others() {
    let refused = CodeHostError::Rejected {
        host_message: Some("Not a valid event".into()),
    };
    for (status, expected) in [(400, refused), (403, CodeHostError::NotAdmin)] {
        let host = Host::start().await;
        host.has_repository().await;
        host.post(LIST)
            .body_contains(UPDATED)
            .status(status)
            .body(r#"{"message":"Not a valid event"}"#)
            .await;
        host.post(LIST)
            .body(&subscription("s1", HOOK, CREATED, "enabled"))
            .await;
        host.delete(&one("s1")).status(204).mount().await;
        let result = host
            .azure()
            .create_webhook(&repository(), &config(&[CREATED, UPDATED]))
            .await;
        assert_eq!(result, Err(expected));
        assert_eq!(
            writes(&host).await,
            ["POST subscriptions", "POST subscriptions", "DELETE s1"]
        );
    }
}

#[tokio::test]
async fn a_webhook_without_a_known_event_is_not_made() {
    let host = Host::start().await;
    assert!(matches!(
        host.azure()
            .create_webhook(&repository(), &config(&["push"]))
            .await,
        Err(CodeHostError::InvalidArgument { .. })
    ));
    assert!(host.all_requests().await.is_empty());
}

#[tokio::test]
async fn an_update_makes_what_is_missing_then_deletes_the_rest() {
    let host = Host::start().await;
    host.has_repository().await;
    let old = "https://old.example.com/ci/azure/r1";
    has_subscriptions(
        &host,
        &[
            subscription("kept", HOOK, CREATED, "enabled"),
            subscription("copy", HOOK, CREATED, "enabled"),
            subscription("disabled", HOOK, UPDATED, "disabledBySystem"),
            subscription("unwanted", HOOK, "git.push", "enabled"),
            // Named by the id: it moves to the new address.
            subscription("moved", old, CREATED, "enabled"),
            subscription("others", "https://other.example.com", CREATED, "enabled"),
        ],
    )
    .await;
    host.post(LIST)
        .body(&subscription("new", HOOK, UPDATED, "enabled"))
        .await;
    for id in ["copy", "unwanted"] {
        host.delete(&one(id)).status(204).mount().await;
    }
    // One the person may not delete costs nothing but its deliveries.
    host.delete(&one("disabled")).status(403).body("").await;
    host.azure()
        .update_webhook(&repository(), "kept,moved", &config(&[CREATED, UPDATED]))
        .await
        .unwrap();
    assert_eq!(
        writes(&host).await,
        [
            "POST subscriptions",
            "DELETE copy",
            "DELETE disabled",
            "DELETE unwanted",
            "DELETE moved",
        ]
    );
}

#[tokio::test]
async fn events_are_only_taken_off() {
    let host = Host::start().await;
    has_subscriptions(
        &host,
        &[
            subscription("s1", HOOK, CREATED, "enabled"),
            subscription("s2", HOOK, "git.push", "enabled"),
        ],
    )
    .await;
    host.delete(&one("s2")).status(204).mount().await;
    let azure = host.azure();
    let events =
        |names: &[&str]| -> Vec<String> { names.iter().map(ToString::to_string).collect() };
    // A new one needs the secret.
    assert_eq!(
        azure
            .update_webhook_events(&repository(), "s1,s2", &events(&[CREATED, UPDATED]))
            .await,
        Err(CodeHostError::Rejected { host_message: None })
    );
    assert!(writes(&host).await.is_empty());
    azure
        .update_webhook_events(&repository(), "s1,s2", &events(&[CREATED]))
        .await
        .unwrap();
    assert_eq!(writes(&host).await, ["DELETE s2"]);
}

#[tokio::test]
async fn deleting_goes_through_every_subscription() {
    let host = Host::start().await;
    host.delete(&one("s1")).status(401).body("").await;
    // s2 is already gone.
    host.delete(&one("s3")).status(204).mount().await;
    let azure = host.azure();
    assert_eq!(
        azure.delete_webhook(&repository(), "s1, s2,,s3").await,
        Err(CodeHostError::NotAdmin)
    );
    assert_eq!(writes(&host).await, ["DELETE s1", "DELETE s2", "DELETE s3"]);
    assert_eq!(azure.delete_webhook(&repository(), "s2").await, Ok(()));
}

fn handle(host: &Host) -> Arc<CodeHostWebhooks> {
    CodeHostWebhooks::new(Arc::new(host.azure()), AuditBinding::new(None))
}

/// The relay's webhook is made once its leftovers are known.
#[tokio::test]
async fn ensuring_never_makes_one_blindly() {
    let host = Host::start().await;
    host.has_projects().await;
    host.get(LIST).status(401).body("").await;
    let result = handle(&host).ensure(repository(), config(&[CREATED])).await;
    assert_eq!(result, Err(CodeHostError::MissingScope));
    assert!(writes(&host).await.is_empty());
}

#[tokio::test]
async fn aligning_does_without_what_the_person_may_not_delete() {
    let host = Host::start().await;
    has_subscriptions(
        &host,
        &[
            subscription("s1", HOOK, CREATED, "enabled"),
            subscription("s2", HOOK, "git.push", "enabled"),
        ],
    )
    .await;
    host.delete(&one("s2")).status(403).body("").await;
    let webhooks = handle(&host);
    let align = |events: &[&str]| {
        let events = events.iter().map(ToString::to_string).collect();
        webhooks.align_events(repository(), HOOK.into(), events)
    };
    assert_eq!(align(&[CREATED]).await, Ok(true));
    assert_eq!(align(&["git.push", CREATED]).await, Ok(false));
    assert_eq!(writes(&host).await, ["DELETE s2"]);
}
