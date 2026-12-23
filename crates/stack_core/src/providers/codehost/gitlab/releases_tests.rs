use super::*;
use crate::providers::codehost::gitlab::test_support::{at, body, ms, query, repository, Host};
use crate::providers::codehost::model::releases::CodeReleaseLink;

const RELEASE: &str = r#"{"tag_name":"v1.1","name":"Winter","description":"Notes",
    "created_at":"2026-12-01T09:00:00Z","released_at":"2026-12-01T10:00:00Z","upcoming_release":false,
    "author":{"username":"ana"},"commit":{"id":"abc"},
    "assets":{"links":[{"id":5,"name":"app.apk","url":"https://files.example.com/a","direct_asset_url":"https://gitlab.com/a"}],
              "sources":[{"format":"zip","url":"https://gitlab.com/a.zip"}]},
    "_links":{"self":"https://gitlab.com/northwind/app/-/releases/v1.1"}}"#;

#[tokio::test]
async fn the_newest_release_out_is_the_latest() {
    let host = Host::start().await;
    let upcoming = r#"{"tag_name":"v2.0","name":"v2.0","upcoming_release":true}"#;
    host.get(&at("/releases"))
        .query("page", "1")
        .status(200)
        .has_next()
        .body(&format!("[{upcoming},{RELEASE}]"))
        .await;
    host.get(&at("/releases"))
        .query("page", "2")
        .body(r#"[{"tag_name":"v1.0"}]"#)
        .await;
    let gitlab = host.gitlab();
    let page = gitlab.releases(&repository(), None).await.unwrap();
    assert_eq!(page.next_cursor.as_deref(), Some("2"));
    let (next, winter) = (&page.items[0], &page.items[1]);
    // Its name is its tag, and it is not out yet.
    assert_eq!(next.name, None);
    assert!(next.is_prerelease && !next.is_latest);
    assert!(winter.is_latest);
    assert_eq!(winter.id, "v1.1");
    assert_eq!(winter.name.as_deref(), Some("Winter"));
    assert_eq!(winter.published_at_ms, ms("2026-12-01T10:00:00Z"));
    assert_eq!(winter.commit_sha.as_deref(), Some("abc"));
    let assets: Vec<_> = winter
        .assets
        .iter()
        .map(|it| (it.id.as_str(), it.name.as_str(), it.is_source_archive))
        .collect();
    assert_eq!(
        assets,
        [("5", "app.apk", false), ("source.zip", "zip", true)]
    );
    assert_eq!(
        winter.assets[0].download_url.as_deref(),
        Some("https://gitlab.com/a")
    );

    // A later page has none.
    let page = gitlab.releases(&repository(), Some("2")).await.unwrap();
    assert!(!page.items[0].is_latest);
}

#[tokio::test]
async fn a_tag_may_have_no_release() {
    let host = Host::start().await;
    host.get(&at("/releases/rel%2F1.1")).body(RELEASE).await;
    let gitlab = host.gitlab();
    let found = gitlab.release_by_tag(&repository(), "rel/1.1").await;
    assert_eq!(found.unwrap().unwrap().tag_name, "v1.1");
    let none = gitlab.release_by_tag(&repository(), "v9").await;
    assert_eq!(none, Ok(None));
}

fn draft() -> CodeReleaseDraft {
    CodeReleaseDraft {
        tag_name: "v1.1".into(),
        new_tag_target: None,
        name: "Winter".into(),
        notes: "Notes".into(),
        is_draft: false,
        is_prerelease: false,
        make_latest: true,
        tag_message: Some("Signed off".into()),
        milestones: vec![],
        released_at_ms: None,
        links: vec![],
    }
}

#[tokio::test]
async fn a_release_is_created_with_its_options() {
    let host = Host::start().await;
    host.post(&at("/releases")).status(201).body(RELEASE).await;
    let gitlab = host.gitlab();
    let created = gitlab.create_release(&repository(), &draft()).await;
    assert!(created.unwrap().is_latest);
    let full = CodeReleaseDraft {
        new_tag_target: Some("main".into()),
        milestones: vec!["Winter".into()],
        released_at_ms: ms("2027-01-01T00:00:00Z"),
        links: vec![CodeReleaseLink {
            name: "Runbook".into(),
            url: "https://docs.example.com/runbook".into(),
            kind: CodeReleaseLinkKind::Runbook,
        }],
        ..draft()
    };
    let planned = gitlab.create_release(&repository(), &full).await;
    assert!(!planned.unwrap().is_latest);

    let sent = host.requests(&at("/releases")).await;
    // The tag exists: its message is not this release's to give.
    assert_eq!(
        body(&sent[0]),
        json!({ "tag_name": "v1.1", "name": "Winter", "description": "Notes" })
    );
    let mut second = body(&sent[1]);
    let released_at = second["released_at"].take();
    assert_eq!(ms(released_at.as_str().unwrap()), full.released_at_ms);
    assert_eq!(
        second,
        json!({
            "tag_name": "v1.1",
            "name": "Winter",
            "description": "Notes",
            "ref": "main",
            "tag_message": "Signed off",
            "milestones": ["Winter"],
            "released_at": null,
            "assets": { "links": [{
                "name": "Runbook",
                "url": "https://docs.example.com/runbook",
                "link_type": "runbook",
            }] },
        })
    );
}

#[tokio::test]
async fn a_tag_with_a_release_takes_no_other() {
    let host = Host::start().await;
    host.post(&at("/releases"))
        .status(409)
        .body(r#"{"message":"Release already exists"}"#)
        .await;
    let result = host.gitlab().create_release(&repository(), &draft()).await;
    assert_eq!(result, Err(CodeHostError::AlreadyExists));
}

#[test]
fn a_link_says_what_it_is() {
    for (kind, word) in [
        (CodeReleaseLinkKind::Other, "other"),
        (CodeReleaseLinkKind::Package, "package"),
        (CodeReleaseLinkKind::Image, "image"),
        (CodeReleaseLinkKind::Runbook, "runbook"),
    ] {
        assert_eq!(link_type(kind), word);
    }
}

#[tokio::test]
async fn notes_are_the_commits_since_the_previous_tag() {
    let host = Host::start().await;
    host.get(&at("/repository/compare"))
        .body(r#"{"commits":[{"id":"1","title":"Add tags"},{"id":"2","title":"Fix login"}]}"#)
        .await;
    let gitlab = host.gitlab();
    for (target, head) in [(None, "v1.1"), (Some("main"), "main")] {
        let request = CodeReleaseNotesRequest {
            tag_name: "v1.1".into(),
            target: target.map(Into::into),
            previous_tag: Some("v1.0".into()),
        };
        let notes = gitlab.release_notes(&repository(), &request).await.unwrap();
        assert!(notes.contains("Add tags") && notes.contains("Fix login"));
        let requests = host.requests(&at("/repository/compare")).await;
        let request = requests.last().unwrap();
        assert_eq!(query(request, "from").as_deref(), Some("v1.0"));
        assert_eq!(query(request, "to").as_deref(), Some(head));
    }
}

#[tokio::test]
async fn only_active_milestones_are_offered() {
    let host = Host::start().await;
    host.get(&at("/milestones"))
        .query("state", "active")
        .body(r#"[{"id":1,"title":"Winter"},{"id":2,"title":"Spring"}]"#)
        .await;
    let titles = host.gitlab().release_milestones(&repository()).await;
    assert_eq!(titles.unwrap(), ["Winter", "Spring"]);
}
