use super::test_support::{at, repository, Host, TOKEN};
use super::*;
use crate::providers::codehost::areas::pipelines::PipelinesApi;
use crate::providers::codehost::areas::repositories::RepositoriesApi;
use crate::providers::codehost::error::CodeHostError;

#[tokio::test]
async fn every_request_carries_the_token_in_gitlabs_own_header() {
    let host = Host::start().await;
    host.get("/api/v4/user")
        .body(r#"{"id":7,"username":"ana","name":"Ana Lima"}"#)
        .await;
    let user = host.gitlab().current_user().await.unwrap();
    assert_eq!(user.login, "ana");
    assert_eq!(user.display_name.as_deref(), Some("Ana Lima"));
    assert_eq!(user.id.as_deref(), Some("7"));
    let request = &host.requests("/api/v4/user").await[0];
    assert_eq!(request.headers.get("private-token").unwrap(), TOKEN);
    assert!(!request.headers.contains_key("authorization"));
}

#[test]
fn a_token_that_is_no_header_value_is_refused() {
    let result = GitLab::new("glpat\nX: y", &"https://gitlab.com".parse().unwrap(), None);
    assert!(matches!(result, Err(StackError::InvalidCredentials { .. })));
}

#[test]
fn the_api_is_under_the_path_of_the_server() {
    for (instance, api, is_self_managed) in [
        ("https://gitlab.com", "https://gitlab.com/api/v4", false),
        (
            "https://git.example.com:8443",
            "https://git.example.com:8443/api/v4",
            true,
        ),
        (
            "https://git.example.com/gitlab",
            "https://git.example.com/gitlab/api/v4",
            true,
        ),
    ] {
        let gitlab = GitLab::new(TOKEN, &instance.parse().unwrap(), None).unwrap();
        assert_eq!(gitlab.http.base().as_str(), api);
        assert_eq!(gitlab.is_self_managed, is_self_managed);
    }
}

#[tokio::test]
async fn what_is_no_gitlab_is_told_from_a_bad_token() {
    for (status, body, expected) in [
        (404, "", CodeHostError::InstanceNotFound),
        (200, "<html>", CodeHostError::InstanceNotFound),
        (302, "", CodeHostError::InstanceNotFound),
        (
            401,
            r#"{"message":"401 Unauthorized"}"#,
            CodeHostError::InvalidToken,
        ),
        (502, "", CodeHostError::Server { status: 502 }),
    ] {
        let host = Host::start().await;
        host.get("/api/v4/user").status(status).body(body).await;
        assert_eq!(
            host.gitlab().current_user().await,
            Err(expected),
            "{status}"
        );
    }
}

#[tokio::test]
async fn a_server_that_refuses_the_connection_may_be_a_wrong_address() {
    // The port is free again once the listener is dropped.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let instance: Url = format!("http://127.0.0.1:{port}").parse().unwrap();
    let mut gitlab = GitLab::new(TOKEN, &instance, None).unwrap();
    assert_eq!(
        gitlab.current_user().await,
        Err(CodeHostError::InstanceNotFound)
    );
    gitlab.is_self_managed = false;
    assert!(matches!(
        gitlab.current_user().await,
        Err(CodeHostError::Network { .. })
    ));
}

/// A relative or a blank segment would reach another resource with the
/// account's token.
#[tokio::test]
async fn an_id_never_leaves_its_project() {
    let host = Host::start().await;
    let gitlab = host.gitlab();
    let repository = repository();
    for id in ["", "..", "."] {
        let result = gitlab.run(&repository, id).await;
        assert!(
            matches!(result, Err(CodeHostError::InvalidArgument { .. })),
            "{id:?}: {result:?}"
        );
    }
    assert!(host.all_requests().await.is_empty());
    // A slash stays in its segment.
    let run = gitlab.run(&repository, "../../user").await;
    assert_eq!(run, Ok(None));
    let sent = host.all_requests().await[0].url.path().to_string();
    assert_eq!(sent, at("/pipelines/..%2F..%2Fuser"));
}
