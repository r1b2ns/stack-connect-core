use std::sync::Arc;

use super::*;
use crate::audit::AuditBinding;
use crate::providers::codehost::areas::history::CodeHostHistory;
use crate::providers::codehost::github::test_support::{body, ms, query, repository, Host};
use crate::providers::codehost::model::history::{code_branch_is_authored_by, CodeRefKind};

const COMMITS: &str = "/repos/octocat/hello/commits";

fn branch_ref(name: &str) -> CodeRef {
    CodeRef {
        name: name.into(),
        kind: CodeRefKind::Branch,
    }
}

fn names<T>(items: &[T], name: fn(&T) -> &str) -> Vec<String> {
    items.iter().map(|item| name(item).to_string()).collect()
}

fn shas(commits: &[CodeCommit]) -> Vec<String> {
    names(commits, |commit| &commit.sha)
}

#[tokio::test]
async fn branches_carry_their_last_commit_and_the_default_one_comes_first() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/branches")
        .body(
            r#"[{"name":"feature/new","commit":{"sha":"sha-feature"},"protected":false},
            {"name":"main","commit":{"sha":"sha-main"},"protected":true},
            {"name":"zzz-old","commit":{"sha":"sha-old"},"protected":false}]"#,
        )
        .await;
    host.get(COMMITS)
        .query("sha", "sha-feature")
        .body(
            r#"[{"sha":"sha-feature","author":{"login":"mona"},
            "commit":{"message":"feat: new thing\n\nBody","author":{"name":"Mona Lisa","date":"2026-12-07T10:00:00Z"}}}]"#,
        )
        .await;
    host.get(COMMITS)
        .query("sha", "sha-main")
        .body(
            r#"[{"sha":"sha-main","author":{"login":"octocat"},
            "commit":{"message":"chore: release","author":{"name":"The Octocat","date":"2026-12-01T10:00:00Z"}}}]"#,
        )
        .await;
    let branches = host.github().branches(&repository()).await.unwrap();
    assert_eq!(
        names(&branches, |branch| &branch.name),
        ["main", "feature/new", "zzz-old"]
    );
    let (main, feature) = (&branches[0], &branches[1]);
    assert!(main.is_default && main.is_protected);
    assert_eq!(main.commit_sha.as_deref(), Some("sha-main"));
    assert_eq!(main.last_commit_author.as_deref(), Some("The Octocat"));
    assert!(!feature.is_default && !feature.is_protected);
    assert_eq!(feature.last_commit_author_login.as_deref(), Some("mona"));
    assert_eq!(
        feature.last_commit_title.as_deref(),
        Some("feat: new thing")
    );
    assert_eq!(feature.last_commit_at_ms, ms("2026-12-07T10:00:00Z"));
    assert_eq!(
        feature.web_url.as_deref(),
        Some("https://example.com/octocat/hello/tree/feature/new")
    );
    let mona = crate::providers::codehost::github::test_support::user("Mona");
    assert!(code_branch_is_authored_by(feature.clone(), mona));
    // Its last commit could not be read.
    assert_eq!(branches[2].last_commit_at_ms, None);
    let listing = &host.requests("/repos/octocat/hello/branches").await[0];
    assert_eq!(query(listing, "per_page").as_deref(), Some("100"));
}

#[test]
fn only_the_first_branches_are_detailed_default_and_protected_first() {
    let branches: Vec<CodeBranch> = (0..30)
        .map(|index| CodeBranch {
            name: format!("b{index}"),
            commit_sha: Some(format!("s{index}")),
            is_default: index == 29,
            is_protected: index == 28,
            last_commit_author: None,
            last_commit_author_login: None,
            last_commit_at_ms: None,
            last_commit_title: None,
            ahead_count: None,
            behind_count: None,
            web_url: None,
        })
        .collect();
    let picked = branches_needing_details(&branches);
    assert_eq!(picked.len(), DETAIL_LOOKUPS);
    assert_eq!(picked[..3], ["s29", "s28", "s0"]);
}

