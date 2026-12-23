use super::*;
use crate::providers::codehost::azure::test_support::*;

const PAGE: &str = "https://dev.azure.com/northwind/Mobile%20App/_git/app";

#[tokio::test]
async fn a_directory_lists_what_is_in_it_and_not_itself() {
    let host = Host::start().await;
    host.get(&at("/items"))
        .query("scopePath", "/docs")
        .query("recursionLevel", "OneLevel")
        .query("versionDescriptor.versionType", "tag")
        .body(&list(
            r#"{"path":"/docs","isFolder":true,"gitObjectType":"tree"},
                {"path":"/docs/b.md","gitObjectType":"blob"},
                {"path":"/docs/a & b.md","gitObjectType":"blob","isSymLink":true},
                {"path":"/docs/img","isFolder":true},
                {"path":"/docs/lib","gitObjectType":"commit"}"#,
        ))
        .await;
    let entries = host
        .azure()
        .directory(&repository(), "/docs/", &tag("v1"))
        .await
        .unwrap();
    let listed: Vec<_> = entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry.kind))
        .collect();
    assert_eq!(
        listed,
        [
            ("docs/img", CodeTreeEntryKind::Directory),
            ("docs/a & b.md", CodeTreeEntryKind::Symlink),
            ("docs/b.md", CodeTreeEntryKind::File),
            ("docs/lib", CodeTreeEntryKind::Submodule),
        ]
    );
    assert_eq!(entries[1].name, "a & b.md");
    assert_eq!(
        entries[1].web_url,
        Some(format!("{PAGE}?path=/docs/a%20%26%20b.md&version=GTv1"))
    );
}

#[tokio::test]
async fn the_root_is_a_directory_too() {
    let host = Host::start().await;
    host.get(&at("/items"))
        .query("scopePath", "/")
        .body(&list(
            r#"{"path":"/","isFolder":true},{"path":"/README.md"}"#,
        ))
        .await;
    let entries = host
        .azure()
        .directory(&repository(), "", &branch("main"))
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, "README.md");
}

#[tokio::test]
async fn a_file_is_read_as_it_is() {
    let host = Host::start().await;
    host.get(&at("/items"))
        .query("path", "/docs/a.md")
        .query("$format", "octetStream")
        .query("versionDescriptor.version", "main")
        .body("# Title")
        .await;
    let azure = host.azure();
    let file = azure
        .file(&repository(), "/docs/a.md", &branch("main"))
        .await
        .unwrap();
    assert_eq!(file.path, "docs/a.md");
    assert_eq!(
        file.body,
        CodeFileBody::Text {
            text: "# Title".into()
        }
    );
    assert_eq!(
        file.web_url,
        Some(format!("{PAGE}?path=/docs/a.md&version=GBmain"))
    );
    assert_eq!(
        azure
            .file_bytes(&repository(), "nope", &branch("main"))
            .await,
        Err(CodeHostError::NotFound)
    );
}

#[tokio::test]
async fn the_readme_is_of_the_default_branch_when_there_is_one() {
    let host = Host::start().await;
    let azure = host.azure();
    assert_eq!(azure.readme(&repository(), None).await, Ok(None));
    host.get(&at("/items"))
        .query("path", "/README.md")
        .query("versionDescriptor.version", "main")
        .body("Hello")
        .await;
    let readme = azure.readme(&repository(), None).await.unwrap().unwrap();
    assert_eq!(
        (readme.path.as_str(), readme.text.as_str()),
        ("README.md", "Hello")
    );

    let empty = CodeHostRepository {
        default_branch: None,
        ..repository()
    };
    let before = host.all_requests().await.len();
    assert_eq!(azure.readme(&empty, None).await, Ok(None));
    assert_eq!(host.all_requests().await.len(), before);
}
