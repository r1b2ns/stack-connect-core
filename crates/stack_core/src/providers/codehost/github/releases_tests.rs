use super::*;
use crate::providers::codehost::github::test_support::{body, ms, query, repository, Host};

const RELEASES: &str = "/repos/octocat/hello/releases";
const RELEASE: &str = r###"{"id":77,"tag_name":"v2.6.1","name":"Trails","body":"## Notes","draft":false,"prerelease":false}"###;

#[tokio::test]
async fn the_first_page_marks_the_latest_and_lists_the_assets() {
    let host = Host::start().await;
    host.get(RELEASES)
        .has_next()
        .body(
            r###"[{"id":3,"tag_name":"v2.0.0-beta.1","name":"","prerelease":true,"draft":false,"created_at":"2026-12-10T10:00:00Z"},
            {"id":2,"tag_name":"v1.1.0","name":"Trails","body":"## Notes","prerelease":false,"draft":false,
             "published_at":"2026-12-01T10:00:00Z","author":{"login":"mona"},
             "zipball_url":"https://api.github.com/repos/octocat/hello/zipball/v1.1.0",
             "assets":[{"id":11,"name":"Hello.zip","size":50331648,"download_count":12,
               "browser_download_url":"https://github.com/octocat/hello/releases/download/v1.1.0/Hello.zip"}]},
            {"id":1,"tag_name":"v1.0.0","prerelease":false,"draft":false}]"###,
        )
        .await;
    let github = host.github();
    let page = github.releases(&repository(), None).await.unwrap();
    let latest: Vec<_> = page.items.iter().map(|release| release.is_latest).collect();
    assert_eq!(latest, [false, true, false]);
    assert_eq!(page.next_cursor.as_deref(), Some("2"));
    let release = &page.items[1];
    assert_eq!(release.name.as_deref(), Some("Trails"));
    assert_eq!(release.published_at_ms, ms("2026-12-01T10:00:00Z"));
    assert_eq!(release.assets[0].size_bytes, Some(50_331_648));
    assert_eq!(release.assets[1].name, "zip");
    assert!(release.assets[1].is_source_archive && !release.assets[0].is_source_archive);
    assert_eq!(page.items[0].name, None, "blank");
    assert_eq!(page.items[0].published_at_ms, ms("2026-12-10T10:00:00Z"));
    // An older page has no latest.
    let older = github.releases(&repository(), Some("2")).await.unwrap();
    assert!(older.items.iter().all(|release| !release.is_latest));
    let requests = host.requests(RELEASES).await;
    assert_eq!(query(&requests[1], "page").as_deref(), Some("2"));
}

#[tokio::test]
async fn a_release_is_found_by_its_tag_or_its_id() {
    let host = Host::start().await;
    host.get(&format!("{RELEASES}/tags/release%2F1"))
        .body(RELEASE)
        .await;
    host.get(&format!("{RELEASES}/77")).body(RELEASE).await;
    let github = host.github();
    let by_tag = github.release_by_tag(&repository(), "release/1").await;
    assert_eq!(by_tag.unwrap().unwrap().id, "77");
    let by_id = github.release_by_id(&repository(), "77").await;
    assert_eq!(by_id.unwrap().unwrap().tag_name, "v2.6.1");
    let missing = github.release_by_tag(&repository(), "v9").await;
    assert_eq!(missing, Ok(None));
}

fn draft() -> CodeReleaseDraft {
    CodeReleaseDraft {
        tag_name: "v2.6.1".into(),
        new_tag_target: Some("main".into()),
        name: "Trails".into(),
        notes: "## Notes".into(),
        is_draft: false,
        is_prerelease: false,
        make_latest: true,
        tag_message: None,
        milestones: vec![],
        released_at_ms: None,
        links: vec![],
    }
}

#[tokio::test]
async fn a_release_with_a_new_tag_says_where_it_goes() {
    let host = Host::start().await;
    host.post(RELEASES).status(201).body(RELEASE).await;
    let release = host
        .github()
        .create_release(&repository(), &draft())
        .await
        .unwrap();
    assert!(release.is_latest);
    assert_eq!(
        body(&host.requests(RELEASES).await[0]),
        json!({
            "tag_name": "v2.6.1", "target_commitish": "main", "name": "Trails",
            "body": "## Notes", "draft": false, "prerelease": false, "make_latest": "true",
        })
    );
}

#[tokio::test]
async fn a_draft_or_a_prerelease_is_never_the_latest() {
    let host = Host::start().await;
    host.post(RELEASES).status(201).body(RELEASE).await;
    let github = host.github();
    for (is_draft, is_prerelease) in [(true, false), (false, true)] {
        let draft = CodeReleaseDraft {
            is_draft,
            is_prerelease,
            new_tag_target: None,
            ..draft()
        };
        let release = github.create_release(&repository(), &draft).await.unwrap();
        assert!(!release.is_latest);
    }
    for request in host.requests(RELEASES).await {
        let sent = body(&request);
        assert_eq!(sent["make_latest"], "false");
        assert_eq!(sent.get("target_commitish"), None, "the tag exists");
    }
}

#[tokio::test]
async fn a_release_whose_tag_is_taken_already_exists() {
    let host = Host::start().await;
    host.post(RELEASES)
        .status(422)
        .body(r#"{"message":"Validation Failed","errors":[{"resource":"Release","code":"already_exists","field":"tag_name"}]}"#)
        .await;
    let result = host.github().create_release(&repository(), &draft()).await;
    assert_eq!(result, Err(CodeHostError::AlreadyExists));
}

#[tokio::test]
async fn an_invalid_release_is_rejected() {
    let host = Host::start().await;
    host.post(RELEASES)
        .status(422)
        .body(r#"{"message":"Validation Failed","errors":[{"code":"custom","message":"tag_name is not a valid tag"}]}"#)
        .await;
    let result = host.github().create_release(&repository(), &draft()).await;
    assert_eq!(
        result,
        Err(CodeHostError::Rejected {
            host_message: Some("Validation Failed tag_name is not a valid tag".into())
        })
    );
}

#[tokio::test]
async fn notes_are_generated_from_the_tag_before() {
    let host = Host::start().await;
    let path = format!("{RELEASES}/generate-notes");
    host.post(&path)
        .body(r###"{"name":"v2.6.1","body":"## What's Changed"}"###)
        .await;
    let github = host.github();
    let request = CodeReleaseNotesRequest {
        tag_name: "v2.6.1".into(),
        target: Some("main".into()),
        previous_tag: Some("v2.6.0".into()),
    };
    let notes = github.release_notes(&repository(), &request).await;
    assert_eq!(notes.unwrap(), "## What's Changed");
    assert_eq!(
        body(&host.requests(&path).await[0]),
        json!({ "tag_name": "v2.6.1", "target_commitish": "main", "previous_tag_name": "v2.6.0" })
    );
    // GitHub has no milestones to attach.
    let milestones = github.release_milestones(&repository()).await;
    assert_eq!(milestones.unwrap(), Vec::<String>::new());
}
