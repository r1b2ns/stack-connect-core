use super::*;
use crate::providers::codehost::azure::test_support::*;

const PROJECT: &str = r#"{"id":"p-1","name":"Mobile App","visibility":"private",
    "lastUpdateTime":"2026-12-01T10:00:00.123Z","description":"The apps"}"#;

#[tokio::test]
async fn the_organization_stands_for_the_person_as_it_is_spelled_there() {
    for (address, expected) in [
        ("https://dev.azure.com/NorthWind/", "NorthWind"),
        ("https://NorthWind.visualstudio.com/", "NorthWind"),
        // Another one: not what the person typed.
        ("https://dev.azure.com/contoso/", "northwind"),
        ("NorthWind", "northwind"),
    ] {
        let host = Host::start().await;
        host.has_projects().await;
        host.get("/northwind/_apis/connectionData")
            .body(&format!(
                r#"{{"authenticatedUser":{{"id":"{ANA}"}},"locationServiceData":{{
                    "defaultAccessMappingMoniker":"Public","accessMappings":[
                    {{"moniker":"Old","accessPoint":"https://example.com/"}},
                    {{"moniker":"Public","accessPoint":"{address}"}}]}}}}"#
            ))
            .await;
        let user = host.azure().current_user().await.unwrap();
        assert_eq!(user.login, expected, "{address}");
        assert_eq!(user.id.as_deref(), Some(ANA));
        // The version of this call is a preview: it is asked without one.
        let request = &host.requests("/northwind/_apis/connectionData").await[0];
        assert_eq!(query(request, "api-version"), None);
    }
}

#[tokio::test]
async fn the_connection_is_best_effort_and_a_missing_organization_is_told() {
    let host = Host::start().await;
    assert_eq!(
        host.azure().current_user().await.unwrap_err(),
        CodeHostError::OrganizationNotFound
    );
    host.has_projects().await;
    let user = host.azure().current_user().await.unwrap();
    assert_eq!((user.login.as_str(), user.id), ("northwind", None));
}

#[tokio::test]
async fn repositories_take_their_date_from_the_project_and_disabled_ones_go() {
    let host = Host::start().await;
    host.get("/northwind/_apis/git/repositories")
        .body(&list(&format!(
            r#"{{"id":"r-1","name":"old","project":{{"id":"p-2","name":"Site","visibility":"public"}}}},
                {{"id":"r-2","name":"app","project":{PROJECT},"defaultBranch":"refs/heads/main",
                  "webUrl":"https://dev.azure.com/northwind/Mobile%20App/_git/app"}},
                {{"id":"r-3","name":"gone","project":{PROJECT},"isDisabled":true}},
                {{"name":"without an id"}}"#
        )))
        .await;
    let repositories = host.azure().repositories().await.unwrap();
    let names: Vec<&str> = repositories.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(names, ["app", "old"]);
    let app = &repositories[0];
    assert_eq!(app.host, CodeHostKind::AzureDevOps);
    assert_eq!(app.full_path, "northwind/Mobile App/app");
    assert_eq!(app.default_branch.as_deref(), Some("main"));
    assert_eq!(app.visibility, CodeRepositoryVisibility::Private);
    assert_eq!(app.summary.as_deref(), Some("The apps"));
    assert_eq!(app.last_activity_at_ms, ms("2026-12-01T10:00:00.123Z"));
    assert_eq!(repositories[1].visibility, CodeRepositoryVisibility::Public);
    assert_eq!(repositories[1].default_branch, None);
}

#[tokio::test]
async fn a_repository_is_found_by_its_path() {
    let host = Host::start().await;
    host.get("/northwind/Mobile%20App/_apis/git/repositories/app")
        .body(&format!(
            r#"{{"id":"r-2","name":"app","project":{PROJECT}}}"#
        ))
        .await;
    let azure = host.azure();
    let found = azure.repository("northwind/Mobile App/app").await.unwrap();
    assert_eq!(found.external_id, "r-2");
    for path in ["northwind/app", "northwind/Mobile App/other"] {
        assert_eq!(
            azure.repository(path).await.unwrap_err(),
            CodeHostError::NotFound,
            "{path}"
        );
    }
    assert_eq!(
        azure.write_access(&found).await,
        CodeHostWriteAccess::Unknown
    );
}

#[tokio::test]
async fn a_fork_goes_to_a_project_the_repository_s_own_first() {
    let host = Host::start().await;
    host.get("/northwind/_apis/projects")
        .query("$top", "200")
        .body(&list(
            r#"{"id":"p-10","name":"Team 10"},{"id":"p-2","name":"Team 2"},
                {"id":"p-1","name":"mobile app"},{"name":"no id"}"#,
        ))
        .await;
    let destinations = host.azure().fork_destinations(&repository()).await.unwrap();
    let names: Vec<(&str, bool)> = destinations
        .iter()
        .map(|it| (it.name.as_str(), it.is_source))
        .collect();
    assert_eq!(
        names,
        [("mobile app", true), ("Team 2", false), ("Team 10", false)]
    );
    assert!(destinations
        .iter()
        .all(|it| it.kind == CodeForkDestinationKind::Project && !it.is_disabled));
}

#[tokio::test]
async fn a_fork_names_its_parent_and_is_ready_once_it_exists() {
    let host = Host::start().await;
    host.has_repository().await;
    host.post("/northwind/p-2/_apis/git/repositories")
        .status(201)
        .body(r#"{"id":"r-9","name":"app","project":{"id":"p-2","name":"Site"}}"#)
        .await;
    let azure = host.azure();
    let mut request = CodeForkRequest {
        namespace: Some("p-2".into()),
        name: None,
        default_branch_only: false,
    };
    let fork = azure.fork(&repository(), &request).await.unwrap();
    assert_eq!(fork.full_path, "northwind/Site/app");
    let sent = &host.requests("/northwind/p-2/_apis/git/repositories").await[0];
    assert_eq!(
        body(sent),
        json!({ "name": "app", "project": { "id": "p-2" },
            "parentRepository": { "id": "repo-1", "project": { "id": PROJECT_ID } } })
    );

    assert_eq!(
        azure.fork_readiness(&fork).await.unwrap(),
        CodeForkReadiness::Creating
    );
    host.get("/northwind/_apis/git/repositories/r-9")
        .body(r#"{"id":"r-9","name":"app","project":{"id":"p-2","name":"Site"}}"#)
        .await;
    assert_eq!(
        azure.fork_readiness(&fork).await.unwrap(),
        CodeForkReadiness::Ready { repository: fork }
    );

    request.namespace = None;
    assert!(matches!(
        azure.fork(&repository(), &request).await,
        Err(CodeHostError::InvalidArgument { .. })
    ));
}
