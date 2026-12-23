use super::*;
use crate::providers::codehost::github::test_support::{body, ms, query, repository, user, Host};
use crate::providers::codehost::model::pipelines::testing::run;
use crate::providers::codehost::model::pull_requests::{
    CodeReviewDraftComment, CodeReviewSubmissionVerdict,
};

const PULLS: &str = "/repos/octocat/hello/pulls";
const PULL: &str = "/repos/octocat/hello/pulls/128";
const LINE_COMMENTS: &str = "/repos/octocat/hello/pulls/128/comments";

fn detail() -> CodePullRequestDetail {
    let wire: PullDetailWire = serde_json::from_value(json!({
        "number": 128, "title": "Tags", "state": "open",
        "head": { "ref": "feature/tags", "sha": "head" },
        "base": { "ref": "main", "sha": "base" },
    }))
    .unwrap();
    wire.into_detail(MergeSettingsWire::default(), &[], vec![], None, false)
}

/// Pull request 128: asked of `bruno`, with everyone's reviews and a failed
/// run of its head.
async fn host_with_pull(state: &str, author: &str) -> Host {
    let host = Host::start().await;
    let pull = json!({
        "number": 128, "title": "feat: select tags", "body": "Lets you pick a tag.",
        "user": { "login": author }, "state": "open", "draft": false, "merged": false,
        "head": { "ref": "feature/tags", "sha": "headsha", "repo": { "full_name": "octocat/hello" } },
        "base": { "ref": "main", "sha": "basesha", "repo": { "full_name": "octocat/hello" } },
        "created_at": "2026-12-09T10:00:00Z", "html_url": "https://github.com/octocat/hello/pull/128",
        "mergeable": true, "mergeable_state": state,
        "additions": 38, "deletions": 6, "changed_files": 4,
        "requested_reviewers": [{ "login": "bruno" }],
        "requested_teams": [{ "slug": "ios", "name": "iOS" }],
    });
    host.get(PULL).body(&pull.to_string()).await;
    host.get("/repos/octocat/hello")
        .body(
            r#"{"allow_merge_commit":false,"allow_squash_merge":true,
            "allow_rebase_merge":true,"delete_branch_on_merge":false}"#,
        )
        .await;
    host.get(&format!("{PULL}/reviews"))
        .body(
            r#"[{"id":1,"user":{"login":"diego-s"},"state":"APPROVED","submitted_at":"2026-12-09T11:00:00Z"},
            {"id":2,"user":{"login":"marina-k"},"state":"COMMENTED","submitted_at":"2026-12-09T11:10:00Z"},
            {"id":3,"user":{"login":"marina-k"},"state":"CHANGES_REQUESTED","submitted_at":"2026-12-09T11:20:00Z"},
            {"id":4,"user":{"login":"diego-s"},"state":"COMMENTED","submitted_at":"2026-12-09T11:30:00Z"},
            {"id":5,"user":{"login":"ana-lima"},"state":"COMMENTED","submitted_at":"2026-12-09T11:40:00Z"},
            {"id":6,"user":{"login":"lukas-k"},"state":"APPROVED","submitted_at":"2026-12-09T11:45:00Z"},
            {"id":7,"user":{"login":"lukas-k"},"state":"DISMISSED","submitted_at":"2026-12-09T11:50:00Z"}]"#,
        )
        .await;
    host.get("/repos/octocat/hello/actions/runs")
        .query("head_sha", "headsha")
        .body(
            r#"{"workflow_runs":[
            {"id":813,"name":"UI Tests","workflow_id":1,"status":"completed","conclusion":"success","run_started_at":"2026-12-09T10:01:00Z"},
            {"id":814,"name":"UI Tests","workflow_id":1,"status":"completed","conclusion":"failure","run_started_at":"2026-12-09T10:05:00Z"},
            {"id":815,"name":"Lint","workflow_id":2,"status":"completed","conclusion":"success","run_started_at":"2026-12-09T10:04:00Z"}]}"#,
        )
        .await;
    host
}

// MARK: - Lists

