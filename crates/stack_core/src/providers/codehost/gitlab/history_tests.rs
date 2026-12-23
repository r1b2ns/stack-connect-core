use super::*;
use crate::providers::codehost::gitlab::test_support::{
    at, body, branch, ms, query, repository, Host,
};

const COMMIT: &str = r#"{"id":"abc","title":"Fix login","message":"Fix login\n\nThe token was stale.\n",
    "author_name":"Ana Lima","author_email":"ana@example.com","authored_date":"2026-12-01T09:00:00Z",
    "committed_date":"2026-12-01T10:00:00Z","parent_ids":["p1","p2"],
    "web_url":"https://gitlab.com/northwind/app/-/commit/abc"}"#;

#[tokio::test]
async fn branches_say_which_is_the_default_and_who_was_last() {
    let host = Host::start().await;
    host.get(&at("/repository/branches"))
        .body(&format!(
            r#"[{{"name":"fix","protected":false,"default":false,"commit":{COMMIT}}},
                {{"name":"main","protected":true,"default":true}}]"#
        ))
        .await;
    let branches = host.gitlab().branches(&repository()).await.unwrap();
    assert_eq!(branches[0].name, "main");
    assert!(branches[0].is_default && branches[0].is_protected);
    let fix = &branches[1];
    assert_eq!(fix.commit_sha.as_deref(), Some("abc"));
    assert_eq!(fix.last_commit_title.as_deref(), Some("Fix login"));
    assert_eq!(fix.last_commit_author.as_deref(), Some("Ana Lima"));
    assert_eq!(
        fix.last_commit_author_login.as_deref(),
        Some("ana@example.com")
    );
    assert_eq!(fix.last_commit_at_ms, ms("2026-12-01T10:00:00Z"));
}

#[tokio::test]
async fn a_tag_opens_its_release_when_it_has_one() {
    let host = Host::start().await;
    host.get(&at("/repository/tags"))
        .body(&format!(
            r#"[{{"name":"v1.0","message":"","release":null}},
                {{"name":"v1.1","message":"Stable","commit":{COMMIT},"release":{{"tag_name":"v1.1"}}}}]"#
        ))
        .await;
    let tags = host.gitlab().tags(&repository(), false).await.unwrap();
    let stable = &tags[0];
    assert_eq!(stable.name, "v1.1");
    assert_eq!(stable.has_release, Some(true));
    assert_eq!(stable.message.as_deref(), Some("Stable"));
    assert_eq!(stable.commit_title.as_deref(), Some("Fix login"));
    assert!(stable
        .web_url
        .as_ref()
        .unwrap()
        .ends_with("/-/releases/v1.1"));
    assert_eq!(tags[1].message, None);
    assert_eq!(tags[1].has_release, Some(false));
    assert!(tags[1].web_url.as_ref().unwrap().ends_with("/-/tags/v1.0"));
}

#[tokio::test]
async fn commits_come_by_page_of_their_ref() {
    let host = Host::start().await;
    host.get(&at("/repository/commits"))
        .status(200)
        .header("x-next-page", "3")
        .body(&format!("[{COMMIT}]"))
        .await;
    let page = host
        .gitlab()
        .commits(&repository(), &branch("release/1"), Some("2"))
        .await
        .unwrap();
    assert_eq!(page.items[0].title, "Fix login");
    assert_eq!(page.next_cursor.as_deref(), Some("3"));
    let request = &host.requests(&at("/repository/commits")).await[0];
    assert_eq!(query(request, "ref_name").as_deref(), Some("release/1"));
    assert_eq!(query(request, "page").as_deref(), Some("2"));
}