#[tokio::test]
async fn tags_carry_their_commit_and_whether_they_have_a_release() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/tags")
        .body(
            r#"[{"name":"v2.9.0","commit":{"sha":"sha-290"}},
            {"name":"v2.10.0","commit":{"sha":"sha-2100"}},
            {"name":"nightly","commit":{"sha":"sha-n"}}]"#,
        )
        .await;
    host.get(COMMITS)
        .query("sha", "sha-2100")
        .body(
            r#"[{"sha":"sha-2100","commit":{"message":"chore(release): 2.10.0\n\nNotes",
            "author":{"name":"The Octocat","date":"2026-12-07T10:00:00Z"}}}]"#,
        )
        .await;
    host.get(COMMITS)
        .query("sha", "sha-290")
        .body(
            r#"[{"sha":"sha-290","commit":{"message":"chore(release): 2.9.0",
            "author":{"name":"Mona","date":"2026-11-07T10:00:00Z"}}}]"#,
        )
        .await;
    host.get("/repos/octocat/hello/releases")
        .body(r#"[{"tag_name":"v2.10.0","draft":false},{"tag_name":"nightly","draft":true}]"#)
        .await;
    let github = host.github();
    let tags = github.tags(&repository(), true).await.unwrap();
    // Newest first, then those without a date.
    assert_eq!(
        names(&tags, |tag| &tag.name),
        ["v2.10.0", "v2.9.0", "nightly"]
    );
    let newest = &tags[0];
    assert_eq!(newest.commit_sha.as_deref(), Some("sha-2100"));
    assert_eq!(
        newest.commit_title.as_deref(),
        Some("chore(release): 2.10.0")
    );
    assert_eq!(newest.commit_author.as_deref(), Some("The Octocat"));
    assert_eq!(newest.date_ms, ms("2026-12-07T10:00:00Z"));
    assert_eq!(newest.has_release, Some(true));
    assert_eq!(
        newest.web_url.as_deref(),
        Some("https://example.com/octocat/hello/releases/tag/v2.10.0")
    );
    assert_eq!(tags[1].has_release, Some(false));
    assert_eq!(
        tags[1].web_url.as_deref(),
        Some("https://example.com/octocat/hello/tree/v2.9.0")
    );
    // A draft is no release yet, and its commit could not be read.
    assert_eq!((tags[2].has_release, tags[2].date_ms), (Some(false), None));
}

#[tokio::test]
async fn tags_without_details_are_one_call_by_version() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/tags")
        .body(r#"[{"name":"v2.9.0","commit":{"sha":"a"}},{"name":"v2.10.0","commit":{"sha":"b"}}]"#)
        .await;
    let tags = host.github().tags(&repository(), false).await.unwrap();
    assert_eq!(names(&tags, |tag| &tag.name), ["v2.10.0", "v2.9.0"]);
    assert_eq!(tags[0].has_release, None);
    assert_eq!(host.calls().await.len(), 1);
}

#[tokio::test]
async fn releases_that_cannot_be_read_leave_the_tags_unknown() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/tags")
        .body(r#"[{"name":"v1.0.0","commit":{"sha":"s1"}}]"#)
        .await;
    host.get(COMMITS).body("[]").await;
    host.get("/repos/octocat/hello/releases")
        .status(500)
        .body("{}")
        .await;
    let tags = host.github().tags(&repository(), true).await.unwrap();
    assert_eq!(names(&tags, |tag| &tag.name), ["v1.0.0"]);
    assert_eq!(tags[0].has_release, None);
}

