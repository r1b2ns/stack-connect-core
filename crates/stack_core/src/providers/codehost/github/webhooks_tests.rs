use super::*;
use crate::audit::AuditBinding;
use crate::providers::codehost::areas::webhooks::CodeHostWebhooks;
use crate::providers::codehost::github::test_support::{body, repository, Host};
use std::sync::Arc;

const HOOKS: &str = "/repos/octocat/hello/hooks";
const URL: &str = "https://push.example.com/ci/github/0a6f3f9e-5b0c-4d55-9c0e-0d5a2c7b1f10";
const FORMER: &str = "https://old.example.com/ci/github/0a6f3f9e-5b0c-4d55-9c0e-0d5a2c7b1f11";
const FOREIGN: &str = "https://ci.example.org/github-webhook/";

fn webhooks(host: &Host) -> Arc<CodeHostWebhooks> {
    CodeHostWebhooks::new(Arc::new(host.github()), AuditBinding::new(None))
}

fn events(names: &[&str]) -> Vec<String> {
    names.iter().map(ToString::to_string).collect()
}

fn config(names: &[&str]) -> CodeWebhookConfig {
    CodeWebhookConfig {
        url: URL.into(),
        secret: "whsec-1".into(),
        events: events(names),
    }
}

async fn host_with_hooks(hooks: &[(i64, &str, &[&str])]) -> Host {
    let host = Host::start().await;
    let hooks: Vec<Value> = hooks
        .iter()
        .map(|(id, url, events)| {
            json!({ "id": id, "active": true, "events": events, "config": { "url": url } })
        })
        .collect();
    host.get(HOOKS).body(&json!(hooks).to_string()).await;
    host
}

/// Every request but the listing, as `METHOD path`.
async fn writes(host: &Host) -> Vec<String> {
    let mut calls = host.calls().await;
    calls.retain(|call| !call.starts_with("GET "));
    calls
}

