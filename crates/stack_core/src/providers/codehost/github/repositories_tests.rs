use super::*;
use crate::providers::codehost::github::test_support::{body, query, repository, Host, TOKEN};

const PATH: &str = "/repos/octocat/hello";
const STARRED: &str = "/user/starred/octocat/hello";
const SUBSCRIPTION: &str = "/repos/octocat/hello/subscription";

#[tokio::test]
async fn the_account_s_repositories_leave_out_the_archived() {
    let host = Host::start().await;
    host.get("/user/repos")
        .body(
            r#"[{"id":7,"name":"notes","full_name":"aurora/notes","private":true,"visibility":"internal",
            "default_branch":"develop","html_url":"https://github.com/aurora/notes","description":"Notes",
            "pushed_at":"2026-12-07T10:00:00Z","updated_at":"2026-12-08T10:00:00Z"},
            {"id":8,"name":"old","full_name":"aurora/old","archived":true},
            {"id":9,"name":"open","full_name":"aurora/open","private":false,"updated_at":"2026-12-08T10:00:00Z"}]"#,
        )
        .await;
    let repositories = host.github().repositories().await.unwrap();
    assert_eq!(repositories.len(), 2);
    assert_eq!(
        repositories[0],
        CodeHostRepository {
            host: CodeHostKind::GitHub,
            external_id: "7".into(),
            full_path: "aurora/notes".into(),
            name: "notes".into(),
            default_branch: Some("develop".into()),
            web_url: Some("https://github.com/aurora/notes".into()),
            visibility: CodeRepositoryVisibility::Internal,
            last_activity_at_ms: date::parse_ms(Some("2026-12-07T10:00:00Z")),
            summary: Some("Notes".into()),
        }
    );
    assert_eq!(repositories[1].visibility, CodeRepositoryVisibility::Public);
    assert_eq!(
        repositories[1].last_activity_at_ms,
        date::parse_ms(Some("2026-12-08T10:00:00Z"))
    );
    let request = &host.requests("/user/repos").await[0];
    assert_eq!(query(request, "per_page").as_deref(), Some("100"));
    assert_eq!(query(request, "sort").as_deref(), Some("pushed"));
    assert_eq!(
        query(request, "affiliation").as_deref(),
        Some("owner,collaborator,organization_member")
    );
}

