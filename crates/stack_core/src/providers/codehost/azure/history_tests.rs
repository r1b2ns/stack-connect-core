use super::*;
use crate::providers::codehost::azure::test_support::*;

const COMMIT: &str = r#"{"commitId":"abc","comment":"Fix login\n\nThe token was stale.\n",
    "parents":["p1","p2"],"author":{"name":"Ana Lima","email":"ana@example.com","date":"2026-12-01T10:00:00Z"},
    "remoteUrl":"https://dev.azure.com/northwind/Mobile%20App/_git/app/commit/abc"}"#;

fn file(kind: CodeFileChangeKind, object: Option<&str>, previous: Option<&str>) -> CodeFileChange {
    CodeFileChange {
        path: "src/a.kt".into(),
        previous_path: None,
        kind,
        additions: None,
        deletions: None,
        patch: None,
        is_binary: false,
        is_too_large: false,
        object_id: object.map(Into::into),
        previous_object_id: previous.map(Into::into),
        change_tracking_id: None,
    }
}

fn texts(diff: &CodeDiff) -> Vec<&str> {
    diff.hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| line.text.as_str())
        .collect()
}

#[tokio::test]
async fn branches_come_with_their_last_commit_page_by_page() {
    let host = Host::start().await;
    host.get(&at("/refs"))
        .query("continuationToken", "next one")
        .body(&list(
            r#"{"name":"refs/heads/feature/a&b","objectId":"o-2"}"#,
        ))
        .await;
    host.get(&at("/refs"))
        .query("filter", "heads/")
        .status(200)
        .header("x-ms-continuationtoken", "next one")
        .body(&list(
            r#"{"name":"refs/heads/main","objectId":"o-1","isLocked":true}"#,
        ))
        .await;
    host.get(&at("/stats/branches"))
        .body(&list(&format!(
            r#"{{"name":"feature/a&b","aheadCount":2,"behindCount":5,"isBaseVersion":false,"commit":{COMMIT}}}"#
        )))
        .await;
    let branches = host.azure().branches(&repository()).await.unwrap();
    assert_eq!(branches[0].name, "main");
    assert!(branches[0].is_default && branches[0].is_protected);
    assert_eq!(branches[0].commit_sha.as_deref(), Some("o-1"));
    let feature = &branches[1];
    assert_eq!(feature.commit_sha.as_deref(), Some("abc"));
    assert_eq!(
        (feature.ahead_count, feature.behind_count),
        (Some(2), Some(5))
    );
    assert_eq!(feature.last_commit_title.as_deref(), Some("Fix login"));
    assert_eq!(
        feature.last_commit_author_login.as_deref(),
        Some("ana@example.com")
    );
    assert_eq!(
        feature.web_url.as_deref(),
        Some("https://dev.azure.com/northwind/Mobile%20App/_git/app?version=GBfeature/a%26b")
    );
}

#[tokio::test]
async fn a_tag_points_to_its_commit_and_only_details_ask_for_it() {
    let host = Host::start().await;
    host.get(&at("/refs"))
        .query("filter", "tags/")
        .query("peelTags", "true")
        .body(&list(
            r#"{"name":"refs/tags/v1.0","objectId":"tag-object","peeledObjectId":"abc"},
                {"name":"refs/tags/v1.10","objectId":"gone"}"#,
        ))
        .await;
    host.get(&at("/commits/abc")).body(COMMIT).await;
    let azure = host.azure();
    let plain = azure.tags(&repository(), false).await.unwrap();
    assert_eq!(plain[0].name, "v1.10");
    assert_eq!(plain[1].commit_sha.as_deref(), Some("abc"));
    assert_eq!((plain[1].date_ms, plain[1].has_release), (None, None));
    assert_eq!(host.all_requests().await.len(), 1);

    let detailed = azure.tags(&repository(), true).await.unwrap();
    // The one with a date goes first; the other has no commit to read.
    assert_eq!(detailed[0].name, "v1.0");
    assert_eq!(detailed[0].commit_title.as_deref(), Some("Fix login"));
    assert_eq!(detailed[0].commit_author.as_deref(), Some("Ana Lima"));
    assert_eq!(detailed[0].date_ms, ms("2026-12-01T10:00:00Z"));
    assert!(detailed[0]
        .web_url
        .as_ref()
        .unwrap()
        .ends_with("?version=GTv1.0"));
    assert_eq!(detailed[1].date_ms, None);
}