#[tokio::test]
async fn commits_are_read_by_page() {
    let host = Host::start().await;
    host.get(COMMITS)
        .query("page", "2")
        .has_next()
        .body(
            r#"[{"sha":"c1","html_url":"https://github.com/octocat/hello/commit/c1",
            "commit":{"message":"First line\nmore","author":{"name":"Octo","date":"2026-12-01T10:00:00Z"}}}]"#,
        )
        .await;
    host.get(COMMITS).body("[]").await;
    let github = host.github();
    let page = github
        .commits(&repository(), &branch_ref("dev"), Some("2"))
        .await
        .unwrap();
    assert_eq!(shas(&page.items), ["c1"]);
    assert_eq!(page.items[0].title, "First line");
    assert_eq!(page.next_cursor.as_deref(), Some("3"));
    let last = github
        .commits(&repository(), &branch_ref("main"), None)
        .await
        .unwrap();
    assert_eq!((last.items.len(), last.next_cursor), (0, None));
    let requests = host.requests(COMMITS).await;
    assert_eq!(query(&requests[0], "sha").as_deref(), Some("dev"));
    assert_eq!(query(&requests[0], "per_page").as_deref(), Some("30"));
    assert_eq!(query(&requests[1], "page").as_deref(), Some("1"));
}

#[tokio::test]
async fn commits_between_two_tags_are_the_comparison_newest_first() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/compare/v1.0.0...v1.1.0")
        .body(
            r#"{"commits":[{"sha":"old","commit":{"message":"fix: one"}},
            {"sha":"new","commit":{"message":"feat: two"}}]}"#,
        )
        .await;
    host.get(COMMITS)
        .body(r#"[{"sha":"tip","commit":{"message":"first"}}]"#)
        .await;
    let github = host.github();
    let between = github
        .commits_between(&repository(), Some("v1.0.0"), Some("v1.1.0"))
        .await
        .unwrap();
    assert_eq!(shas(&between), ["new", "old"]);
    // Without a tag to start from, the last commits.
    let all = github
        .commits_between(&repository(), None, None)
        .await
        .unwrap();
    assert_eq!(shas(&all), ["tip"]);
    let request = &host.requests(COMMITS).await[0];
    assert_eq!(query(request, "sha").as_deref(), Some("main"));
}

#[tokio::test]
async fn a_commit_has_its_message_parents_and_every_kind_of_file() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/commits/abc123")
        .has_next()
        .body(
            r#"{"sha":"abc123","author":{"login":"octocat"},
            "commit":{"message":"fix(app): crash\n\nIt crashed on launch.",
              "author":{"name":"The Octocat","email":"octo@example.com","date":"2026-12-01T10:00:00Z"}},
            "parents":[{"sha":"p1"},{"sha":"p2"}],
            "files":[
            {"filename":"App/App.swift","status":"modified","additions":1,"deletions":1,"patch":"@@ -1,3 +1,3 @@\n a\n-b\n+c\n d"},
            {"filename":"App/New.swift","status":"added","additions":2,"deletions":0,"patch":"@@ -0,0 +1,2 @@\n+x\n+y"},
            {"filename":"App/Moved.swift","previous_filename":"App/Old.swift","status":"renamed","additions":0,"deletions":0},
            {"filename":"Assets/icon.png","status":"modified","additions":0,"deletions":0},
            {"filename":"Data/huge.json","status":"modified","additions":4000,"deletions":10},
            {"filename":"App/Gone.swift","status":"removed","additions":0,"deletions":3,"patch":"@@ -1,3 +0,0 @@\n-a\n-b\n-c"}]}"#,
        )
        .await;
    let github = host.github();
    let detail = github.commit(&repository(), "abc123").await.unwrap();
    assert_eq!(detail.commit.title, "fix(app): crash");
    assert!(detail.message.ends_with("It crashed on launch."));
    assert_eq!(detail.author_login.as_deref(), Some("octocat"));
    assert_eq!(detail.author_email.as_deref(), Some("octo@example.com"));
    assert_eq!(detail.parent_shas, ["p1", "p2"]);
    assert!(detail.files_truncated);
    let kinds: Vec<_> = detail.files.iter().map(|file| file.kind).collect();
    assert_eq!(
        kinds,
        [
            CodeFileChangeKind::Modified,
            CodeFileChangeKind::Added,
            CodeFileChangeKind::Renamed,
            CodeFileChangeKind::Modified,
            CodeFileChangeKind::Modified,
            CodeFileChangeKind::Deleted,
        ]
    );
    let moved = &detail.files[2];
    assert_eq!(moved.previous_path.as_deref(), Some("App/Old.swift"));
    assert!(!moved.is_binary, "a pure rename has no patch either");
    assert!(detail.files[3].is_binary && !detail.files[3].is_too_large);
    assert!(detail.files[4].is_too_large && !detail.files[4].is_binary);

    // The diff is in the answer: nothing else is asked.
    let mut diffs = Vec::new();
    for file in &detail.files {
        diffs.push(
            github
                .commit_file_diff(&repository(), &detail, file)
                .await
                .unwrap(),
        );
    }
    assert_eq!((diffs[0].hunks.len(), diffs[0].additions), (1, 1));
    assert_eq!(diffs[5].deletions, 3);
    assert!(diffs[3].is_binary && diffs[4].is_too_large);
    assert_eq!(host.calls().await.len(), 1);
}

