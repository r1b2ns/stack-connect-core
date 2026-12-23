use std::collections::HashMap;

use super::*;
use crate::audit::testing::RecordingSink;
use crate::audit::{NetworkAuditCredentialKind, NetworkAuditProvider};
use crate::providers::codehost::github::test_support::{repository, Host, TOKEN};
use crate::providers::codehost::model::webhooks::CodeWebhookConfig;

struct Store(HashMap<&'static str, &'static str>);

impl CredentialStore for Store {
    fn secret(&self, account_id: String, key: String) -> Option<String> {
        assert_eq!(account_id, "acct-1");
        self.0.get(key.as_str()).map(ToString::to_string)
    }

    fn set_secret(&self, _account_id: String, _key: String, _value: String) {
        panic!("a code host account is never written");
    }

    fn delete(&self, _account_id: String) {
        panic!("a code host account is never deleted");
    }
}

fn connected(
    kind: CodeHostKind,
    secrets: &[(&'static str, &'static str)],
) -> Result<Arc<dyn CodeHostApi>, StackError> {
    let store = Store(secrets.iter().copied().collect());
    connect(kind, "acct-1", &store, None)
}

#[test]
fn an_account_needs_a_token() {
    assert!(connected(CodeHostKind::GitHub, &[("token", " ghp_x \n")]).is_ok());
    for secrets in [&[][..], &[("token", "  ")]] {
        assert!(matches!(
            connected(CodeHostKind::GitHub, secrets),
            Err(StackError::InvalidCredentials { .. })
        ));
    }
}

#[test]
fn an_enterprise_server_is_https_and_nothing_else() {
    for (address, expected) in [
        ("https://github.example.com/api/v3", true),
        ("https://github.example.com:8443/api/v3/", true),
        // Blank is github.com.
        ("  ", true),
        ("http://github.example.com/api/v3", false),
        ("https://user:pass@github.example.com", false),
        ("https://github.example.com/?x=1", false),
        ("https://github.example.com/#x", false),
        ("github.example.com", false),
    ] {
        let secrets = [("token", "ghp_x"), ("baseUrl", address)];
        let result = connected(CodeHostKind::GitHub, &secrets);
        assert_eq!(result.is_ok(), expected, "{address}");
        if let Err(error) = result {
            // What was typed may hold a password.
            assert!(!error.to_string().contains("example.com"), "{error}");
        }
    }
}

#[test]
fn a_gitlab_account_is_on_gitlab_com_or_at_its_address() {
    for (address, expected) in [
        (None, true),
        (Some(" "), true),
        (Some("git.example.com/gitlab/"), true),
        (Some("https://git.example.com:8443/api/v4"), true),
        (Some("http://git.example.com"), false),
        (Some("https://user:pass@git.example.com"), false),
        (Some("https://git.example.com/?x=1"), false),
    ] {
        let mut secrets = vec![("token", " glpat-x\n")];
        secrets.extend(address.map(|address| ("instanceUrl", address)));
        let result = connected(CodeHostKind::GitLab, &secrets);
        assert_eq!(result.is_ok(), expected, "{address:?}");
        if let Err(error) = result {
            assert!(matches!(error, StackError::InvalidCredentials { .. }));
            assert!(!error.to_string().contains("example.com"), "{error}");
        }
    }
    let without_a_token = connected(
        CodeHostKind::GitLab,
        &[("instanceUrl", "https://git.example.com")],
    );
    assert!(matches!(
        without_a_token,
        Err(StackError::InvalidCredentials { .. })
    ));
}

#[test]
fn azure_devops_is_not_connected_yet() {
    let result = connected(CodeHostKind::AzureDevOps, &[("token", "x")]);
    assert!(matches!(result, Err(StackError::Unsupported { .. })));
}

#[test]
fn a_provider_says_what_its_host_has() {
    let api = connected(CodeHostKind::GitHub, &[("token", "x")]).unwrap();
    let provider = CodeHostProvider::new(CodeHostKind::GitHub, api, None);
    assert_eq!(provider.host(), CodeHostKind::GitHub);
    assert!(provider.supports(CodeHostCapability::Starring));
    for capability in provider.capabilities() {
        assert!(provider.supports(capability));
    }
}

/// `host`'s provider, audited into `sink`.
fn audited(host: &Host, sink: &Arc<RecordingSink>) -> Arc<CodeHostProvider> {
    let target = sink
        .target(Some("acct-1"), NetworkAuditProvider::Other)
        .redacting_code_host_credentials();
    CodeHostProvider::new(CodeHostKind::GitHub, Arc::new(host.github()), Some(target))
}

#[tokio::test]
async fn an_audited_call_names_itself_and_hides_the_token() {
    let host = Host::start().await;
    host.get("/user").body(r#"{"login":"octocat"}"#).await;
    let sink = RecordingSink::new(true);
    let user = audited(&host, &sink).current_user().await.unwrap();
    assert_eq!(user.login, "octocat");
    let entries = sink.entries();
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry.operation, "code_host.current_user");
    assert_eq!(entry.provider, NetworkAuditProvider::Other);
    assert_eq!(entry.account_id.as_deref(), Some("acct-1"));
    assert_eq!(
        entry.credential_kind,
        NetworkAuditCredentialKind::GoogleAccessToken
    );
    assert!(!format!("{entry:?}").contains(TOKEN));
}

#[tokio::test]
async fn an_audited_gitlab_call_hides_the_token_and_the_webhooks_secret() {
    use crate::providers::codehost::gitlab::test_support as gitlab;
    let host = Host::start().await;
    host.post(&gitlab::at("/hooks"))
        .status(201)
        .body(r#"{"id":1,"url":"https://push.example.com"}"#)
        .await;
    let sink = RecordingSink::new(true);
    let target = sink
        .target(Some("acct-1"), NetworkAuditProvider::Other)
        .redacting_code_host_credentials();
    let api = Arc::new(host.gitlab());
    let provider = CodeHostProvider::new(CodeHostKind::GitLab, api, Some(target));
    let config = CodeWebhookConfig {
        url: "https://push.example.com".into(),
        secret: "whsec-private".into(),
        events: vec!["job_events".into()],
    };
    provider
        .webhooks()
        .create(gitlab::repository(), config)
        .await
        .unwrap();
    let entries = sink.entries();
    assert_eq!(
        entries[0].credential_kind,
        NetworkAuditCredentialKind::GoogleAccessToken
    );
    let all = format!("{entries:?}");
    assert!(all.contains("push.example.com"));
    for secret in [gitlab::TOKEN, "whsec-private"] {
        assert!(!all.contains(secret), "{all}");
    }
}

#[tokio::test]
async fn an_audited_webhook_hides_its_secret() {
    let host = Host::start().await;
    host.post("/repos/octocat/hello/hooks")
        .status(201)
        .body(r#"{"id":1,"config":{"url":"https://push.example.com","secret":"********"}}"#)
        .await;
    let sink = RecordingSink::new(true);
    let config = CodeWebhookConfig {
        url: "https://push.example.com".into(),
        secret: "whsec-private".into(),
        events: vec!["star".into()],
    };
    assert!(!format!("{config:?}").contains("whsec-private"));
    audited(&host, &sink)
        .webhooks()
        .create(repository(), config)
        .await
        .unwrap();
    let all = format!("{:?}", sink.entries());
    assert!(!all.contains("whsec-private"), "{all}");
    assert!(all.contains("push.example.com"));
}