#[tokio::test]
async fn commits_between_tags_are_newest_first() {
    let host = Host::start().await;
    host.get(&at("/repository/compare"))
        .query("from", "v1")
        .query("to", "v2")
        .body(r#"{"commits":[{"id":"old"},{"id":"new"}]}"#)
        .await;
    host.get(&at("/repository/commits"))
        .query("ref_name", "main")
        .body(r#"[{"id":"last"}]"#)
        .await;
    let gitlab = host.gitlab();
    let shas = |commits: Vec<CodeCommit>| -> Vec<String> {
        commits.into_iter().map(|commit| commit.sha).collect()
    };
    let between = gitlab
        .commits_between(&repository(), Some("v1"), Some("v2"))
        .await;
    assert_eq!(shas(between.unwrap()), ["new", "old"]);
    // Without a first tag: the last ones of the default branch.
    let last = gitlab.commits_between(&repository(), None, None).await;
    assert_eq!(shas(last.unwrap()), ["last"]);
}

#[tokio::test]
async fn a_commit_says_what_happened_to_each_file() {
    let host = Host::start().await;
    host.get(&at("/repository/commits/abc")).body(COMMIT).await;
    host.get(&at("/repository/commits/abc/diff"))
        .body(
            r#"[{"old_path":"a.kt","new_path":"a.kt","diff":"@@ -1,2 +1,2 @@\n line\n-old\n+new\n"},
                {"old_path":"b.kt","new_path":"b.kt","new_file":true,"diff":"@@ -0,0 +1 @@\n+one\n"},
                {"old_path":"c.kt","new_path":"c.kt","deleted_file":true,"diff":"@@ -1 +0,0 @@\n-one\n"},
                {"old_path":"d.kt","new_path":"e.kt","renamed_file":true,"diff":""},
                {"old_path":"f.png","new_path":"f.png","diff":"Binary files a/f.png and b/f.png differ\n"},
                {"old_path":"g.json","new_path":"g.json","diff":"","too_large":true},
                {"old_path":"h.json","new_path":"h.json","diff":"","collapsed":true}]"#,
        )
        .await;
    let gitlab = host.gitlab();
    let detail = gitlab.commit(&repository(), "abc").await.unwrap();
    assert_eq!(detail.message, "Fix login\n\nThe token was stale.");
    assert_eq!(detail.commit.date_ms, ms("2026-12-01T09:00:00Z"));
    assert_eq!(detail.author_email.as_deref(), Some("ana@example.com"));
    assert_eq!(detail.parent_shas, ["p1", "p2"]);
    assert!(!detail.files_truncated);
    let seen: Vec<_> = detail
        .files
        .iter()
        .map(|file| {
            (
                file.path.as_str(),
                file.kind,
                file.additions,
                file.deletions,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("a.kt", CodeFileChangeKind::Modified, Some(1), Some(1)),
            ("b.kt", CodeFileChangeKind::Added, Some(1), Some(0)),
            ("c.kt", CodeFileChangeKind::Deleted, Some(0), Some(1)),
            ("e.kt", CodeFileChangeKind::Renamed, Some(0), Some(0)),
            ("f.png", CodeFileChangeKind::Modified, Some(0), Some(0)),
            ("g.json", CodeFileChangeKind::Modified, None, None),
            ("h.json", CodeFileChangeKind::Modified, None, None),
        ]
    );
    assert_eq!(detail.files[3].previous_path.as_deref(), Some("d.kt"));
    assert!(detail.files[4].is_binary && detail.files[4].patch.is_none());
    assert!(detail.files[5].is_too_large && detail.files[6].is_too_large);

    // The diff came along: nothing is asked.
    let asked = host.all_requests().await.len();
    let diff = gitlab
        .commit_file_diff(&repository(), &detail, &detail.files[0])
        .await
        .unwrap();
    assert_eq!((diff.additions, diff.deletions), (1, 1));
    assert_eq!(host.all_requests().await.len(), asked);
}

fn push(before: Option<&str>, head: Option<&str>, commits: Option<u32>) -> CodePushReference {
    CodePushReference {
        branch: "main".into(),
        before_sha: before.map(Into::into),
        head_sha: head.map(Into::into),
        commit_count: commits,
        ..CodePushReference::default()
    }
}

#[tokio::test]
async fn a_push_compares_what_came_before() {
    let host = Host::start().await;
    host.get(&at("/repository/compare"))
        .query("from", "aaa")
        .query("to", "bbb")
        .body(
            r#"{"commits":[{"id":"1","committed_date":"2026-12-01T10:00:00Z"},
                           {"id":"2","committed_date":"2026-12-01T11:00:00Z"}],
                "diffs":[{"new_path":"a"},{"new_path":"b"},{"new_path":"c"}]}"#,
        )
        .await;
    let detail = host
        .gitlab()
        .push_detail(&repository(), &push(Some("aaa"), Some("bbb"), None))
        .await
        .unwrap();
    assert_eq!(detail.commits[0].sha, "2");
    assert_eq!(detail.total_commits, 2);
    assert_eq!(detail.changed_files, Some(3));
    assert!(detail
        .compare_url
        .unwrap()
        .ends_with("/-/compare/aaa...bbb"));
}

