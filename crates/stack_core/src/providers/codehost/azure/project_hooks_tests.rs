use super::super::test_support::*;
use super::*;
use crate::providers::codehost::areas::webhooks::WebhooksApi;
use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::model::webhooks::code_webhook_events;

const RELAY: &str = "https://push.example.com";
const HOOK: &str = "https://push.example.com/ci/azure-project/p1";
const LIST: &str = "/northwind/_apis/hooks/subscriptions";
const NAMESPACES: &str = "/northwind/_apis/securitynamespaces";

fn subscription(id: &str, url: &str, event: &str, status: &str) -> String {
    of_project(PROJECT_ID, ANA, id, url, event, status)
}

fn of_project(
    project: &str,
    creator: &str,
    id: &str,
    url: &str,
    event: &str,
    status: &str,
) -> String {
    format!(
        r#"{{"id":"{id}","eventType":"{event}","status":"{status}","consumerInputs":{{"url":"{url}"}},
            "publisherInputs":{{"projectId":"{project}"}},"createdBy":{{"id":"{creator}"}}}}"#
    )
}

#[tokio::test]
async fn a_target_says_whose_deliveries_are_whose() {
    let host = Host::start().await;
    host.has_repository().await;
    let azure = host.azure();
    let mut expected = CodeWebhookTarget {
        repository_id: "repo-1".into(),
        project_id: PROJECT_ID.into(),
        default_branch: Some("main".into()),
        actor_ids: vec![],
        actor_logins: vec![],
    };
    // Who the viewer is could not be read.
    assert_eq!(azure.webhook_target(&repository()).await.unwrap(), expected);
    host.signs_in_ana().await;
    expected.actor_ids = vec![ANA.into()];
    expected.actor_logins = vec!["ana@example.com".into()];
    assert_eq!(azure.webhook_target(&repository()).await.unwrap(), expected);
}

#[tokio::test]
async fn a_project_has_one_set_of_subscriptions() {
    let host = Host::start().await;
    let every = code_webhook_events(CodeHostKind::AzureDevOps, vec![]);
    let run = every[0].as_str();
    let stage = every[1].as_str();
    host.get(LIST)
        .body(&list(
            &[
                subscription("s1", HOOK, run, "enabled"),
                subscription("s2", HOOK, run, "enabled"),
                subscription("s3", HOOK, stage, "disabledByUser"),
                subscription("s4", "https://other.example.com", stage, "enabled"),
            ]
            .join(","),
        ))
        .await;
    host.post(LIST)
        .body(&subscription("new", HOOK, stage, "enabled"))
        .await;
    for id in ["s2", "s3"] {
        host.delete(&format!("{LIST}/{id}"))
            .status(204)
            .mount()
            .await;
    }
    let config = CodeWebhookConfig {
        url: HOOK.into(),
        secret: "whsec-test".into(),
        // The one of Git is the repository's.
        events: vec![run.into(), stage.into(), "git.push".into()],
    };
    host.azure()
        .ensure_project_webhook(PROJECT_ID, &config)
        .await
        .unwrap();
    let mut writes = host.calls().await;
    writes.retain(|call| !call.starts_with("GET"));
    assert_eq!(
        writes,
        [
            format!("POST {LIST}"),
            format!("DELETE {LIST}/s2"),
            format!("DELETE {LIST}/s3"),
        ]
    );
    let requests = host.requests(LIST).await;
    let sent = body(requests.last().unwrap());
    assert_eq!(sent["eventType"], stage);
    assert_eq!(sent["publisherId"], "pipelines");
    assert_eq!(sent["resourceVersion"], "5.1-preview.1");
    assert_eq!(
        sent["publisherInputs"],
        serde_json::json!({ "projectId": PROJECT_ID })
    );
}

