use super::*;
use crate::providers::codehost::gitlab::test_support::{at, body, repository, Host};
use crate::providers::codehost::model::webhooks::{code_webhook_events, CodeWebhookAlert};

const RELAY: &str = "https://push.example.com/gitlab/42";

fn config(events: &[&str]) -> CodeWebhookConfig {
    CodeWebhookConfig {
        url: RELAY.into(),
        secret: "whsec-test".into(),
        events: events.iter().map(ToString::to_string).collect(),
    }
}

/// What is sent for `config(&["pipeline_events", "job_events"])`.
fn sent_body(secret: Option<&str>) -> Value {
    let mut body = json!({
        "url": RELAY,
        "push_events": false,
        "enable_ssl_verification": true,
        "pipeline_events": true,
        "job_events": true,
        "merge_requests_events": false,
        "note_events": false,
        "deployment_events": false,
        "releases_events": false,
        "tag_push_events": false,
    });
    if let Some(secret) = secret {
        body["token"] = secret.into();
    }
    body
}

#[tokio::test]
async fn a_webhook_lists_the_events_that_are_on() {
    let host = Host::start().await;
    host.get(&at("/hooks"))
        .body(
            r#"[{"id":1,"url":"https://ci.example.com","push_events":true,"job_events":true,
                 "pipeline_events":true,"note_events":false,"disabled_until":null},
                {"id":2,"url":"https://old.example.com","disabled_until":"2026-12-09T10:00:00Z"}]"#,
        )
        .await;
    let webhooks = host.gitlab().webhooks(&repository()).await.unwrap();
    assert_eq!(webhooks[0].id, "1");
    assert_eq!(webhooks[0].events, ["pipeline_events", "job_events"]);
    assert!(webhooks[0].is_active);
    assert!(webhooks[1].events.is_empty() && !webhooks[1].is_active);
}

#[tokio::test]
async fn every_flag_is_sent_on_or_off() {
    let host = Host::start().await;
    host.post(&at("/hooks"))
        .status(201)
        .body(r#"{"id":5,"url":"https://push.example.com/gitlab/42","pipeline_events":true}"#)
        .await;
    host.put(&at("/hooks/5")).body(r#"{"id":5}"#).await;
    let gitlab = host.gitlab();
    let config = config(&["pipeline_events", "job_events"]);
    let created = gitlab.create_webhook(&repository(), &config).await.unwrap();
    assert_eq!(created.id, "5");
    gitlab
        .update_webhook(&repository(), "5", &config)
        .await
        .unwrap();
    for path in ["/hooks", "/hooks/5"] {
        let sent = body(&host.requests(&at(path)).await[0]);
        assert_eq!(sent, sent_body(Some("whsec-test")), "{path}");
    }
}

#[tokio::test]
async fn changing_the_events_keeps_the_address_and_the_secret() {
    let host = Host::start().await;
    host.get(&at("/hooks/5"))
        .body(&format!(r#"{{"id":5,"url":"{RELAY}"}}"#))
        .await;
    host.put(&at("/hooks/5")).body(r#"{"id":5}"#).await;
    host.get(&at("/hooks/6")).body(r#"{"id":6}"#).await;
    let gitlab = host.gitlab();
    let events = code_webhook_events(CodeHostKind::GitLab, Vec::<CodeWebhookAlert>::new());
    gitlab
        .update_webhook_events(&repository(), "5", &events)
        .await
        .unwrap();
    let requests = host.requests(&at("/hooks/5")).await;
    assert_eq!(body(&requests[1]), sent_body(None));
    // Without its address it would be sent nowhere.
    let unknown = gitlab
        .update_webhook_events(&repository(), "6", &events)
        .await;
    assert!(matches!(
        unknown,
        Err(CodeHostError::InvalidResponse { .. })
    ));
}

#[tokio::test]
async fn a_webhook_that_is_gone_is_deleted() {
    let host = Host::start().await;
    host.delete(&at("/hooks/5")).status(204).mount().await;
    host.delete(&at("/hooks/7")).status(403).mount().await;
    let gitlab = host.gitlab();
    assert_eq!(gitlab.delete_webhook(&repository(), "5").await, Ok(()));
    assert_eq!(gitlab.delete_webhook(&repository(), "6").await, Ok(()));
    let refused = gitlab.delete_webhook(&repository(), "7").await;
    assert_eq!(refused, Err(CodeHostError::MissingScope));
}