#[tokio::test]
async fn an_unknown_commit_is_not_found() {
    let host = Host::start().await;
    let error = host.github().commit(&repository(), "nope").await;
    assert_eq!(error, Err(CodeHostError::NotFound));
}

fn push(before: Option<&str>, head: Option<&str>, count: Option<u32>) -> CodePushReference {
    CodePushReference {
        branch: "main".into(),
        before_sha: before.map(Into::into),
        head_sha: head.map(Into::into),
        push_id: None,
        actor: None,
        date_ms: None,
        commit_count: count,
    }
}

#[tokio::test]
async fn a_push_is_the_comparison_newest_first() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/compare/aaa...ccc")
        .body(
            r#"{"total_commits":2,"html_url":"https://github.com/octocat/hello/compare/aaa...ccc",
            "commits":[{"sha":"bbb","commit":{"message":"older"}},{"sha":"ccc","commit":{"message":"newer"}}],
            "files":[{"additions":10,"deletions":2},{"additions":5,"deletions":1}]}"#,
        )
        .await;
    let reference = push(Some("aaa"), Some("ccc"), Some(2));
    let detail = host
        .github()
        .push_detail(&repository(), &reference)
        .await
        .unwrap();
    assert_eq!(shas(&detail.commits), ["ccc", "bbb"]);
    assert_eq!((detail.total_commits, detail.changed_files), (2, Some(2)));
    assert_eq!((detail.additions, detail.deletions), (Some(15), Some(3)));
    assert_eq!(
        detail.compare_url.as_deref(),
        Some("https://github.com/octocat/hello/compare/aaa...ccc")
    );
}

