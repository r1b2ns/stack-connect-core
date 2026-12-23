use super::*;
use crate::providers::codehost::gitlab::test_support::{at, branch, query, repository, Host};

#[tokio::test]
async fn a_directory_lists_folders_first_with_their_pages() {
    let host = Host::start().await;
    host.get(&at("/repository/tree"))
        .body(
            r#"[{"name":"b.md","path":"docs/b.md","type":"blob","mode":"100644"},
                {"name":"link","path":"docs/link","type":"blob","mode":"120000"},
                {"name":"lib","path":"docs/lib","type":"commit","mode":"160000"},
                {"name":"api","path":"docs/api","type":"tree","mode":"040000"},
                {"name":"odd","path":""}]"#,
        )
        .await;
    let entries = host
        .gitlab()
        .directory(&repository(), "/docs/", &branch("feature/x"))
        .await
        .unwrap();
    let kinds: Vec<_> = entries
        .iter()
        .map(|it| (it.name.as_str(), it.kind))
        .collect();
    assert_eq!(kinds.len(), 4);
    assert_eq!(kinds[0], ("api", CodeTreeEntryKind::Directory));
    for expected in [
        ("b.md", CodeTreeEntryKind::File),
        ("link", CodeTreeEntryKind::Symlink),
        ("lib", CodeTreeEntryKind::Submodule),
    ] {
        assert!(kinds.contains(&expected), "{expected:?}");
    }
    assert_eq!(
        entries[0].web_url.as_deref(),
        Some("https://example.com/northwind/mobile/app/-/tree/feature/x/docs/api")
    );
    let request = &host.requests(&at("/repository/tree")).await[0];
    assert_eq!(query(request, "path").as_deref(), Some("docs"));
    assert_eq!(query(request, "ref").as_deref(), Some("feature/x"));
}

#[tokio::test]
async fn the_root_has_no_path() {
    let host = Host::start().await;
    host.get(&at("/repository/tree")).body("[]").await;
    let entries = host
        .gitlab()
        .directory(&repository(), "/", &branch("main"))
        .await
        .unwrap();
    assert!(entries.is_empty());
    let request = &host.requests(&at("/repository/tree")).await[0];
    assert_eq!(query(request, "path"), None);
}

#[tokio::test]
async fn a_file_is_read_raw_by_its_encoded_path() {
    let host = Host::start().await;
    let path = at("/repository/files/docs%2Fgetting%20started.md/raw");
    host.get(&path).body("# Start\n").await;
    let gitlab = host.gitlab();
    let file = gitlab
        .file(&repository(), "docs/getting started.md", &branch("main"))
        .await
        .unwrap();
    assert_eq!(file.path, "docs/getting started.md");
    assert_eq!(file.body, CodeFileBody::of(b"# Start\n".to_vec()));
    assert_eq!(
        file.web_url.as_deref(),
        Some("https://example.com/northwind/mobile/app/-/blob/main/docs/getting%20started.md")
    );
    let bytes = gitlab
        .file_bytes(&repository(), "/docs/getting started.md", &branch("main"))
        .await;
    assert_eq!(bytes.unwrap(), b"# Start\n");
    assert_eq!(
        query(&host.requests(&path).await[0], "ref").as_deref(),
        Some("main")
    );
}

#[tokio::test]
async fn only_a_missing_readme_is_no_readme() {
    let host = Host::start().await;
    let gitlab = host.gitlab();
    assert_eq!(gitlab.readme(&repository(), None).await, Ok(None));

    let path = at("/repository/files/README.md/raw");
    host.get(&path).query("ref", "main").body("# App").await;
    let readme = gitlab.readme(&repository(), None).await.unwrap().unwrap();
    assert!(readme.web_url.unwrap().ends_with("/-/blob/main/README.md"));

    host.get(&path).query("ref", "v1").status(403).mount().await;
    let refused = gitlab.readme(&repository(), Some(&branch("v1"))).await;
    assert_eq!(refused, Err(CodeHostError::MissingScope));
}