#[tokio::test]
async fn a_new_branch_lists_its_last_commits() {
    let host = Host::start().await;
    host.get(&at("/repository/commits"))
        .body(r#"[{"id":"1"}]"#)
        .await;
    let gitlab = host.gitlab();
    for (before, count, asked, total) in [
        (None, None, "1", 1),
        (Some("0000000000"), Some(3), "3", 3),
        (None, Some(4_000), "100", 4_000),
    ] {
        let reference = push(before, Some("bbb"), count);
        let detail = gitlab.push_detail(&repository(), &reference).await.unwrap();
        assert_eq!(detail.total_commits, total);
        assert!(detail.compare_url.unwrap().ends_with("/-/commits/main"));
        let requests = host.requests(&at("/repository/commits")).await;
        let request = requests.last().unwrap();
        assert_eq!(query(request, "per_page").as_deref(), Some(asked));
        assert_eq!(query(request, "ref_name").as_deref(), Some("bbb"));
    }
    let nothing = gitlab
        .push_detail(&repository(), &push(None, None, None))
        .await;
    assert_eq!(nothing, Err(CodeHostError::NotFound));
}

fn draft(message: Option<&str>) -> CodeTagDraft {
    CodeTagDraft {
        name: "v2.0".into(),
        commit_sha: "abc".into(),
        message: message.map(Into::into),
    }
}

#[tokio::test]
async fn a_tag_is_annotated_when_it_has_a_message() {
    let host = Host::start().await;
    host.post(&at("/repository/tags"))
        .status(201)
        .body(r#"{"name":"v2.0","message":null}"#)
        .await;
    let gitlab = host.gitlab();
    let tag = gitlab
        .create_tag(&repository(), &draft(Some("Second")))
        .await
        .unwrap();
    // The answer left them out.
    assert_eq!(tag.commit_sha.as_deref(), Some("abc"));
    assert!(tag.date_ms.is_some());
    gitlab
        .create_tag(&repository(), &draft(None))
        .await
        .unwrap();
    let sent = host.requests(&at("/repository/tags")).await;
    assert_eq!(
        body(&sent[0]),
        json!({ "tag_name": "v2.0", "ref": "abc", "message": "Second" })
    );
    assert_eq!(body(&sent[1]), json!({ "tag_name": "v2.0", "ref": "abc" }));
}

#[tokio::test]
async fn a_refused_tag_says_why() {
    let rule = |text: &str| CodeHostError::BlockedByRule {
        host_message: Some(text.into()),
    };
    for (status, answer, expected) in [
        (
            400,
            r#"{"message":"Tag v2.0 already exists"}"#,
            CodeHostError::AlreadyExists,
        ),
        (
            400,
            r#"{"message":"Target abc is invalid"}"#,
            CodeHostError::Rejected {
                host_message: Some("Target abc is invalid".into()),
            },
        ),
        (
            403,
            r#"{"message":"You are not allowed to create this tag as it is protected."}"#,
            rule("You are not allowed to create this tag as it is protected."),
        ),
        (
            403,
            r#"{"error":"insufficient_scope","error_description":"The request requires higher privileges"}"#,
            CodeHostError::MissingScope,
        ),
        (
            403,
            r#"{"message":"403 Forbidden"}"#,
            CodeHostError::MissingScope,
        ),
    ] {
        let host = Host::start().await;
        host.post(&at("/repository/tags"))
            .status(status)
            .body(answer)
            .await;
        let result = host.gitlab().create_tag(&repository(), &draft(None)).await;
        assert_eq!(result, Err(expected), "{answer}");
    }
}