#[tokio::test]
async fn a_webhook_is_created_signed_and_over_tls() {
    let host = host_with_hooks(&[(1, FOREIGN, &["push"])]).await;
    host.post(HOOKS).status(201).body(r#"{"id":9}"#).await;
    webhooks(&host)
        .ensure(repository(), config(&["workflow_run"]))
        .await
        .unwrap();
    assert_eq!(writes(&host).await, [format!("POST {HOOKS}")]);
    assert_eq!(
        body(&host.requests(HOOKS).await[1]),
        json!({
            "name": "web", "active": true, "events": ["workflow_run"],
            "config": { "url": URL, "content_type": "json", "secret": "whsec-1", "insecure_ssl": "0" },
        })
    );
}

#[tokio::test]
async fn the_webhook_already_there_is_updated_and_former_ones_go() {
    let host = host_with_hooks(&[(1, FOREIGN, &[]), (2, FORMER, &[]), (3, URL, &[])]).await;
    host.patch(&format!("{HOOKS}/3")).body("{}").await;
    // A leftover that stays only fails to deliver.
    host.delete(&format!("{HOOKS}/2"))
        .status(403)
        .body("{}")
        .await;
    webhooks(&host)
        .ensure(repository(), config(&["workflow_run"]))
        .await
        .unwrap();
    assert_eq!(
        writes(&host).await,
        [format!("PATCH {HOOKS}/3"), format!("DELETE {HOOKS}/2")]
    );
}

#[tokio::test]
async fn a_former_webhook_is_reused() {
    let host = host_with_hooks(&[(2, FORMER, &[])]).await;
    host.patch(&format!("{HOOKS}/2")).body("{}").await;
    webhooks(&host)
        .ensure(repository(), config(&["workflow_run"]))
        .await
        .unwrap();
    let patch = &host.requests(&format!("{HOOKS}/2")).await[0];
    assert_eq!(body(patch)["config"]["url"], URL);
}

#[tokio::test]
async fn a_former_webhook_that_cannot_change_is_replaced() {
    let host = host_with_hooks(&[(2, FORMER, &[])]).await;
    host.patch(&format!("{HOOKS}/2"))
        .status(403)
        .body("{}")
        .await;
    host.post(HOOKS).status(201).body(r#"{"id":9}"#).await;
    host.delete(&format!("{HOOKS}/2")).status(204).mount().await;
    webhooks(&host)
        .ensure(repository(), config(&["workflow_run"]))
        .await
        .unwrap();
    assert_eq!(
        writes(&host).await,
        [
            format!("PATCH {HOOKS}/2"),
            format!("POST {HOOKS}"),
            format!("DELETE {HOOKS}/2")
        ]
    );
}

#[tokio::test]
async fn refused_security_events_are_left_out() {
    let host = host_with_hooks(&[]).await;
    host.post(HOOKS)
        .body_contains("dependabot_alert")
        .status(422)
        .body(r#"{"message":"Validation Failed"}"#)
        .await;
    host.post(HOOKS).status(201).body(r#"{"id":9}"#).await;
    let webhooks = webhooks(&host);
    webhooks
        .ensure(
            repository(),
            config(&["workflow_run", "dependabot_alert", "code_scanning_alert"]),
        )
        .await
        .unwrap();
    let last = host.requests(HOOKS).await.pop().unwrap();
    assert_eq!(body(&last)["events"], json!(["workflow_run"]));
}

#[tokio::test]
async fn a_refusal_without_security_events_is_not_tried_again() {
    let host = host_with_hooks(&[]).await;
    host.post(HOOKS)
        .status(422)
        .body(r#"{"message":"Validation Failed"}"#)
        .await;
    let result = webhooks(&host)
        .ensure(repository(), config(&["workflow_run"]))
        .await;
    assert!(matches!(result, Err(CodeHostError::Rejected { .. })));
    assert_eq!(writes(&host).await.len(), 1);
}

#[tokio::test]
async fn who_may_not_manage_webhooks_is_told() {
    for (status, expected) in [
        (404, CodeHostError::NotFound),
        (403, CodeHostError::MissingScope),
        (401, CodeHostError::InvalidToken),
    ] {
        let host = Host::start().await;
        host.get(HOOKS).status(status).body("{}").await;
        host.post(HOOKS).status(status).body("{}").await;
        let result = webhooks(&host)
            .ensure(repository(), config(&["workflow_run"]))
            .await;
        assert_eq!(result, Err(expected));
    }
}

#[tokio::test]
async fn events_are_aligned_without_touching_the_secret() {
    let host = host_with_hooks(&[(3, URL, &["workflow_run"])]).await;
    let path = format!("{HOOKS}/3");
    host.patch(&path)
        .body_contains("secret_scanning_alert")
        .status(422)
        .body("{}")
        .await;
    host.patch(&path).body("{}").await;
    let webhooks = webhooks(&host);
    let align = |names: &[&str]| webhooks.align_events(repository(), URL.into(), events(names));
    assert_eq!(align(&["workflow_run"]).await, Ok(false));
    assert!(writes(&host).await.is_empty());
    let changed = align(&["workflow_run", "star", "secret_scanning_alert"]).await;
    assert_eq!(changed, Ok(true));
    let last = host.requests(&path).await.pop().unwrap();
    assert_eq!(
        body(&last),
        json!({ "active": true, "events": ["workflow_run", "star"] })
    );
    let gone = webhooks
        .align_events(repository(), FORMER.into(), events(&["star"]))
        .await;
    assert_eq!(gone, Ok(false));
}

#[tokio::test]
async fn a_webhook_is_removed_by_its_address() {
    let host = host_with_hooks(&[(1, FOREIGN, &[]), (3, URL, &[])]).await;
    let webhooks = webhooks(&host);
    // Someone deleted it in between: 404.
    webhooks
        .remove_by_url(repository(), URL.into())
        .await
        .unwrap();
    webhooks
        .remove_by_url(repository(), FORMER.into())
        .await
        .unwrap();
    assert_eq!(writes(&host).await, [format!("DELETE {HOOKS}/3")]);
}
