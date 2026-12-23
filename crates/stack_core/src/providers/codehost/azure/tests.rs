use reqwest::header::AUTHORIZATION;

use super::test_support::*;
use super::*;
use crate::logging::testing::capture_logs;
use crate::providers::codehost::areas::contents::ContentsApi;
use crate::providers::codehost::areas::deployments::DeploymentsApi;
use crate::providers::codehost::areas::feed::FeedApi;
use crate::providers::codehost::areas::history::HistoryApi;
use crate::providers::codehost::areas::releases::ReleasesApi;
use crate::providers::codehost::areas::repositories::RepositoriesApi;
use crate::providers::codehost::kind::CodeHostCapability;
use crate::providers::codehost::model::repository::CodeRepositorySearchSort;

#[tokio::test]
async fn the_token_goes_as_a_password_and_the_sign_in_page_is_refused() {
    let host = Host::start().await;
    host.has_repository().await;
    host.azure()
        .repository("northwind/Mobile App/repo-1")
        .await
        .unwrap();
    let request = &host.all_requests().await[0];
    let header = |name: &str| request.headers.get(name).unwrap().to_str().unwrap();
    // `:azure-test-token`.
    assert_eq!(
        header(AUTHORIZATION.as_str()),
        "Basic OmF6dXJlLXRlc3QtdG9rZW4="
    );
    assert_eq!(header("x-tfs-fedauthredirect"), "Suppress");
    assert_eq!(header("accept"), "application/json");
    assert_eq!(query(request, "api-version").as_deref(), Some("7.1"));
}

#[test]
fn a_token_no_header_takes_is_still_encoded() {
    let site = SITE.parse().unwrap();
    assert!(AzureDevOps::new("a\nb", "northwind".into(), &site, None).is_ok());
}

/// A token it does not accept gets a page to sign in, not a 401, on some
/// networks.
#[tokio::test]
async fn a_page_to_sign_in_is_a_token_that_was_not_accepted() {
    for (status, location) in [
        (401, None),
        (203, None),
        (200, None),
        (302, Some("https://login.example.com/")),
    ] {
        let host = Host::start().await;
        for mut route in [host.get(&at("/refs")), host.post(&at("/refs"))] {
            route = route.status(status);
            if let Some(location) = location {
                route = route.header("location", location);
            }
            route.page("<html>Sign in</html>").await;
        }
        let azure = host.azure();
        assert_eq!(
            azure.branches(&repository()).await.unwrap_err(),
            CodeHostError::InvalidToken,
            "{status}"
        );
        // A write of a token that reads: it lacks the scope.
        let url = azure.repository_url(&repository(), "/refs", &[]).unwrap();
        assert_eq!(
            azure.write(Method::POST, url, None).await.unwrap_err(),
            CodeHostError::MissingScope,
            "{status}"
        );
    }
}

#[tokio::test]
async fn a_web_page_of_the_repository_is_a_file() {
    let host = Host::start().await;
    host.get(&at("/items")).page("<html>Docs</html>").await;
    let bytes = host
        .azure()
        .file_bytes(&repository(), "docs/index.html", &branch("main"))
        .await
        .unwrap();
    assert_eq!(bytes, b"<html>Docs</html>");
}

#[tokio::test]
async fn a_path_that_names_no_project_is_never_asked_for() {
    let host = Host::start().await;
    for path in [
        "northwind/app",
        "northwind//app",
        "app",
        "a/b/c/d",
        "a/../c",
    ] {
        let repository = CodeHostRepository {
            full_path: path.into(),
            ..repository()
        };
        assert!(
            matches!(
                host.azure().branches(&repository).await,
                Err(CodeHostError::InvalidArgument { .. })
            ),
            "{path}"
        );
    }
    assert!(host.all_requests().await.is_empty());
}

#[tokio::test]
async fn a_repository_without_an_id_goes_by_its_name() {
    let host = Host::start().await;
    host.get(&project("/git/repositories/app/refs"))
        .body(&list(""))
        .await;
    let repository = CodeHostRepository {
        external_id: String::new(),
        ..repository()
    };
    let branches = host.azure().branches(&repository).await.unwrap();
    assert!(branches.is_empty());
}

#[tokio::test]
async fn what_azure_does_not_have_says_so() {
    let host = Host::start().await;
    let azure = host.azure();
    let repository = repository();
    let unsupported = |capability| Some(CodeHostError::Unsupported { capability });
    assert_eq!(
        azure.releases(&repository, None).await.err(),
        unsupported(CodeHostCapability::Releases)
    );
    assert_eq!(
        azure.starred().await.err(),
        unsupported(CodeHostCapability::Starring)
    );
    assert_eq!(
        azure.set_watching(&repository, true).await.err(),
        unsupported(CodeHostCapability::Watching)
    );
    assert_eq!(
        azure
            .search("app", CodeRepositorySearchSort::BestMatch, None)
            .await
            .err(),
        unsupported(CodeHostCapability::RepositorySearch)
    );
    assert_eq!(
        azure.contributors(&repository).await.err(),
        unsupported(CodeHostCapability::Contributors)
    );
    assert_eq!(
        azure.activity(&ana(), &[]).await.err(),
        unsupported(CodeHostCapability::ActivityFeed)
    );
    assert_eq!(
        azure.mark_all_read().await.err(),
        unsupported(CodeHostCapability::InboxReadState)
    );
    assert_eq!(
        DeploymentsApi::pending(&azure, &repository, "1")
            .await
            .err(),
        unsupported(CodeHostCapability::DeploymentReviews)
    );
    assert!(host.all_requests().await.is_empty());
}

/// Never a repository, a project, the token or the host's words.
#[tokio::test]
async fn the_log_names_nothing_private() {
    let logs = capture_logs();
    let host = Host::start().await;
    host.get(&at("/refs"))
        .body(&list(r#"{"name":"refs/heads/secret-branch"}"#))
        .await;
    host.get(&at("/stats/branches"))
        .status(500)
        .body(r#"{"message":"TF400898: secret message"}"#)
        .await;
    host.azure().branches(&repository()).await.unwrap();
    let text = logs.all_text();
    assert!(text.contains("azureDevOps"), "{text}");
    for private in ["Mobile", "northwind", "secret", TOKEN, "OmF6dXJl"] {
        assert!(!text.contains(private), "{private}: {text}");
    }
}
