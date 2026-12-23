use super::*;
use crate::providers::codehost::github::test_support::{base64_lines, query, repository, Host};
use crate::providers::codehost::model::history::CodeRefKind;

fn main_ref() -> CodeRef {
    CodeRef {
        name: "main".into(),
        kind: CodeRefKind::Branch,
    }
}

fn file(content: &str, size: usize) -> String {
    format!(
        r#"{{"name":"App.swift","path":"Sources/App.swift","type":"file","size":{size},
        "encoding":"base64","content":"{content}","html_url":"https://github.com/octocat/hello/blob/main/Sources/App.swift"}}"#
    )
}

#[tokio::test]
async fn the_root_lists_folders_first_at_the_reference() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/contents")
        .body(
            r#"[{"name":"README.md","path":"README.md","type":"file","size":120},
            {"name":"Sources","path":"Sources","type":"dir","size":0},
            {"name":"link","path":"link","type":"symlink","size":4},
            {"name":"vendor","path":"vendor","type":"submodule","size":0},
            {"name":"nowhere","type":"file"}]"#,
        )
        .await;
    let entries = host
        .github()
        .directory(&repository(), "", &main_ref())
        .await
        .unwrap();
    let kinds: Vec<_> = entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry.kind, entry.size_bytes))
        .collect();
    assert_eq!(
        kinds,
        [
            ("Sources", CodeTreeEntryKind::Directory, None),
            ("link", CodeTreeEntryKind::Symlink, None),
            ("README.md", CodeTreeEntryKind::File, Some(120)),
            ("vendor", CodeTreeEntryKind::Submodule, None),
        ]
    );
    let request = &host.all_requests().await[0];
    assert_eq!(query(request, "ref").as_deref(), Some("main"));
}

#[tokio::test]
async fn a_path_is_encoded_by_segment() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/contents/Sources/My%20App%20%231")
        .body("[]")
        .await;
    let entries = host
        .github()
        .directory(&repository(), "/Sources/My App #1/", &main_ref())
        .await
        .unwrap();
    assert!(entries.is_empty());
}

#[tokio::test]
async fn a_file_is_decoded() {
    let host = Host::start().await;
    let text = "import SwiftUI\n// olá, a line that makes the content longer than one of base64\n";
    host.get("/repos/octocat/hello/contents/Sources/App.swift")
        .body(&file(&base64_lines(text), text.len()))
        .await;
    let github = host.github();
    let content = github
        .file(&repository(), "Sources/App.swift", &main_ref())
        .await
        .unwrap();
    assert_eq!(content.path, "Sources/App.swift");
    assert_eq!(content.body, CodeFileBody::Text { text: text.into() });
    assert!(content.web_url.is_some());
    let bytes = github
        .file_bytes(&repository(), "Sources/App.swift", &main_ref())
        .await;
    assert_eq!(bytes.unwrap(), text.as_bytes());
}

#[tokio::test]
async fn a_large_file_is_not_shown() {
    let host = Host::start().await;
    let path = "/repos/octocat/hello/contents/big.json";
    host.get(path)
        .body(r#"{"path":"big.json","size":2000000,"encoding":"none","content":""}"#)
        .await;
    let github = host.github();
    let content = github.file(&repository(), "big.json", &main_ref()).await;
    assert_eq!(content.unwrap().body, CodeFileBody::TooLarge);
    let bytes = github
        .file_bytes(&repository(), "big.json", &main_ref())
        .await;
    assert!(matches!(bytes, Err(CodeHostError::InvalidResponse { .. })));
}

#[tokio::test]
async fn an_empty_file_is_an_empty_text() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/contents/.gitkeep")
        .body(r#"{"path":".gitkeep","size":0,"encoding":"none","content":""}"#)
        .await;
    let content = host
        .github()
        .file(&repository(), ".gitkeep", &main_ref())
        .await;
    assert_eq!(
        content.unwrap().body,
        CodeFileBody::Text {
            text: String::new()
        }
    );
}

#[tokio::test]
async fn a_missing_folder_is_not_found() {
    let host = Host::start().await;
    let missing = host
        .github()
        .directory(&repository(), "Nope", &main_ref())
        .await;
    assert_eq!(missing, Err(CodeHostError::NotFound));
}

#[tokio::test]
async fn the_readme_is_read_at_the_reference() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/readme")
        .query("ref", "dev")
        .body(&format!(
            r##"{{"path":"docs/README.md","encoding":"base64","content":"{}"}}"##,
            base64_lines("# Hello\n")
        ))
        .await;
    let github = host.github();
    let dev = CodeRef {
        name: "dev".into(),
        kind: CodeRefKind::Branch,
    };
    let readme = github.readme(&repository(), Some(&dev)).await.unwrap();
    let readme = readme.unwrap();
    assert_eq!(readme.path, "docs/README.md");
    assert_eq!(readme.text, "# Hello\n");
    // The default branch has none.
    assert_eq!(github.readme(&repository(), None).await, Ok(None));
}
