use super::test_support::{repository, user, Host, TOKEN};
use super::*;
use crate::providers::codehost::areas::repositories::RepositoriesApi;
use crate::providers::codehost::error::CodeHostError;

#[tokio::test]
async fn every_request_carries_the_token_and_the_version() {
    let host = Host::start().await;
    host.get("/user")
        .body(r#"{"login":"octocat","name":"The Octocat"}"#)
        .await;
    let user = host.github().current_user().await.unwrap();
    assert_eq!(user.login, "octocat");
    assert_eq!(user.display_name.as_deref(), Some("The Octocat"));
    let request = &host.requests("/user").await[0];
    let header = |name: &str| request.headers.get(name).unwrap().to_str().unwrap();
    assert_eq!(header("authorization"), format!("Bearer {TOKEN}"));
    assert_eq!(header("accept"), ACCEPT_JSON);
    assert_eq!(header("x-github-api-version"), API_VERSION);
    assert!(header("user-agent").starts_with("stack-core/"));
}

#[test]
fn a_token_that_is_no_header_value_is_refused() {
    let result = GitHub::new("ghp\nX: y", DEFAULT_BASE_URL.parse().unwrap(), None);
    assert!(matches!(result, Err(StackError::InvalidCredentials { .. })));
}

#[test]
fn an_enterprise_server_has_its_pages_next_to_its_api() {
    for (base, web) in [
        (DEFAULT_BASE_URL, DEFAULT_WEB_URL),
        (
            "https://github.example.com/api/v3",
            "https://github.example.com",
        ),
        (
            "https://github.example.com:8443/api/v3/",
            "https://github.example.com:8443",
        ),
    ] {
        let github = GitHub::new(TOKEN, base.parse().unwrap(), None).unwrap();
        assert_eq!(github.web_base(), web, "{base}");
    }
}

#[tokio::test]
async fn an_enterprise_server_is_asked_under_its_api_path() {
    let host = Host::start().await;
    host.get("/api/v3/repos/octocat/hello")
        .body(r#"{"id":1,"name":"hello","full_name":"octocat/hello"}"#)
        .await;
    let found = host.github_at("/api/v3").repository("octocat/hello").await;
    assert_eq!(found.unwrap().full_path, "octocat/hello");
}

/// A path with a relative or a blank segment would reach another resource with
/// the account's token.
#[tokio::test]
async fn a_path_never_leaves_its_repository() {
    let host = Host::start().await;
    let github = host.github();
    for full_path in [
        "",
        "octocat",
        "octocat/..",
        "../user",
        "octocat//hello",
        "octocat/ ",
    ] {
        let mut repository = repository();
        repository.full_path = full_path.into();
        let result = github.repository(full_path).await;
        assert!(
            matches!(
                result,
                Err(CodeHostError::NotFound | CodeHostError::InvalidArgument { .. })
            ),
            "{full_path}: {result:?}"
        );
    }
    assert!(host.all_requests().await.is_empty());
}

#[test]
fn cursors_are_page_numbers() {
    assert_eq!(page_number(None), 1);
    assert_eq!(page_number(Some("3")), 3);
    for odd in ["0", "-1", "x", ""] {
        assert_eq!(page_number(Some(odd)), 1, "{odd}");
    }
}

#[test]
fn pages_encode_names_and_need_a_web_address() {
    let page = |web, path| page_url(web, path);
    assert_eq!(
        page(Some("https://example.com/a/b/"), "tree/feature/new thing"),
        Some("https://example.com/a/b/tree/feature/new%20thing".into())
    );
    assert_eq!(page(None, "tree/main"), None);
    assert_eq!(page(Some("javascript:alert(1)"), "tree/main"), None);
}

/// A capability of the host's table must not answer that it is not supported.
#[tokio::test]
async fn github_implements_every_capability_it_lists() {
    use crate::providers::codehost::areas::{
        deployments::DeploymentsApi, feed::FeedApi, releases::ReleasesApi,
    };
    use crate::providers::codehost::kind::CodeHostCapability as Capability;
    use crate::providers::codehost::model::repository::CodeRepositorySearchSort;

    let host = Host::start().await;
    let github = host.github();
    let repository = repository();
    let mut checked = Vec::new();
    let mut check = |capability: Capability, error: Option<CodeHostError>| {
        assert!(
            !matches!(error, Some(CodeHostError::Unsupported { .. })),
            "{capability:?}"
        );
        checked.push(capability);
    };
    check(
        Capability::RepositoryExtras,
        github.extras(&repository).await.err(),
    );
    check(Capability::Starring, github.starred().await.err());
    check(
        Capability::Starring,
        github.set_starred(&repository, true).await.err(),
    );
    check(Capability::Watching, github.watched(&[]).await.err());
    check(
        Capability::Watching,
        github.set_watching(&repository, true).await.err(),
    );
    check(
        Capability::RepositorySearch,
        github
            .search("x", CodeRepositorySearchSort::BestMatch, None)
            .await
            .err(),
    );
    check(
        Capability::Contributors,
        github.contributors(&repository).await.err(),
    );
    check(
        Capability::Releases,
        github.releases(&repository, None).await.err(),
    );
    check(
        Capability::ReleaseLookupById,
        github.release_by_id(&repository, "1").await.err(),
    );
    check(
        Capability::ActivityFeed,
        github.activity(&user("octocat"), &[]).await.err(),
    );
    check(
        Capability::InboxReadState,
        github.mark_all_read().await.err(),
    );
    check(
        Capability::DeploymentReviews,
        github.pending(&repository, "1").await.err(),
    );
    assert!(checked
        .iter()
        .all(|capability| CodeHostKind::GitHub.capabilities().contains(capability)));
}