#[tokio::test]
async fn a_repository_by_path() {
    let host = Host::start().await;
    host.get(PATH)
        .body(r#"{"id":1,"name":"hello","full_name":"octocat/hello"}"#)
        .await;
    let github = host.github();
    assert_eq!(
        github.repository("octocat/hello").await.unwrap().visibility,
        CodeRepositoryVisibility::Private,
        "unsaid is private"
    );
    for path in ["hello", "a/b/c"] {
        assert_eq!(github.repository(path).await, Err(CodeHostError::NotFound));
    }
    assert_eq!(host.all_requests().await.len(), 1);
}

#[test]
fn write_access_from_the_scopes_and_the_role() {
    let push = Permissions {
        push: Some(true),
        ..Permissions::default()
    };
    let read = Permissions {
        push: Some(false),
        ..Permissions::default()
    };
    let access = |scopes, permissions, is_public| write_access(scopes, permissions, is_public);
    use CodeHostWriteAccess::{CanWrite, ReadOnly, Unknown};
    assert_eq!(access(Some("repo, read:org"), Some(&push), false), CanWrite);
    assert_eq!(
        access(Some("read:org, workflow"), Some(&push), false),
        ReadOnly
    );
    assert_eq!(access(Some(""), Some(&push), false), ReadOnly);
    assert_eq!(access(Some("public_repo"), Some(&push), true), CanWrite);
    assert_eq!(access(Some("public_repo"), Some(&push), false), ReadOnly);
    assert_eq!(access(None, Some(&push), false), Unknown, "fine-grained");
    assert_eq!(access(Some("repo"), Some(&read), false), ReadOnly);
    assert_eq!(access(None, None, false), Unknown);
}

#[tokio::test]
async fn write_access_reads_the_repository_and_never_fails() {
    let host = Host::start().await;
    let github = host.github();
    assert_eq!(
        github.write_access(&repository()).await,
        CodeHostWriteAccess::Unknown
    );
    host.get(PATH)
        .header("X-OAuth-Scopes", "repo, workflow")
        .body(r#"{"permissions":{"admin":false,"maintain":false,"push":true}}"#)
        .await;
    assert_eq!(
        github.write_access(&repository()).await,
        CodeHostWriteAccess::CanWrite
    );
}

#[tokio::test]
async fn extras_read_the_counts_the_license_and_what_the_viewer_does() {
    let host = Host::start().await;
    host.get(PATH)
        .body(
            r#"{"id":1,"stargazers_count":128,"forks_count":14,"subscribers_count":9,"open_issues_count":4,
            "language":"Swift","homepage":"https://hello.example.com","license":{"spdx_id":"MIT","name":"MIT License"},
            "parent":{"id":77,"name":"hello","full_name":"upstream/hello","private":false,"default_branch":"develop"}}"#,
        )
        .await;
    host.get(STARRED).status(204).mount().await;
    host.get(SUBSCRIPTION).status(404).mount().await;
    let extras = host.github().extras(&repository()).await.unwrap();
    assert_eq!(extras.stars, Some(128));
    assert_eq!(extras.forks, Some(14));
    assert_eq!(extras.watchers, Some(9));
    assert_eq!(extras.open_issues, Some(4));
    assert_eq!(extras.license.as_deref(), Some("MIT"));
    assert_eq!(extras.language.as_deref(), Some("Swift"));
    assert_eq!(extras.website.as_deref(), Some("https://hello.example.com"));
    assert_eq!(extras.is_starred, Some(true));
    assert_eq!(extras.is_watching, Some(false));
    assert_eq!(extras.forked_from.as_deref(), Some("upstream/hello"));
    let parent = extras.parent.unwrap();
    assert_eq!(parent.external_id, "77");
    assert_eq!(parent.default_branch.as_deref(), Some("develop"));
    assert_eq!(parent.visibility, CodeRepositoryVisibility::Public);
}

#[tokio::test]
async fn what_the_extras_cannot_tell_is_unknown() {
    let host = Host::start().await;
    host.get(PATH)
        .body(
            r#"{"homepage":"","license":{"spdx_id":"NOASSERTION","name":"Other"},
            "parent":{"full_name":"upstream/hello"}}"#,
        )
        .await;
    host.get(STARRED).status(500).mount().await;
    host.get(SUBSCRIPTION)
        .body(r#"{"subscribed":true,"ignored":false}"#)
        .await;
    let extras = host.github().extras(&repository()).await.unwrap();
    assert_eq!(extras.license.as_deref(), Some("Other"));
    assert_eq!(extras.website, None);
    assert_eq!(extras.is_starred, None);
    assert_eq!(extras.is_watching, Some(true));
    assert_eq!(extras.forked_from.as_deref(), Some("upstream/hello"));
    assert_eq!(extras.parent, None, "not enough to open it");
}

#[tokio::test]
async fn starred_and_watched_lists_carry_their_counts() {
    let host = Host::start().await;
    for path in ["/user/starred", "/user/subscriptions"] {
        host.get(path)
            .body(
                r#"[{"id":7,"name":"orbit","full_name":"orbitkit/orbit","private":false,
                "stargazers_count":1240,"language":"Rust"}]"#,
            )
            .await;
    }
    let github = host.github();
    let starred = github.starred().await.unwrap();
    assert_eq!(starred[0].repository.full_path, "orbitkit/orbit");
    assert_eq!(starred[0].extras.stars, Some(1240));
    assert_eq!(starred[0].extras.language.as_deref(), Some("Rust"));
    assert_eq!(github.watched(&[]).await.unwrap(), starred);
}