#[tokio::test]
async fn open_pull_requests_carry_who_is_asked_and_their_branches() {
    let host = Host::start().await;
    host.get(PULLS)
        .body(
            r#"[{"number":42,"title":"Add widget","user":{"login":"ana"},"draft":true,
            "head":{"ref":"feature/widget","sha":"h"},"base":{"ref":"main","sha":"b"},
            "requested_reviewers":[{"login":"octocat"},{"login":"bob"}],"requested_teams":[{"slug":"ios"}]}]"#,
        )
        .await;
    let pulls = host.github().open(&repository()).await.unwrap();
    let pull = &pulls[0];
    assert!(pull.is_draft);
    assert_eq!(pull.requested_reviewers, ["octocat", "bob"]);
    assert_eq!(pull.source_branch.as_deref(), Some("feature/widget"));
    assert_eq!(pull.target_branch.as_deref(), Some("main"));
    assert_eq!(pull.head_sha.as_deref(), Some("h"));
    assert_eq!(pull.closure, None);
}

#[tokio::test]
async fn the_count_is_one_page_and_says_when_there_is_more() {
    let host = Host::start().await;
    host.get(PULLS)
        .has_next()
        .body(r#"[{"number":1},{"number":2}]"#)
        .await;
    let count = host.github().open_count(&repository()).await.unwrap();
    assert_eq!((count.count, count.is_lower_bound), (2, true));
    let requests = host.all_requests().await;
    assert_eq!(requests.len(), 1);
    assert_eq!(query(&requests[0], "state").as_deref(), Some("open"));
    assert_eq!(query(&requests[0], "per_page").as_deref(), Some("100"));
}

#[tokio::test]
async fn closed_pull_requests_tell_merged_from_closed() {
    let host = Host::start().await;
    host.get(PULLS)
        .body(
            r#"[{"number":40,"title":"Map style","merged_at":"2026-12-14T10:00:00Z","closed_at":"2026-12-14T10:00:01Z"},
            {"number":39,"title":"Tiles","merged_at":null,"closed_at":"2026-12-13T09:00:00Z"}]"#,
        )
        .await;
    let pulls = host.github().recently_closed(&repository()).await.unwrap();
    assert_eq!(pulls[0].closure, Some(CodePullRequestClosure::Merged));
    assert_eq!(pulls[0].closed_at_ms, ms("2026-12-14T10:00:00Z"));
    assert_eq!(pulls[1].closure, Some(CodePullRequestClosure::Closed));
    assert_eq!(pulls[1].closed_at_ms, ms("2026-12-13T09:00:00Z"));
    let request = &host.all_requests().await[0];
    for (name, value) in [("state", "closed"), ("sort", "updated"), ("per_page", "30")] {
        assert_eq!(query(request, name).as_deref(), Some(value));
    }
}

// MARK: - Detail

#[tokio::test]
async fn a_blocked_detail_says_what_blocks_it() {
    let host = host_with_pull("blocked", "ana-lima").await;
    let viewer = user("bruno");
    let detail = host
        .github()
        .detail(&repository(), 128, Some(&viewer))
        .await
        .unwrap();
    assert_eq!(detail.state, CodePullRequestState::Open);
    assert_eq!(detail.body, "Lets you pick a tag.");
    assert_eq!(
        (detail.source_branch.as_str(), detail.target_branch.as_str()),
        ("feature/tags", "main")
    );
    assert_eq!(detail.head_sha.as_deref(), Some("headsha"));
    assert_eq!(detail.base_sha.as_deref(), Some("basesha"));
    assert!(!detail.is_viewer_author && !detail.is_from_fork);
    assert!(!detail.deletes_source_branch_by_default);
    assert_eq!(
        detail.allowed_merge_methods,
        [CodeMergeMethod::Squash, CodeMergeMethod::Rebase]
    );
    assert_eq!(detail.default_merge_method, Some(CodeMergeMethod::Squash));
    assert_eq!(
        (
            detail.changed_files_count,
            detail.additions,
            detail.deletions
        ),
        (Some(4), Some(38), Some(6))
    );
    assert_eq!(
        detail.mergeability,
        CodeMergeability::blocked(vec![
            CodeMergeBlock::ChecksFailing,
            CodeMergeBlock::ChangesRequested
        ])
    );
}