#[tokio::test]
async fn a_full_page_of_commits_has_a_next_one() {
    let host = Host::start().await;
    let page: Vec<String> = (0..30)
        .map(|n| format!(r#"{{"commitId":"c{n}"}}"#))
        .collect();
    host.get(&at("/commits"))
        .query("searchCriteria.$skip", "30")
        .body(&list(&page.join(",")))
        .await;
    host.get(&at("/commits")).body(&list(COMMIT)).await;
    let azure = host.azure();
    let page = azure
        .commits(&repository(), &tag("v1.0"), Some("30"))
        .await
        .unwrap();
    assert_eq!(page.items.len(), 30);
    assert_eq!(page.next_cursor.as_deref(), Some("60"));
    let last = azure
        .commits(&repository(), &branch("main"), Some("junk"))
        .await
        .unwrap();
    assert_eq!(last.next_cursor, None);
    assert_eq!(last.items[0].title, "Fix login");

    let requests = host.requests(&at("/commits")).await;
    let version = "searchCriteria.itemVersion.version";
    assert_eq!(query(&requests[0], version).as_deref(), Some("v1.0"));
    let kind = "searchCriteria.itemVersion.versionType";
    assert_eq!(query(&requests[0], kind).as_deref(), Some("tag"));
    assert_eq!(query(&requests[1], kind).as_deref(), Some("branch"));
}

#[tokio::test]
async fn commits_between_tags_are_compared() {
    let host = Host::start().await;
    host.get(&at("/commits")).body(&list(COMMIT)).await;
    let azure = host.azure();
    azure
        .commits_between(&repository(), Some("v1"), Some("v2"))
        .await
        .unwrap();
    azure
        .commits_between(&repository(), None, None)
        .await
        .unwrap();
    let requests = host.requests(&at("/commits")).await;
    let sent =
        |index: usize, name: &str| query(&requests[index], &format!("searchCriteria.{name}"));
    assert_eq!(sent(0, "compareVersion.version").as_deref(), Some("v1"));
    assert_eq!(sent(0, "itemVersion.version").as_deref(), Some("v2"));
    assert_eq!(sent(0, "$top").as_deref(), Some("100"));
    assert_eq!(sent(1, "compareVersion.version"), None);
    assert_eq!(sent(1, "itemVersion.version").as_deref(), Some("main"));
    assert_eq!(sent(1, "$top").as_deref(), Some("30"));
}

#[tokio::test]
async fn a_commit_says_what_happened_to_each_file() {
    let host = Host::start().await;
    host.get(&at("/commits/abc")).body(COMMIT).await;
    host.get(&at("/commits/abc/changes"))
        .body(
            r#"{"changes":[
                {"item":{"path":"/src","isFolder":true,"gitObjectType":"tree"},"changeType":"edit"},
                {"item":{"path":"/a.kt","gitObjectType":"blob","objectId":"n1","originalObjectId":"o1"},"changeType":"edit"},
                {"item":{"path":"/b.kt","objectId":"n2"},"changeType":"add"},
                {"item":{"path":"/c.kt","objectId":"o3"},"changeType":"delete"},
                {"item":{"path":"/e.kt","objectId":"n4","originalObjectId":"o4"},"changeType":"edit, rename","sourceServerItem":"/d.kt"},
                {"item":{"path":"/vendor/lib","gitObjectType":"commit"},"changeType":"edit"},
                {"changeType":"edit"}]}"#,
        )
        .await;
    let detail = host.azure().commit(&repository(), "abc").await.unwrap();
    assert_eq!(detail.commit.title, "Fix login");
    assert_eq!(detail.message, "Fix login\n\nThe token was stale.");
    assert_eq!(detail.author_email.as_deref(), Some("ana@example.com"));
    assert_eq!(detail.parent_shas, ["p1", "p2"]);
    assert!(!detail.files_truncated);
    let files: Vec<_> = detail
        .files
        .iter()
        .map(|file| {
            (
                file.path.as_str(),
                file.kind,
                file.object_id.as_deref(),
                file.previous_object_id.as_deref(),
            )
        })
        .collect();
    use CodeFileChangeKind::{Added, Deleted, Modified, Renamed};
    assert_eq!(
        files,
        [
            ("a.kt", Modified, Some("n1"), Some("o1")),
            ("b.kt", Added, Some("n2"), None),
            ("c.kt", Deleted, None, Some("o3")),
            ("e.kt", Renamed, Some("n4"), Some("o4")),
        ]
    );
    assert_eq!(detail.files[3].previous_path.as_deref(), Some("d.kt"));
    assert_eq!(detail.files[0].additions, None);
}