#[tokio::test]
async fn the_permission_to_delete_is_looked_up_by_name() {
    for allowed in [true, false] {
        let host = Host::start().await;
        host.get(NAMESPACES)
            .body(&list(
                r#"{"namespaceId":"n-1","name":"Build","actions":[{"bit":8,"name":"DeleteSubscriptions"}]},
                    {"namespaceId":"n-2","name":"ServiceHooks","actions":[{"bit":1,"name":"ViewSubscriptions"},
                        {"bit":4,"name":"DeleteSubscriptions"}]}"#,
            ))
            .await;
        host.get("/northwind/_apis/permissions/n-2/4")
            .query("tokens", &format!("PublisherSecurity/{PROJECT_ID}"))
            .body(&list(&allowed.to_string()))
            .await;
        let can = host.azure().can_delete_project_webhooks(PROJECT_ID).await;
        assert_eq!(can, Ok(allowed));
    }
    // It cannot be told: an error, not a no.
    let host = Host::start().await;
    host.get(NAMESPACES).body(&list("")).await;
    let can = host.azure().can_delete_project_webhooks(PROJECT_ID).await;
    assert!(matches!(can, Err(CodeHostError::InvalidResponse { .. })));
}

#[tokio::test]
async fn only_what_the_relay_forgot_is_deleted() {
    let host = Host::start().await;
    host.signs_in_ana().await;
    let previous = "https://old.example.com/ci/azure-project/p0";
    let at_relay = |path: &str| format!("{RELAY}{path}");
    let by = |creator: &str, id: &str, url: &str| {
        of_project(PROJECT_ID, creator, id, url, "git.push", "enabled")
    };
    host.get(LIST)
        .body(&list(
            &[
                by(ANA, "own", &at_relay("/ci/azure/r9")),
                by("bruno", "known", previous),
                by(ANA, "refused", &at_relay("/ci/azure-project/p9")),
                by(ANA, "kept", HOOK),
                by("bruno", "teammate", &at_relay("/ci/azure/r8")),
                by(ANA, "another-tool", "https://ci.example.com/ci/azure/r9"),
                by(ANA, "another-path", &at_relay("/ci/github/r9")),
                of_project(
                    "p-2",
                    ANA,
                    "another-project",
                    &at_relay("/ci/azure/r7"),
                    "x",
                    "enabled",
                ),
                r#"{"id":"no-address","eventType":"x"}"#.to_string(),
            ]
            .join(","),
        ))
        .await;
    for id in ["own", "known"] {
        host.delete(&format!("{LIST}/{id}"))
            .status(204)
            .mount()
            .await;
    }
    host.delete(&format!("{LIST}/refused"))
        .status(403)
        .body("")
        .await;
    let cleanup = CodeProjectWebhookCleanup {
        relay_url: Some(format!("{RELAY}/")),
        previous_urls: vec![previous.into(), HOOK.into()],
        keeping: vec![HOOK.into()],
    };
    let removed = host
        .azure()
        .remove_stale_project_webhooks(&PROJECT_ID.to_uppercase(), &cleanup)
        .await;
    assert_eq!(removed, Ok(2));
    let mut deleted = host.calls().await;
    deleted.retain(|call| call.starts_with("DELETE"));
    assert_eq!(
        deleted,
        ["own", "known", "refused"].map(|id| format!("DELETE {LIST}/{id}"))
    );
}

/// Whose they are is not known: only those known by their address go.
#[tokio::test]
async fn without_the_viewer_nothing_is_presumed() {
    let host = Host::start().await;
    host.get(LIST)
        .body(&list(&subscription(
            "s1",
            "https://push.example.com/ci/azure/r9",
            "git.push",
            "enabled",
        )))
        .await;
    let cleanup = CodeProjectWebhookCleanup {
        relay_url: Some(RELAY.into()),
        ..CodeProjectWebhookCleanup::default()
    };
    let removed = host
        .azure()
        .remove_stale_project_webhooks(PROJECT_ID, &cleanup)
        .await;
    assert_eq!(removed, Ok(0));
}

#[test]
fn an_address_of_the_relay_is_told_by_its_whole_shape() {
    let relay = Url::parse(RELAY).unwrap();
    for (address, expected) in [
        ("https://push.example.com/ci/azure/r1", true),
        ("https://push.example.com:443/ci/azure-project/p1", true),
        ("https://push.example.com/ci/azure/", false),
        ("https://push.example.com/ci/azure/r1/x", false),
        ("http://push.example.com/ci/azure/r1", false),
        ("https://push.example.com.evil.example/ci/azure/r1", false),
        ("nonsense", false),
    ] {
        assert_eq!(is_relay_address(address, &relay), expected, "{address}");
    }
}