#[tokio::test]
async fn a_clean_detail_of_the_viewer_asks_nothing_more() {
    let host = host_with_pull("clean", "bruno").await;
    let viewer = user("Bruno");
    let detail = host
        .github()
        .detail(&repository(), 128, Some(&viewer))
        .await
        .unwrap();
    assert!(detail.is_viewer_author);
    assert_eq!(detail.mergeability, CodeMergeability::mergeable());
    assert_eq!(host.calls().await.len(), 3);
}

#[tokio::test]
async fn a_detail_survives_what_it_cannot_read() {
    let host = Host::start().await;
    host.get(PULL)
        .body(
            r#"{"number":128,"title":"t","state":"open","mergeable_state":"clean","user":{"login":"ana"},
            "head":{"ref":"x","sha":"h","repo":{"full_name":"ana/hello"}},"base":{"ref":"main","repo":{"full_name":"octocat/hello"}}}"#,
        )
        .await;
    let github = host.github();
    let detail = github.detail(&repository(), 128, None).await.unwrap();
    assert!(detail.is_from_fork && !detail.is_viewer_author);
    // What the repository allows is unknown: the merge decides.
    assert_eq!(detail.allowed_merge_methods.len(), 3);
    let missing = github.detail(&repository(), 1, None).await;
    assert_eq!(missing, Err(CodeHostError::NotFound));
}

#[test]
fn every_mergeable_state() {
    let pull = |state: Option<&str>, mergeable: Option<bool>| -> PullDetailWire {
        serde_json::from_value(json!({
            "number": 1, "title": "t", "state": "open",
            "mergeable": mergeable, "mergeable_state": state,
        }))
        .unwrap()
    };
    let of = |state, mergeable, reviewers: &[CodeReviewer], runs| {
        mergeability(
            &pull(state, mergeable),
            CodePullRequestState::Open,
            reviewers,
            runs,
        )
    };
    let blocked = |block| CodeMergeability::blocked(vec![block]);
    let yes = Some(true);
    for (state, mergeable, expected) in [
        (Some("clean"), yes, CodeMergeability::mergeable()),
        (Some("unstable"), yes, CodeMergeability::mergeable()),
        (Some("dirty"), yes, blocked(CodeMergeBlock::Conflicts)),
        (Some("draft"), yes, blocked(CodeMergeBlock::Draft)),
        (Some("behind"), yes, blocked(CodeMergeBlock::BehindTarget)),
        (Some("unknown"), None, CodeMergeability::unknown()),
        (None, None, CodeMergeability::unknown()),
        (None, Some(false), blocked(CodeMergeBlock::Conflicts)),
        (
            Some("blocked"),
            yes,
            blocked(CodeMergeBlock::ApprovalsMissing { missing: None }),
        ),
    ] {
        assert_eq!(of(state, mergeable, &[], vec![]), expected, "{state:?}");
    }
    let approved = [CodeReviewer {
        id: "a".into(),
        login: None,
        display_name: None,
        verdict: CodeReviewVerdict::Approved,
        is_required: false,
        is_viewer: false,
        is_team: false,
    }];
    assert_eq!(
        of(Some("blocked"), yes, &approved, vec![]),
        blocked(CodeMergeBlock::Other {
            code: Some("blocked".into())
        })
    );
    let running = vec![run("1", CodePipelineStatus::Running)];
    assert_eq!(
        of(Some("blocked"), yes, &approved, running),
        blocked(CodeMergeBlock::ChecksPending)
    );
    let merged = mergeability(
        &pull(Some("clean"), yes),
        CodePullRequestState::Merged,
        &[],
        vec![],
    );
    assert_eq!(merged, blocked(CodeMergeBlock::NotOpen));
}

