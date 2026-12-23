use super::*;
use crate::providers::codehost::gitlab::test_support::{at, body, query, repository, Host};
use crate::providers::codehost::model::repository::testing;

const PROJECT: &str = r#"{"id":42,"name":"App","path_with_namespace":"northwind/mobile/app",
    "default_branch":"main","web_url":"https://gitlab.com/northwind/mobile/app","visibility":"internal",
    "last_activity_at":"2026-12-01T10:00:00Z","description":"The app"}"#;

#[tokio::test]
async fn the_projects_of_the_account_come_from_every_page() {
    let host = Host::start().await;
    host.get("/api/v4/projects")
        .query("page", "2")
        .status(200)
        .header("x-next-page", "")
        .body(r#"[{"id":43,"name":"Web","path_with_namespace":"northwind/web"}]"#)
        .await;
    host.get("/api/v4/projects")
        .status(200)
        .header("x-next-page", "2")
        .body(&format!("[{PROJECT}]"))
        .await;
    let found = host.gitlab().repositories().await.unwrap();
    assert_eq!(found.len(), 2);
    let app = &found[0];
    assert_eq!(app.host, CodeHostKind::GitLab);
    assert_eq!(app.external_id, "42");
    assert_eq!(app.full_path, "northwind/mobile/app");
    assert_eq!(app.visibility, CodeRepositoryVisibility::Internal);
    assert_eq!(app.summary.as_deref(), Some("The app"));
    assert!(app.last_activity_at_ms.is_some());
    // What is not said is private.
    assert_eq!(found[1].visibility, CodeRepositoryVisibility::Private);
    let first = &host.requests("/api/v4/projects").await[0];
    assert_eq!(query(first, "membership").as_deref(), Some("true"));
    assert_eq!(query(first, "archived").as_deref(), Some("false"));
}

#[tokio::test]
async fn a_project_is_found_by_its_path_in_any_depth() {
    let host = Host::start().await;
    host.get("/api/v4/projects/northwind%2Fmobile%2Fapp")
        .body(PROJECT)
        .await;
    let gitlab = host.gitlab();
    let found = gitlab.repository("/northwind/mobile/app/").await.unwrap();
    assert_eq!(found.external_id, "42");
    for not_a_path in ["", "app", "/"] {
        let result = gitlab.repository(not_a_path).await;
        assert_eq!(result, Err(CodeHostError::NotFound), "{not_a_path:?}");
    }
    assert_eq!(host.all_requests().await.len(), 1);
}

#[tokio::test]
async fn writing_takes_the_api_scope_and_the_developer_role() {
    let role = |project: i64, group: i64| {
        format!(
            r#"{{"permissions":{{"project_access":{{"access_level":{project}}},"group_access":{{"access_level":{group}}}}}}}"#
        )
    };
    for (scopes, project, expected) in [
        (None, None, CodeHostWriteAccess::Unknown),
        (
            Some(r#"["read_api","read_user"]"#),
            None,
            CodeHostWriteAccess::ReadOnly,
        ),
        // The role cannot be read: the scope is what is known.
        (Some(r#"["api"]"#), None, CodeHostWriteAccess::CanWrite),
        (
            Some(r#"["api"]"#),
            Some(role(20, 10)),
            CodeHostWriteAccess::ReadOnly,
        ),
        // The higher of the two counts.
        (
            Some(r#"["api"]"#),
            Some(role(20, 30)),
            CodeHostWriteAccess::CanWrite,
        ),
        (
            Some(r#"["api"]"#),
            Some(r#"{"permissions":{"project_access":null,"group_access":null}}"#.to_string()),
            CodeHostWriteAccess::CanWrite,
        ),
    ] {
        let host = Host::start().await;
        if let Some(scopes) = scopes {
            host.get("/api/v4/personal_access_tokens/self")
                .body(&format!(r#"{{"scopes":{scopes}}}"#))
                .await;
        }
        if let Some(project) = &project {
            host.get(&at("")).body(project).await;
        }
        assert_eq!(
            host.gitlab().write_access(&repository()).await,
            expected,
            "{scopes:?} {project:?}"
        );
    }
}

#[tokio::test]
async fn the_header_shows_what_the_project_says() {
    let host = Host::start().await;
    host.get(&at(""))
        .body(
            r#"{"id":42,"star_count":12,"forks_count":3,"open_issues_count":5,
                "license":{"key":"mit","nickname":null,"name":"MIT License"},
                "forked_from_project":{"id":1,"name":"App","path_with_namespace":"fabrikam/app"}}"#,
        )
        .await;
    host.get(&at("/notification_settings"))
        .body(r#"{"level":"watch"}"#)
        .await;
    let extras = host.gitlab().extras(&repository()).await.unwrap();
    assert_eq!((extras.stars, extras.forks), (Some(12), Some(3)));
    assert_eq!(extras.open_issues, Some(5));
    assert_eq!(extras.is_watching, Some(true));
    // Only the starred list tells.
    assert_eq!(extras.is_starred, None);
    assert_eq!(extras.forked_from.as_deref(), Some("fabrikam/app"));
    assert_eq!(extras.parent.unwrap().full_path, "fabrikam/app");
    assert!(extras.license.is_some());
    let request = &host.requests(&at("")).await[0];
    assert_eq!(query(request, "license").as_deref(), Some("true"));
}

#[tokio::test]
async fn the_header_does_not_need_the_notification_level() {
    let host = Host::start().await;
    host.get(&at("")).body(r#"{"id":42,"star_count":1}"#).await;
    let extras = host.gitlab().extras(&repository()).await.unwrap();
    assert_eq!(extras.is_watching, None);
}

#[tokio::test]
async fn starring_what_is_starred_is_no_failure() {
    let host = Host::start().await;
    host.post(&at("/star")).status(304).mount().await;
    host.post(&at("/unstar")).status(201).body(PROJECT).await;
    let gitlab = host.gitlab();
    gitlab.set_starred(&repository(), true).await.unwrap();
    gitlab.set_starred(&repository(), false).await.unwrap();

    host.get("/api/v4/projects")
        .query("starred", "true")
        .body(&format!("[{PROJECT}]"))
        .await;
    let starred = gitlab.starred().await.unwrap();
    assert_eq!(starred.len(), 1);
    assert_eq!(starred[0].extras.is_starred, Some(true));
}

#[tokio::test]
async fn watched_projects_are_looked_for_among_the_known_ones() {
    let host = Host::start().await;
    let known = |id: &str| CodeHostRepository {
        external_id: id.into(),
        ..repository()
    };
    for (id, level) in [("1", "watch"), ("2", "global")] {
        host.get(&format!("/api/v4/projects/{id}/notification_settings"))
            .body(&format!(r#"{{"level":"{level}"}}"#))
            .await;
    }
    // 3 cannot be read, and the last one is of another host.
    let known = [
        known("1"),
        known("2"),
        known("3"),
        testing::repository("octocat/hello"),
    ];
    let gitlab = host.gitlab();
    let watched = gitlab.watched(&known).await.unwrap();
    assert_eq!(watched.len(), 1);
    assert_eq!(watched[0].repository.external_id, "1");
    assert_eq!(host.all_requests().await.len(), 3);

    host.put(&at("/notification_settings"))
        .body(r#"{"level":"watch"}"#)
        .await;
    for (is_watching, level) in [(true, "watch"), (false, "global")] {
        gitlab
            .set_watching(&repository(), is_watching)
            .await
            .unwrap();
        let sent = host.requests(&at("/notification_settings")).await;
        assert_eq!(body(sent.last().unwrap())["level"], level);
    }
}

#[tokio::test]
async fn a_search_asks_for_the_order_and_the_page() {
    let host = Host::start().await;
    host.get("/api/v4/projects")
        .status(200)
        .has_next()
        .body(&format!("[{PROJECT}]"))
        .await;
    let gitlab = host.gitlab();
    for (sort, order) in [
        (CodeRepositorySearchSort::BestMatch, "similarity"),
        (CodeRepositorySearchSort::MostStars, "star_count"),
        (
            CodeRepositorySearchSort::RecentlyUpdated,
            "last_activity_at",
        ),
    ] {
        let page = gitlab.search("notes app", sort, Some("2")).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.next_cursor.as_deref(), Some("3"));
        let requests = host.requests("/api/v4/projects").await;
        let request = requests.last().unwrap();
        assert_eq!(query(request, "search").as_deref(), Some("notes app"));
        assert_eq!(query(request, "order_by").as_deref(), Some(order));
        assert_eq!(query(request, "page").as_deref(), Some("2"));
    }
}

#[tokio::test]
async fn contributors_are_names_with_the_most_commits_first() {
    let host = Host::start().await;
    host.get(&at("/repository/contributors"))
        .body(r#"[{"name":"Diego","email":"d@example.com","commits":2},{"name":"Ana Lima","commits":40}]"#)
        .await;
    let people = host.gitlab().contributors(&repository()).await.unwrap();
    assert_eq!(people[0].login, "Ana Lima");
    assert_eq!(people[0].contributions, 40);
    // An address is nothing to show.
    assert!(!format!("{people:?}").contains("example.com"));
}

#[tokio::test]
async fn a_fork_goes_to_the_user_or_to_a_group() {
    let host = Host::start().await;
    host.get("/api/v4/user").body(r#"{"username":"ana"}"#).await;
    host.get("/api/v4/groups")
        .query("min_access_level", "30")
        .body(r#"[{"full_path":"Northwind/Mobile"},{"full_path":"fabrikam"}]"#)
        .await;
    let gitlab = host.gitlab();
    let destinations = gitlab.fork_destinations(&repository()).await.unwrap();
    let ids: Vec<_> = destinations
        .iter()
        .map(|it| (it.id.as_str(), it.kind, it.is_source))
        .collect();
    assert_eq!(
        ids,
        [
            ("ana", CodeForkDestinationKind::Personal, false),
            ("Northwind/Mobile", CodeForkDestinationKind::Group, true),
            ("fabrikam", CodeForkDestinationKind::Group, false),
        ]
    );

    host.post(&at("/fork")).status(201).body(PROJECT).await;
    let request = CodeForkRequest {
        namespace: Some("fabrikam".into()),
        name: Some("Trailhead Android".into()),
        default_branch_only: true,
    };
    gitlab.fork(&repository(), &request).await.unwrap();
    let sent = body(&host.requests(&at("/fork")).await[0]);
    assert_eq!(
        sent,
        json!({
            "namespace_path": "fabrikam",
            "name": "Trailhead Android",
            "path": "trailhead-android",
            "branches": "main",
        })
    );
    // GitLab picks the viewer's own namespace and the same name.
    let plain = CodeForkRequest {
        namespace: None,
        name: None,
        default_branch_only: false,
    };
    gitlab.fork(&repository(), &plain).await.unwrap();
    assert_eq!(body(&host.requests(&at("/fork")).await[1]), json!({}));
}

#[test]
fn the_path_of_a_fork_is_made_from_its_name() {
    for (name, path) in [
        ("Trailhead Android", "trailhead-android"),
        ("app_2.0", "app_2.0"),
        ("  A  &  B  ", "a-b"),
        ("Ação", "a-o"),
        ("***", "fork"),
    ] {
        assert_eq!(project_path(name), path, "{name}");
    }
}

#[tokio::test]
async fn a_fork_is_ready_once_it_is_imported() {
    for (status, expected) in [
        (Some(r#""started""#), CodeForkReadiness::Creating),
        (Some(r#""scheduled""#), CodeForkReadiness::Creating),
        (Some(r#""failed""#), CodeForkReadiness::Failed),
        (None, CodeForkReadiness::Creating),
    ] {
        let host = Host::start().await;
        if let Some(status) = status {
            let project = PROJECT.replacen('{', &format!(r#"{{"import_status":{status},"#), 1);
            host.get(&at("")).body(&project).await;
        }
        let readiness = host.gitlab().fork_readiness(&repository()).await;
        assert_eq!(readiness, Ok(expected), "{status:?}");
    }
    let host = Host::start().await;
    let project = PROJECT.replacen('{', r#"{"import_status":"finished","#, 1);
    host.get(&at("")).body(&project).await;
    let readiness = host.gitlab().fork_readiness(&repository()).await;
    assert!(matches!(readiness, Ok(CodeForkReadiness::Ready { .. })));
}