#[tokio::test]
async fn a_search_sends_the_query_the_sort_and_the_page() {
    let host = Host::start().await;
    host.get("/search/repositories")
        .query("page", "2")
        .has_next()
        .body(r#"{"items":[{"id":9,"name":"notes","full_name":"someone/notes","stargazers_count":50}]}"#)
        .await;
    host.get("/search/repositories")
        .body(r#"{"items":[]}"#)
        .await;
    let github = host.github();
    let page = github
        .search(
            "swift notes & co",
            CodeRepositorySearchSort::MostStars,
            Some("2"),
        )
        .await
        .unwrap();
    assert_eq!(page.items[0].repository.name, "notes");
    assert_eq!(page.next_cursor.as_deref(), Some("3"));
    let last = github
        .search("x", CodeRepositorySearchSort::BestMatch, None)
        .await
        .unwrap();
    assert_eq!(last.next_cursor, None);

    let requests = host.requests("/search/repositories").await;
    let sent = |index: usize, name| query(&requests[index], name);
    assert_eq!(sent(0, "q").as_deref(), Some("swift notes & co"));
    assert_eq!(sent(0, "sort").as_deref(), Some("stars"));
    assert_eq!(sent(0, "order").as_deref(), Some("desc"));
    assert_eq!(sent(0, "per_page").as_deref(), Some("30"));
    assert_eq!(sent(1, "sort"), None);
    assert_eq!(sent(1, "page").as_deref(), Some("1"));
}

#[tokio::test]
async fn contributors_leave_out_the_anonymous() {
    let host = Host::start().await;
    let path = "/repos/octocat/hello/contributors";
    host.get(path)
        .body(
            r#"[{"login":"mona","contributions":42,"avatar_url":"https://avatars.example.com/mona"},{"contributions":3}]"#,
        )
        .await;
    let contributors = host.github().contributors(&repository()).await.unwrap();
    assert_eq!(contributors.len(), 1);
    assert_eq!(contributors[0].login, "mona");
    assert_eq!(contributors[0].contributions, 42);

    let empty = Host::start().await;
    empty.get(path).status(204).mount().await;
    assert_eq!(empty.github().contributors(&repository()).await, Ok(vec![]));
}

#[tokio::test]
async fn starring_is_a_put_and_taking_it_back_a_delete() {
    let host = Host::start().await;
    host.put(STARRED).status(204).mount().await;
    host.delete(STARRED).status(204).mount().await;
    let github = host.github();
    github.set_starred(&repository(), true).await.unwrap();
    github.set_starred(&repository(), false).await.unwrap();
    assert_eq!(
        host.calls().await,
        [format!("PUT {STARRED}"), format!("DELETE {STARRED}")]
    );
    let request = &host.all_requests().await[0];
    assert_eq!(
        request.headers["authorization"].to_str().unwrap(),
        format!("Bearer {TOKEN}")
    );
}

#[tokio::test]
async fn watching_subscribes_and_unwatching_deletes_the_subscription() {
    let host = Host::start().await;
    host.put(SUBSCRIPTION).body("{}").await;
    host.delete(SUBSCRIPTION).status(204).mount().await;
    let github = host.github();
    github.set_watching(&repository(), true).await.unwrap();
    github.set_watching(&repository(), false).await.unwrap();
    let requests = host.requests(SUBSCRIPTION).await;
    assert_eq!(
        body(&requests[0]),
        json!({"subscribed": true, "ignored": false})
    );
    assert!(requests[1].body.is_empty());
}

#[tokio::test]
async fn a_token_that_only_reads_is_a_missing_scope() {
    let host = Host::start().await;
    host.put(STARRED)
        .status(403)
        .body(r#"{"message":"Resource not accessible by personal access token"}"#)
        .await;
    assert_eq!(
        host.github().set_starred(&repository(), true).await,
        Err(CodeHostError::MissingScope)
    );
}

#[tokio::test]
async fn fork_destinations_are_the_user_then_the_organizations_without_the_owner() {
    let host = Host::start().await;
    host.get("/user").body(r#"{"login":"Octocat"}"#).await;
    host.get("/user/orgs")
        .query("per_page", "100")
        .body(r#"[{"login":"octo-org"},{"login":"other-org"}]"#)
        .await;
    let destinations = host
        .github()
        .fork_destinations(&repository())
        .await
        .unwrap();
    let summary: Vec<_> = destinations
        .iter()
        .map(|destination| {
            (
                destination.name.as_str(),
                destination.kind,
                destination.is_disabled,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("Octocat", CodeForkDestinationKind::Personal, true),
            ("octo-org", CodeForkDestinationKind::Organization, false),
            ("other-org", CodeForkDestinationKind::Organization, false),
        ]
    );
}

#[tokio::test]
async fn a_fork_sends_only_what_was_chosen() {
    let host = Host::start().await;
    let path = "/repos/octocat/hello/forks";
    host.post(path)
        .status(202)
        .body(r#"{"id":99,"name":"hello-fork","full_name":"octo-org/hello-fork","default_branch":"main"}"#)
        .await;
    let github = host.github();
    let fork = github
        .fork(
            &repository(),
            &CodeForkRequest {
                namespace: Some("octo-org".into()),
                name: Some("hello-fork".into()),
                default_branch_only: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(fork.full_path, "octo-org/hello-fork");
    github
        .fork(
            &repository(),
            &CodeForkRequest {
                namespace: None,
                name: Some("  ".into()),
                default_branch_only: false,
            },
        )
        .await
        .unwrap();
    let requests = host.requests(path).await;
    assert_eq!(
        body(&requests[0]),
        json!({"organization": "octo-org", "name": "hello-fork", "default_branch_only": true})
    );
    assert_eq!(body(&requests[1]), json!({"default_branch_only": false}));
}

#[tokio::test]
async fn a_fork_is_ready_once_it_exists() {
    let host = Host::start().await;
    let github = host.github();
    assert_eq!(
        github.fork_readiness(&repository()).await,
        Ok(CodeForkReadiness::Creating)
    );
    host.get(PATH)
        .body(r#"{"id":99,"name":"hello","full_name":"octocat/hello","default_branch":"develop"}"#)
        .await;
    let Ok(CodeForkReadiness::Ready { repository }) = github.fork_readiness(&repository()).await
    else {
        panic!("expected a ready fork");
    };
    assert_eq!(repository.default_branch.as_deref(), Some("develop"));
}