#[tokio::test]
async fn reviewers_keep_their_latest_verdict_and_the_viewer_comes_first() {
    let host = host_with_pull("blocked", "ana-lima").await;
    let viewer = user("bruno");
    let reviewers = host
        .github()
        .reviewers(&repository(), &detail(), Some(&viewer))
        .await
        .unwrap();
    let verdicts: Vec<_> = reviewers
        .iter()
        .map(|reviewer| (reviewer.id.as_str(), reviewer.verdict))
        .collect();
    // The author's own reviews are left out.
    assert_eq!(
        verdicts,
        [
            ("bruno", CodeReviewVerdict::Pending),
            ("diego-s", CodeReviewVerdict::Approved),
            ("marina-k", CodeReviewVerdict::ChangesRequested),
            ("lukas-k", CodeReviewVerdict::Commented),
            ("team:ios", CodeReviewVerdict::Pending),
        ]
    );
    assert!(reviewers[0].is_viewer && reviewers[4].is_team);
}

#[tokio::test]
async fn checks_are_the_latest_run_of_each_workflow() {
    let host = host_with_pull("clean", "ana-lima").await;
    let github = host.github();
    let of_head = CodePullRequestDetail {
        head_sha: Some("headsha".into()),
        ..detail()
    };
    let checks = github.checks(&repository(), &of_head).await.unwrap();
    let ids: Vec<_> = checks.iter().map(|run| run.id.as_str()).collect();
    assert_eq!(ids, ["814", "815"]);
    let without_head = CodePullRequestDetail {
        head_sha: None,
        ..detail()
    };
    let none = github.checks(&repository(), &without_head).await.unwrap();
    assert_eq!(none, []);
}

#[tokio::test]
async fn changed_files_are_read_by_page_with_their_patches() {
    let host = Host::start().await;
    host.get(&format!("{PULL}/files"))
        .has_next()
        .body(
            r#"[{"filename":"a.swift","status":"modified","additions":1,"deletions":1,"patch":"@@ -1,1 +1,1 @@\n-a\n+b"},
            {"filename":"new.swift","previous_filename":"old.swift","status":"renamed","additions":0,"deletions":0}]"#,
        )
        .await;
    let github = host.github();
    let page = github
        .changed_files(&repository(), &detail(), None)
        .await
        .unwrap();
    assert_eq!(page.items[1].previous_path.as_deref(), Some("old.swift"));
    assert_eq!(page.next_cursor.as_deref(), Some("2"));
    let diff = github
        .file_diff(&repository(), &detail(), &page.items[0])
        .await
        .unwrap();
    assert_eq!((diff.additions, diff.deletions), (1, 1));
    assert_eq!(host.calls().await.len(), 1);
}

// MARK: - Conversation