fn commit_with(parents: &[&str]) -> CodeCommitDetail {
    CodeCommitDetail {
        commit: CodeCommit {
            sha: "abc".into(),
            title: String::new(),
            author: None,
            date_ms: None,
            web_url: None,
        },
        message: String::new(),
        author_login: None,
        author_email: None,
        parent_shas: parents.iter().map(ToString::to_string).collect(),
        files: vec![],
        files_truncated: false,
    }
}

#[tokio::test]
async fn a_diff_is_worked_out_from_both_blobs() {
    let host = Host::start().await;
    for (id, text) in [("new", "one\ntwo\n"), ("old", "one\n")] {
        let path = at(&format!("/blobs/{id}"));
        host.get(&path)
            .query("$format", "octetstream")
            .body(text)
            .await;
        host.get(&path)
            .body(&format!(r#"{{"size":{}}}"#, text.len()))
            .await;
    }
    let azure = host.azure();
    let commit = commit_with(&["p1"]);
    let modified = file(CodeFileChangeKind::Modified, Some("new"), Some("old"));
    let diff = azure
        .commit_file_diff(&repository(), &commit, &modified)
        .await
        .unwrap();
    assert_eq!((diff.additions, diff.deletions), (1, 0));
    assert_eq!(texts(&diff), ["one", "two"]);

    let added = file(CodeFileChangeKind::Added, Some("new"), None);
    let diff = azure
        .commit_file_diff(&repository(), &commit, &added)
        .await
        .unwrap();
    assert_eq!((diff.additions, diff.deletions), (2, 0));
    let deleted = file(CodeFileChangeKind::Deleted, None, Some("old"));
    let diff = azure
        .commit_file_diff(&repository(), &commit, &deleted)
        .await
        .unwrap();
    assert_eq!((diff.additions, diff.deletions), (0, 1));
}

#[tokio::test]
async fn without_blobs_the_paths_are_read_at_the_commit_and_its_parent() {
    let host = Host::start().await;
    let version = "versionDescriptor.version";
    host.get(&at("/items"))
        .query(version, "abc")
        .query("path", "/src/a.kt")
        .body("new\n")
        .await;
    host.get(&at("/items"))
        .query(version, "p1")
        .query("path", "/src/old.kt")
        .body("old\n")
        .await;
    let azure = host.azure();
    let renamed = CodeFileChange {
        previous_path: Some("src/old.kt".into()),
        ..file(CodeFileChangeKind::Renamed, None, None)
    };
    let diff = azure
        .commit_file_diff(&repository(), &commit_with(&["p1", "p2"]), &renamed)
        .await
        .unwrap();
    assert_eq!(texts(&diff), ["old", "new"]);
    // A root commit, and a parent without the file: nothing before.
    for parents in [&[][..], &["p9"]] {
        let diff = azure
            .commit_file_diff(&repository(), &commit_with(parents), &renamed)
            .await
            .unwrap();
        assert_eq!((diff.additions, diff.deletions), (1, 0), "{parents:?}");
    }
}

#[tokio::test]
async fn a_large_blob_is_never_downloaded() {
    let host = Host::start().await;
    host.get(&at("/blobs/new"))
        .body(&format!(r#"{{"size":{}}}"#, MAX_DIFF_BYTES + 1))
        .await;
    let azure = host.azure();
    let modified = file(CodeFileChangeKind::Modified, Some("new"), Some("old"));
    let diff = azure
        .commit_file_diff(&repository(), &commit_with(&["p1"]), &modified)
        .await
        .unwrap();
    assert!(diff.is_too_large);
    assert_eq!(host.all_requests().await.len(), 1);

    let binary = CodeFileChange {
        is_binary: true,
        ..modified
    };
    let diff = azure
        .commit_file_diff(&repository(), &commit_with(&[]), &binary)
        .await
        .unwrap();
    assert!(diff.is_binary);
}

#[tokio::test]
async fn a_failure_to_read_one_side_is_no_diff() {
    let host = Host::start().await;
    host.get(&at("/blobs/new")).status(500).body("").await;
    let modified = file(CodeFileChangeKind::Modified, Some("new"), None);
    assert_eq!(
        host.azure()
            .commit_file_diff(&repository(), &commit_with(&[]), &modified)
            .await,
        Err(CodeHostError::Server { status: 500 })
    );
}

#[tokio::test]
async fn a_push_lists_its_commits() {
    let host = Host::start().await;
    host.get(&at("/pushes/12"))
        .query("includeCommits", "100")
        .body(&format!(
            r#"{{"pushId":12,"date":"2026-12-01T11:00:00Z","pushedBy":{{"displayName":"Ana Lima"}},
                "refUpdates":[{{"name":"refs/tags/v1"}},{{"name":"refs/heads/main","oldObjectId":"o","newObjectId":"n"}}],
                "commits":[{COMMIT}]}}"#
        ))
        .await;
    let azure = host.azure();
    let mut reference = CodePushReference {
        branch: "?".into(),
        push_id: Some("12".into()),
        ..CodePushReference::default()
    };
    let detail = azure.push_detail(&repository(), &reference).await.unwrap();
    assert_eq!(detail.reference.branch, "main");
    assert_eq!(detail.reference.before_sha.as_deref(), Some("o"));
    assert_eq!(detail.reference.head_sha.as_deref(), Some("n"));
    assert_eq!(detail.reference.actor.as_deref(), Some("Ana Lima"));
    assert_eq!(detail.total_commits, 1);
    let base = "https://dev.azure.com/northwind/Mobile%20App/_git/app";
    assert_eq!(
        detail.commits[0].web_url,
        Some(format!("{base}/commit/abc"))
    );
    assert_eq!(detail.compare_url, Some(format!("{base}/pushes/12")));

    reference.push_id = None;
    assert_eq!(
        azure.push_detail(&repository(), &reference).await,
        Err(CodeHostError::NotFound)
    );
}

fn draft(message: Option<&str>) -> CodeTagDraft {
    CodeTagDraft {
        name: "v2.0".into(),
        commit_sha: "abc".into(),
        message: message.map(Into::into),
    }
}

#[tokio::test]
async fn a_message_makes_a_tag_annotated() {
    let host = Host::start().await;
    host.post(&at("/refs"))
        .body(&list(r#"{"name":"refs/tags/v2.0","success":true}"#))
        .await;
    host.post(&at("/annotatedtags"))
        .query("api-version", "7.1-preview.1")
        .status(201)
        .body(r#"{"name":"v2.0"}"#)
        .await;
    let azure = host.azure();
    let tag = azure
        .create_tag(&repository(), &draft(Some("  ")))
        .await
        .unwrap();
    assert_eq!((tag.name.as_str(), tag.message), ("v2.0", None));
    assert_eq!(tag.commit_sha.as_deref(), Some("abc"));
    assert!(tag.date_ms.is_some());
    assert_eq!(
        body(&host.requests(&at("/refs")).await[0]),
        json!([{ "name": "refs/tags/v2.0", "oldObjectId": NO_OBJECT, "newObjectId": "abc" }])
    );
    let annotated = azure
        .create_tag(&repository(), &draft(Some("Stable")))
        .await
        .unwrap();
    assert_eq!(annotated.message.as_deref(), Some("Stable"));
    assert_eq!(
        body(&host.requests(&at("/annotatedtags")).await[0]),
        json!({ "name": "v2.0", "taggedObject": { "objectId": "abc" }, "message": "Stable" })
    );
}

/// A refused ref is a 200 that says so.
#[tokio::test]
async fn a_refused_tag_says_why() {
    let blocked = CodeHostError::BlockedByRule {
        host_message: Some("No tags on Fridays".into()),
    };
    let rejected = CodeHostError::Rejected { host_message: None };
    for (status, expected) in [
        ("staleOldObjectId", CodeHostError::AlreadyExists),
        ("refNameConflict", CodeHostError::AlreadyExists),
        ("createTagPermissionRequired", blocked.clone()),
        ("rejectedByPolicy", blocked),
    ] {
        let host = Host::start().await;
        host.post(&at("/refs"))
            .body(&list(&format!(
                r#"{{"success":false,"updateStatus":"{status}","customMessage":"No tags on Fridays"}}"#
            )))
            .await;
        let error = host.azure().create_tag(&repository(), &draft(None)).await;
        assert_eq!(error, Err(expected), "{status}");
    }
    for (status, message, expected) in [
        (
            403,
            "TF401027: You need 'CreateTag'",
            CodeHostError::BlockedByRule {
                host_message: Some("TF401027: You need 'CreateTag'".into()),
            },
        ),
        (
            409,
            "TF401035: The object exists",
            CodeHostError::AlreadyExists,
        ),
        (400, "The tag already exists", CodeHostError::AlreadyExists),
        (401, "", CodeHostError::MissingScope),
        (400, "", rejected),
    ] {
        let host = Host::start().await;
        let answer = if message.is_empty() {
            String::new()
        } else {
            format!(r#"{{"message":"{message}"}}"#)
        };
        host.post(&at("/annotatedtags"))
            .status(status)
            .body(&answer)
            .await;
        let error = host
            .azure()
            .create_tag(&repository(), &draft(Some("m")))
            .await;
        assert_eq!(error, Err(expected), "{status}");
    }
}