#[tokio::test]
async fn a_push_of_a_new_branch_lists_the_commits_of_its_head() {
    let host = Host::start().await;
    host.get(COMMITS)
        .body(r#"[{"sha":"ccc","commit":{"message":"only"}}]"#)
        .await;
    let zeros = "0".repeat(40);
    let reference = push(Some(&zeros), Some("ccc"), Some(1));
    let github = host.github();
    let detail = github.push_detail(&repository(), &reference).await.unwrap();
    assert_eq!(shas(&detail.commits), ["ccc"]);
    assert_eq!(
        detail.compare_url.as_deref(),
        Some("https://example.com/octocat/hello/commits/ccc")
    );
    let request = &host.requests(COMMITS).await[0];
    assert_eq!(query(request, "sha").as_deref(), Some("ccc"));
    assert_eq!(query(request, "per_page").as_deref(), Some("1"));
    // A deleted branch has no head to show.
    let gone = github
        .push_detail(&repository(), &push(Some("aaa"), None, None))
        .await;
    assert_eq!(gone, Err(CodeHostError::NotFound));
}

fn draft(message: Option<&str>) -> CodeTagDraft {
    CodeTagDraft {
        name: "v3.1.0".into(),
        commit_sha: "abc".into(),
        message: message.map(Into::into),
    }
}

#[tokio::test]
async fn a_lightweight_tag_is_one_ref() {
    let host = Host::start().await;
    host.post("/repos/octocat/hello/git/refs")
        .status(201)
        .body(r#"{"ref":"refs/tags/v3.1.0"}"#)
        .await;
    let tag = host
        .github()
        .create_tag(&repository(), &draft(None))
        .await
        .unwrap();
    assert_eq!((tag.name.as_str(), tag.message), ("v3.1.0", None));
    assert_eq!(tag.commit_sha.as_deref(), Some("abc"));
    assert_eq!(tag.has_release, Some(false));
    let requests = host.all_requests().await;
    assert_eq!(requests.len(), 1);
    assert_eq!(
        body(&requests[0]),
        json!({ "ref": "refs/tags/v3.1.0", "sha": "abc" })
    );
}

#[tokio::test]
async fn an_annotated_tag_is_an_object_then_a_ref_to_it() {
    let host = Host::start().await;
    host.post("/repos/octocat/hello/git/tags")
        .status(201)
        .body(r#"{"sha":"tag-object"}"#)
        .await;
    host.post("/repos/octocat/hello/git/refs")
        .status(201)
        .body("{}")
        .await;
    let tag = host
        .github()
        .create_tag(&repository(), &draft(Some("Release 3.1.0")))
        .await
        .unwrap();
    assert_eq!(tag.commit_sha.as_deref(), Some("abc"), "not the object's");
    let requests = host.all_requests().await;
    assert_eq!(
        body(&requests[0]),
        json!({ "tag": "v3.1.0", "message": "Release 3.1.0", "object": "abc", "type": "commit" })
    );
    assert_eq!(
        body(&requests[1]),
        json!({ "ref": "refs/tags/v3.1.0", "sha": "tag-object" })
    );
}

/// A blank message is a lightweight tag, not an annotated one without a text.
#[tokio::test]
async fn a_tag_message_is_trimmed() {
    let host = Host::start().await;
    host.post("/repos/octocat/hello/git/tags")
        .status(201)
        .body(r#"{"sha":"tag-object"}"#)
        .await;
    host.post("/repos/octocat/hello/git/refs")
        .status(201)
        .body("{}")
        .await;
    let history = CodeHostHistory::new(Arc::new(host.github()), AuditBinding::new(None));
    let blank = history.create_tag(repository(), draft(Some(" \n"))).await;
    assert_eq!(blank.unwrap().message, None);
    assert_eq!(host.calls().await.len(), 1);
    let padded = history
        .create_tag(repository(), draft(Some("  Release 3.1.0 \n")))
        .await;
    assert_eq!(padded.unwrap().message.as_deref(), Some("Release 3.1.0"));
    // A name git refuses is not sent.
    let calls = host.calls().await.len();
    let bad = CodeTagDraft {
        name: "v3..1".into(),
        ..draft(None)
    };
    let refused = history.create_tag(repository(), bad).await;
    assert!(matches!(
        refused,
        Err(CodeHostError::InvalidArgument { .. })
    ));
    assert_eq!(host.calls().await.len(), calls);
}

#[tokio::test]
async fn a_refused_tag_says_why() {
    let blocked = "Repository rule violations found";
    for (status, message, expected) in [
        (
            422,
            blocked,
            CodeHostError::BlockedByRule {
                host_message: Some(blocked.into()),
            },
        ),
        (
            422,
            "Reference already exists",
            CodeHostError::AlreadyExists,
        ),
        (
            403,
            "Resource not accessible by personal access token",
            CodeHostError::MissingScope,
        ),
        (
            403,
            blocked,
            CodeHostError::BlockedByRule {
                host_message: Some(blocked.into()),
            },
        ),
    ] {
        let host = Host::start().await;
        host.post("/repos/octocat/hello/git/refs")
            .status(status)
            .body(&json!({ "message": message }).to_string())
            .await;
        let error = host.github().create_tag(&repository(), &draft(None)).await;
        assert_eq!(error, Err(expected), "{status} {message}");
    }
    let host = Host::start().await;
    host.post("/repos/octocat/hello/git/refs")
        .status(403)
        .header("x-ratelimit-remaining", "0")
        .header("retry-after", "30")
        .body(r#"{"message":"API rate limit exceeded"}"#)
        .await;
    let error = host.github().create_tag(&repository(), &draft(None)).await;
    assert_eq!(
        error,
        Err(CodeHostError::RateLimited {
            retry_after_secs: Some(30)
        })
    );
}