#[tokio::test]
async fn the_conversation_groups_line_comments_into_threads() {
    let host = Host::start().await;
    // A fine-grained token without "Issues": the rest is still there.
    host.get("/repos/octocat/hello/issues/128/comments")
        .status(403)
        .body(r#"{"message":"Resource not accessible"}"#)
        .await;
    host.get(&format!("{PULL}/reviews"))
        .body(
            r#"[{"id":9,"user":{"login":"diego-s"},"state":"APPROVED","body":"Looks good.","submitted_at":"2026-12-09T09:00:00Z"},
            {"id":10,"user":{"login":"diego-s"},"state":"COMMENTED","body":"","submitted_at":"2026-12-09T09:30:00Z"}]"#,
        )
        .await;
    host.get(LINE_COMMENTS)
        .body(
            r#"[{"id":78,"user":{"login":"bruno"},"body":"Agreed.","path":"Tags.swift","line":42,"side":"RIGHT","in_reply_to_id":77,"created_at":"2026-12-09T10:05:00Z"},
            {"id":77,"user":{"login":"marina-k"},"body":"This does not page.","path":"Tags.swift","line":42,"side":"RIGHT","created_at":"2026-12-09T10:00:00Z"},
            {"id":80,"user":{"login":"lukas-k"},"body":"Old line.","path":"a.swift","line":null,"original_line":7,"side":"LEFT","created_at":"2026-12-09T08:00:00Z"},
            {"id":"unreadable"}]"#,
        )
        .await;
    let viewer = user("bruno");
    let threads = host
        .github()
        .conversation(&repository(), &detail(), Some(&viewer))
        .await
        .unwrap();
    let ids: Vec<_> = threads.iter().map(|thread| thread.id.as_str()).collect();
    assert_eq!(ids, ["80", "review.9", "77"], "oldest first");
    let (outdated, review, line) = (&threads[0], &threads[1], &threads[2]);
    assert!(outdated.is_outdated);
    let position = outdated.position.as_ref().unwrap();
    assert_eq!(
        (position.side, position.old_line),
        (CodeReviewLineSide::Old, Some(7))
    );
    assert_eq!(review.kind, CodeReviewThreadKind::Review);
    assert_eq!(
        review.comments[0].verdict,
        Some(CodeReviewVerdict::Approved)
    );
    assert!(!review.can_reply);
    let bodies: Vec<_> = line.comments.iter().map(|c| c.body.as_str()).collect();
    assert_eq!(bodies, ["This does not page.", "Agreed."]);
    assert!(line.comments[1].is_viewer && !line.comments[0].is_viewer);
    assert!(line.can_reply && !line.is_outdated);
    assert_eq!(line.is_resolved, None);
    assert_eq!(line.position.as_ref().unwrap().new_line, Some(42));
}

#[tokio::test]
async fn a_conversation_that_cannot_be_read_fails() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/issues/128/comments")
        .status(500)
        .body("{}")
        .await;
    let result = host
        .github()
        .conversation(&repository(), &detail(), Some(&user("bruno")))
        .await;
    assert_eq!(result, Err(CodeHostError::Server { status: 500 }));
}

#[test]
fn a_loop_of_replies_does_not_hang() {
    let comments: Vec<CommentWire> = serde_json::from_value(json!([
        { "id": 1, "in_reply_to_id": 2 },
        { "id": 2, "in_reply_to_id": 1 },
    ]))
    .unwrap();
    let grouped: usize = group_by_root(comments)
        .iter()
        .map(|group| group.comments.len())
        .sum();
    assert_eq!(grouped, 2);
}

fn listed(number: i64, requested: &[&str]) -> CodePullRequest {
    let wire: PullWire = serde_json::from_value(json!({
        "number": number, "title": "t", "user": { "login": "ana" },
        "requested_reviewers":
            requested.iter().map(|login| json!({ "login": login })).collect::<Vec<_>>(),
    }))
    .unwrap();
    wire.into()
}

#[tokio::test]
async fn review_summaries_read_the_reviews_of_each_pull_request() {
    let host = Host::start().await;
    for (number, state) in [(1, "APPROVED"), (2, "CHANGES_REQUESTED")] {
        host.get(&format!("{PULLS}/{number}/reviews"))
            .body(&format!(
                r#"[{{"id":1,"user":{{"login":"a"}},"state":"{state}","submitted_at":"2026-12-09T09:00:00Z"}}]"#
            ))
            .await;
    }
    let github = host.github();
    // The third one cannot be read and is left out.
    let pulls = [listed(1, &["bruno"]), listed(2, &[]), listed(3, &[])];
    let summaries = github
        .review_summaries(&repository(), &pulls, Some(&user("bruno")))
        .await
        .unwrap();
    assert_eq!(summaries.len(), 2);
    assert!(summaries[0].awaits_viewer && !summaries[0].changes_requested);
    assert_eq!(summaries[0].approvals, 1);
    assert!(summaries[1].changes_requested && !summaries[1].awaits_viewer);
    let none = github.review_summaries(&repository(), &[], None).await;
    assert_eq!(none.unwrap(), []);
    assert_eq!(host.calls().await.len(), 3);
}

const NEW_COMMENTS: &str = r#"[
    {"id":1,"html_url":"https://github.com/octocat/hello/pull/42#issuecomment-1","issue_url":"https://api.github.com/repos/octocat/hello/issues/42",
     "body":"  LGTM  ","user":{"login":"ana"},"created_at":"2026-12-07T11:00:00Z"},
    {"id":2,"html_url":"https://github.com/octocat/hello/issues/7#issuecomment-2","issue_url":"https://api.github.com/repos/octocat/hello/issues/7",
     "body":"An issue's comment","user":{"login":"bo"},"created_at":"2026-12-07T11:30:00Z"},
    {"id":3,"html_url":"https://example.com/somewhere","issue_url":"https://api.github.com/repos/octocat/hello/issues/43",
     "body":"Known by its number","user":{"login":"cy"},"created_at":"2026-12-07T12:00:00Z"},
    {"id":4,"html_url":"https://github.com/octocat/hello/pull/42#issuecomment-4","body":"Edited today","user":{"login":"ana"},"created_at":"2026-11-30T09:00:00Z"},
    {"id":"not-a-number"}]"#;

#[tokio::test]
async fn new_comments_are_those_of_pull_requests_with_their_line() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/issues/comments")
        .body(NEW_COMMENTS)
        .await;
    host.get("/repos/octocat/hello/pulls/comments")
        .body(
            r#"[{"id":10,"path":"Sources/App.swift","line":12,"body":"Nit: rename","user":{"login":"dee"},"created_at":"2026-12-07T13:00:00Z",
             "pull_request_url":"https://api.github.com/repos/octocat/hello/pulls/42"},
            {"id":11,"path":"README.md","line":null,"original_line":3,"body":"Outdated","user":{"login":"dee"},"created_at":"2026-12-07T12:30:00Z",
             "pull_request_url":"https://api.github.com/repos/octocat/hello/pulls/44"}]"#,
        )
        .await;
    let since = ms("2026-12-07T10:00:00Z").unwrap();
    let comments = host
        .github()
        .comments_since(&repository(), since, &[listed(43, &[])])
        .await
        .unwrap();
    let found: Vec<_> = comments
        .iter()
        .map(|comment| {
            (
                comment.id.as_str(),
                comment.pull_request_number,
                comment.line,
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("review.10", 42, Some(12)),
            ("review.11", 44, Some(3)),
            ("issue.3", 43, None),
            ("issue.1", 42, None),
        ]
    );
    assert_eq!(comments[3].body, "LGTM");
    let request = &host.requests("/repos/octocat/hello/issues/comments").await[0];
    assert_eq!(
        query(request, "since").as_deref(),
        Some("2026-12-07T10:00:00Z")
    );
    assert_eq!(query(request, "sort").as_deref(), Some("updated"));
}

#[tokio::test]
async fn without_the_issues_permission_line_comments_are_still_read() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/issues/comments")
        .status(403)
        .body("{}")
        .await;
    host.get("/repos/octocat/hello/pulls/comments")
        .body(
            r#"[{"id":10,"path":"a.swift","line":1,"created_at":"2026-12-07T13:00:00Z",
            "pull_request_url":"https://api.github.com/repos/octocat/hello/pulls/42"}]"#,
        )
        .await;
    let comments = host.github().comments_since(&repository(), 0, &[]).await;
    assert_eq!(comments.unwrap()[0].id, "review.10");
}

#[test]
fn a_long_comment_is_cut_on_a_character() {
    let cut = excerpt(Some(&"é".repeat(MAX_COMMENT_CHARS + 50)), MAX_COMMENT_CHARS);
    assert_eq!(cut.chars().count(), MAX_COMMENT_CHARS + 1);
    assert!(cut.ends_with('…'));
    assert_eq!(excerpt(None, 10), "");
}

// MARK: - Writes

fn position(line: Option<u32>, side: CodeReviewLineSide) -> CodeReviewLinePosition {
    let is_old = side == CodeReviewLineSide::Old;
    CodeReviewLinePosition {
        path: "a.swift".into(),
        old_path: None,
        old_line: line.filter(|_| is_old),
        new_line: line.filter(|_| !is_old),
        side,
    }
}

fn submission(position: CodeReviewLinePosition) -> CodeReviewSubmission {
    CodeReviewSubmission {
        verdict: CodeReviewSubmissionVerdict::RequestChanges,
        summary: " Please page. ".into(),
        comments: vec![CodeReviewDraftComment {
            position,
            body: "Why?".into(),
        }],
    }
}

#[tokio::test]
async fn a_review_is_one_call_with_its_line_comments() {
    let host = Host::start().await;
    let path = format!("{PULL}/reviews");
    host.post(&path).body(r#"{"id":10}"#).await;
    let github = host.github();
    let review = submission(position(Some(7), CodeReviewLineSide::Old));
    github
        .submit_review(&repository(), &detail(), &review)
        .await
        .unwrap();
    let approval = CodeReviewSubmission {
        verdict: CodeReviewSubmissionVerdict::Approve,
        summary: "  ".into(),
        comments: vec![],
    };
    github
        .submit_review(&repository(), &detail(), &approval)
        .await
        .unwrap();
    let requests = host.requests(&path).await;
    assert_eq!(
        body(&requests[0]),
        json!({
            "event": "REQUEST_CHANGES", "body": "Please page.", "commit_id": "head",
            "comments": [{ "path": "a.swift", "body": "Why?", "line": 7, "side": "LEFT" }],
        })
    );
    assert_eq!(
        body(&requests[1]),
        json!({ "event": "APPROVE", "commit_id": "head", "comments": [] })
    );
}

/// Dropping it would lose what the person wrote.
#[tokio::test]
async fn a_comment_without_a_line_is_refused_before_anything_is_sent() {
    let host = Host::start().await;
    let github = host.github();
    let nowhere = position(None, CodeReviewLineSide::New);
    let review = github
        .submit_review(&repository(), &detail(), &submission(nowhere.clone()))
        .await;
    assert!(matches!(review, Err(CodeHostError::InvalidArgument { .. })));
    let comment = github
        .add_line_comment(&repository(), &detail(), &nowhere, "x")
        .await;
    assert!(matches!(
        comment,
        Err(CodeHostError::InvalidArgument { .. })
    ));
    assert!(host.calls().await.is_empty());
}

#[tokio::test]
async fn comments_and_replies_go_where_the_thread_is() {
    let host = Host::start().await;
    host.post(LINE_COMMENTS)
        .status(201)
        .body(r#"{"id":90,"user":{"login":"bruno"},"body":"Nit","path":"a.swift","line":3,"side":"RIGHT"}"#)
        .await;
    host.post(&format!("{LINE_COMMENTS}/90/replies"))
        .status(201)
        .body(r#"{"id":91,"body":"Done","in_reply_to_id":90}"#)
        .await;
    host.post("/repos/octocat/hello/issues/128/comments")
        .status(201)
        .body(r#"{"id":92,"body":"Thanks"}"#)
        .await;
    let github = host.github();
    let (repository, detail) = (repository(), detail());
    let at = position(Some(3), CodeReviewLineSide::New);
    let thread = github
        .add_line_comment(&repository, &detail, &at, "Nit")
        .await
        .unwrap();
    assert_eq!(thread.id, "90");
    assert_eq!(thread.position.as_ref(), Some(&at));
    assert!(thread.comments[0].is_viewer && thread.can_reply);
    assert_eq!(
        body(&host.requests(LINE_COMMENTS).await[0]),
        json!({ "body": "Nit", "commit_id": "head", "path": "a.swift", "line": 3, "side": "RIGHT" })
    );
    let reply = github.reply(&repository, &detail, &thread, "Done").await;
    assert_eq!(reply.unwrap().id, "91");
    // A comment of the conversation has no replies: another one follows it.
    let general = CodeReviewThread {
        id: "issue.5".into(),
        kind: CodeReviewThreadKind::General,
        can_reply: false,
        ..thread
    };
    let answer = github.reply(&repository, &detail, &general, "Thanks").await;
    assert_eq!(answer.unwrap().id, "issue.92");
}
