use super::*;
use crate::providers::codehost::error::CodeHostError;
use crate::providers::codehost::gitlab::test_support::{at, ms, query, repository, user, Host};
use crate::providers::codehost::model::pipelines::CodePipelineStatus;

const MR: &str = "/merge_requests/7";

const LISTED: &str = r#"{"iid":7,"title":"Tags","author":{"username":"ana"},
    "reviewers":[{"username":"marina"},{"username":null}],
    "created_at":"2026-12-01T10:00:00Z","web_url":"https://gitlab.com/northwind/app/-/merge_requests/7",
    "work_in_progress":true,"source_branch":"feature/tags","target_branch":"main","sha":"head"}"#;

#[tokio::test]
async fn the_open_ones_come_from_every_page() {
    let host = Host::start().await;
    host.get(&at("/merge_requests"))
        .query("page", "2")
        .body(r#"[{"iid":8,"title":"Older","draft":false}]"#)
        .await;
    host.get(&at("/merge_requests"))
        .query("state", "opened")
        .status(200)
        .header("x-next-page", "2")
        .body(&format!("[{LISTED}]"))
        .await;
    let open = host.gitlab().open(&repository()).await.unwrap();
    assert_eq!(open.len(), 2);
    let tags = &open[0];
    assert!(tags.is_draft && !open[1].is_draft);
    assert_eq!(tags.requested_reviewers, ["marina"]);
    assert_eq!(tags.head_sha.as_deref(), Some("head"));
    assert_eq!(tags.source_branch.as_deref(), Some("feature/tags"));
    assert_eq!(tags.closure, None);
}

#[tokio::test]
async fn gitlab_counts_the_open_ones() {
    for (total, has_next, count, is_lower_bound) in [
        (Some("340"), true, 340, false),
        (None, true, 2, true),
        (None, false, 2, false),
        // Less than what is there says nothing.
        (Some("1"), true, 2, true),
    ] {
        let host = Host::start().await;
        let mut route = host.get(&at("/merge_requests")).status(200);
        if let Some(total) = total {
            route = route.header("x-total", total);
        }
        if has_next {
            route = route.has_next();
        }
        route.body(r#"[{"iid":1},{"iid":2}]"#).await;
        let counted = host.gitlab().open_count(&repository()).await.unwrap();
        assert_eq!(counted.count, count, "{total:?}");
        assert_eq!(counted.is_lower_bound, is_lower_bound, "{total:?}");
    }
}

#[tokio::test]
async fn the_last_ones_closed_are_merged_or_not_latest_first() {
    let host = Host::start().await;
    host.get(&at("/merge_requests"))
        .query("state", "merged")
        .body(
            r#"[{"iid":1,"title":"A","merged_at":"2026-12-01T10:00:00Z","reviewers":[{"username":"ana"}]},
                {"iid":2,"title":"B","merged_at":"2026-12-03T10:00:00Z"}]"#,
        )
        .await;
    host.get(&at("/merge_requests"))
        .query("state", "closed")
        .body(r#"[{"iid":3,"title":"C","closed_at":"2026-12-02T10:00:00Z"}]"#)
        .await;
    let closed = host.gitlab().recently_closed(&repository()).await.unwrap();
    let seen: Vec<_> = closed.iter().map(|it| (it.number, it.closure)).collect();
    assert_eq!(
        seen,
        [
            (2, Some(CodePullRequestClosure::Merged)),
            (3, Some(CodePullRequestClosure::Closed)),
            (1, Some(CodePullRequestClosure::Merged)),
        ]
    );
    assert_eq!(closed[2].closed_at_ms, ms("2026-12-01T10:00:00Z"));
    // Nobody is asked any more.
    assert!(closed[2].requested_reviewers.is_empty());
}

#[tokio::test]
async fn a_detail_has_what_a_review_and_a_merge_take() {
    let host = Host::start().await;
    host.get(&at(MR))
        .body(
            r#"{"iid":7,"title":"Tags","description":"Desc","author":{"id":3,"username":"ana","name":"Ana Lima"},
                "state":"opened","draft":false,"source_branch":"feature/tags","target_branch":"main","sha":"older",
                "diff_refs":{"base_sha":"base","head_sha":"head","start_sha":"start"},
                "created_at":"2026-12-09T10:00:00Z","detailed_merge_status":"not_approved",
                "force_remove_source_branch":true,"changes_count":"1000+"}"#,
        )
        .await;
    host.get(&at(""))
        .body(r#"{"id":42,"merge_method":"ff","squash_option":"default_on","remove_source_branch_after_merge":false}"#)
        .await;
    host.get(&at("/merge_requests/7/approvals"))
        .body(r#"{"approved_by":[],"approvals_left":2,"user_has_approved":false}"#)
        .await;
    let detail = host
        .gitlab()
        .detail(&repository(), 7, Some(&user("ANA")))
        .await
        .unwrap();
    assert_eq!(detail.head_sha.as_deref(), Some("head"));
    assert_eq!(detail.base_sha.as_deref(), Some("base"));
    assert_eq!(detail.start_sha.as_deref(), Some("start"));
    assert_eq!(detail.author_display_name.as_deref(), Some("Ana Lima"));
    assert!(detail.is_viewer_author);
    assert_eq!(
        detail.mergeability.blocks,
        [CodeMergeBlock::ApprovalsMissing { missing: Some(2) }]
    );
    assert_eq!(
        detail.allowed_merge_methods,
        [CodeMergeMethod::Squash, CodeMergeMethod::FastForward]
    );
    assert_eq!(detail.default_merge_method, Some(CodeMergeMethod::Squash));
    // The merge request says more than the project.
    assert!(detail.deletes_source_branch_by_default);
    assert_eq!(detail.changed_files_count, Some(1000));
}

#[tokio::test]
async fn a_detail_only_needs_the_merge_request() {
    let host = Host::start().await;
    host.get(&at(MR))
        .body(r#"{"iid":7,"title":"Tags","state":"merged","sha":"head"}"#)
        .await;
    let gitlab = host.gitlab();
    let detail = gitlab.detail(&repository(), 7, None).await.unwrap();
    assert_eq!(detail.state, CodePullRequestState::Merged);
    assert_eq!(detail.head_sha.as_deref(), Some("head"));
    assert_eq!(detail.mergeability.blocks, [CodeMergeBlock::NotOpen]);
    assert_eq!(
        detail.allowed_merge_methods,
        [CodeMergeMethod::Merge, CodeMergeMethod::Squash]
    );
    assert!(!detail.is_viewer_author);
    let gone = gitlab.detail(&repository(), 9, None).await;
    assert_eq!(gone, Err(CodeHostError::NotFound));
}

fn wire(fields: &str) -> MergeRequestDetailWire {
    serde_json::from_str(&format!(r#"{{"iid":1,"title":"t",{fields}}}"#)).unwrap()
}

#[test]
fn every_merge_status_says_what_is_in_the_way() {
    let blocked = |block| CodeMergeability::blocked(vec![block]);
    let other = |code: &str| {
        blocked(CodeMergeBlock::Other {
            code: Some(code.into()),
        })
    };
    let live = r#","head_pipeline":{"status":"running"}"#;
    let failed = r#","head_pipeline":{"status":"failed"}"#;
    for (status, more, expected) in [
        ("mergeable", "", CodeMergeability::mergeable()),
        ("checking", "", CodeMergeability::unknown()),
        ("unchecked", "", CodeMergeability::unknown()),
        ("conflict", "", blocked(CodeMergeBlock::Conflicts)),
        (
            "ci_must_pass",
            failed,
            blocked(CodeMergeBlock::ChecksFailing),
        ),
        ("ci_must_pass", "", blocked(CodeMergeBlock::ChecksFailing)),
        ("ci_must_pass", live, blocked(CodeMergeBlock::ChecksPending)),
        (
            "ci_still_running",
            "",
            blocked(CodeMergeBlock::ChecksPending),
        ),
        ("draft_status", "", blocked(CodeMergeBlock::Draft)),
        (
            "discussions_not_resolved",
            "",
            blocked(CodeMergeBlock::UnresolvedThreads),
        ),
        ("need_rebase", "", blocked(CodeMergeBlock::BehindTarget)),
        (
            "requested_changes",
            "",
            blocked(CodeMergeBlock::ChangesRequested),
        ),
        (
            "jira_association_missing",
            "",
            other("jira_association_missing"),
        ),
    ] {
        let request = wire(&format!(r#""detailed_merge_status":"{status}"{more}"#));
        let mergeability = request.mergeability(request.state(), None);
        assert_eq!(mergeability, expected, "{status} {more}");
    }
}

#[test]
fn an_older_server_only_tells_conflicts() {
    let blocked = |block| CodeMergeability::blocked(vec![block]);
    for (fields, expected) in [
        (
            r#""merge_status":"can_be_merged""#,
            CodeMergeability::mergeable(),
        ),
        (
            r#""merge_status":"cannot_be_merged""#,
            blocked(CodeMergeBlock::Conflicts),
        ),
        (
            r#""has_conflicts":true"#,
            blocked(CodeMergeBlock::Conflicts),
        ),
        (
            r#""merge_status":"can_be_merged","work_in_progress":true"#,
            blocked(CodeMergeBlock::Draft),
        ),
        (r#""merge_status":"unchecked""#, CodeMergeability::unknown()),
    ] {
        let request = wire(fields);
        let mergeability = request.mergeability(request.state(), None);
        assert_eq!(mergeability, expected, "{fields}");
    }
    assert_eq!(
        wire(r#""state":"locked""#).state(),
        CodePullRequestState::Closed
    );
}

#[test]
fn the_project_says_how_to_merge() {
    use CodeMergeMethod::{Merge, RebaseMerge, Squash};
    for (settings, expected) in [
        (
            r#"{"merge_method":"merge","squash_option":"never"}"#,
            &[Merge][..],
        ),
        (
            r#"{"merge_method":"rebase_merge","squash_option":"always"}"#,
            &[Squash],
        ),
        (
            r#"{"merge_method":"rebase_merge","squash_option":"default_off"}"#,
            &[RebaseMerge, Squash],
        ),
        ("{}", &[Merge, Squash]),
    ] {
        let wire: MergeSettingsWire = serde_json::from_str(settings).unwrap();
        assert_eq!(wire.allowed_methods(), expected, "{settings}");
    }
}

#[tokio::test]
async fn the_files_come_by_page_with_their_diff() {
    let host = Host::start().await;
    host.get(&at("/merge_requests/7/diffs"))
        .status(200)
        .has_next()
        .body(r#"[{"old_path":"a.kt","new_path":"a.kt","diff":"@@ -1 +1 @@\n-a\n+b\n"}]"#)
        .await;
    let gitlab = host.gitlab();
    let request = detail_of(&host).await;
    let page = gitlab
        .changed_files(&repository(), &request, None)
        .await
        .unwrap();
    assert_eq!(page.next_cursor.as_deref(), Some("2"));
    let diff = gitlab
        .file_diff(&repository(), &request, &page.items[0])
        .await
        .unwrap();
    assert_eq!((diff.additions, diff.deletions), (1, 1));
}

/// Merge request 7, opened by ana, at `head`.
async fn detail_of(host: &Host) -> CodePullRequestDetail {
    host.get(&at(MR))
        .body(
            r#"{"iid":7,"title":"Tags","state":"opened","author":{"username":"ana"},"sha":"head",
                "reviewers":[{"username":"marina"},{"username":"Diego"},{"username":"lukas"}]}"#,
        )
        .await;
    host.gitlab()
        .detail(&repository(), 7, Some(&user("marina")))
        .await
        .unwrap()
}

#[tokio::test]
async fn reviewers_combine_who_was_asked_who_answered_and_who_approved() {
    let host = Host::start().await;
    let request = detail_of(&host).await;
    host.get(&at("/merge_requests/7/reviewers"))
        .body(
            r#"[{"user":{"username":"marina"},"state":"requested_changes"},
                {"user":{"username":"diego"},"state":"reviewed"},
                {"user":{"username":"lukas"},"state":"unreviewed"},{"state":"reviewed"}]"#,
        )
        .await;
    host.get(&at("/merge_requests/7/approvals"))
        .body(
            r#"{"approved_by":[{"user":{"username":"diego","name":"Diego"}},{"user":{"username":"sofia"}}]}"#,
        )
        .await;
    let gitlab = host.gitlab();
    let reviewers = gitlab
        .reviewers(&repository(), &request, Some(&user("lukas")))
        .await
        .unwrap();
    let seen: Vec<_> = reviewers
        .iter()
        .map(|it| (it.id.as_str(), it.verdict))
        .collect();
    assert_eq!(
        seen,
        [
            ("lukas", CodeReviewVerdict::Pending),
            ("marina", CodeReviewVerdict::ChangesRequested),
            // Named once, whatever the case.
            ("Diego", CodeReviewVerdict::Approved),
            ("sofia", CodeReviewVerdict::Approved),
        ]
    );
    assert!(reviewers[0].is_viewer && !reviewers[1].is_viewer);
    assert_eq!(reviewers[2].display_name.as_deref(), Some("Diego"));
}

#[tokio::test]
async fn the_conversation_leaves_gitlabs_own_notes_out() {
    let host = Host::start().await;
    let request = detail_of(&host).await;
    host.get(&at("/merge_requests/7/discussions"))
        .body(
            r#"[{"id":"d1","notes":[{"id":1,"body":"approved","system":true,"created_at":"2026-12-09T09:00:00Z"}]},
                {"id":"d2","notes":[
                  {"id":2,"body":"Page it","author":{"username":"marina"},"created_at":"2026-12-09T10:00:00Z",
                   "resolvable":true,"resolved":true,
                   "position":{"old_path":"old.kt","new_path":"a.kt","old_line":40,"new_line":42}},
                  {"id":3,"body":"OK","author":{"username":"ana"},"created_at":"2026-12-09T10:05:00Z",
                   "resolvable":true,"resolved":false}]},
                {"id":"d3","notes":[{"id":4,"body":"Thanks","author":{"username":"ana"},"created_at":"2026-12-09T08:00:00Z"}]},
                {"id":"d4","notes":[{"id":5,"body":"Old","created_at":"2026-12-09T07:00:00Z","resolvable":true,"resolved":true,
                   "position":{"old_path":"b.kt","new_path":"b.kt","old_line":3,"new_line":null}}]},
                {"id":"d5","notes":[{"id":6,"body":"The file","created_at":"2026-12-09T11:00:00Z",
                   "position":{"old_path":"c.kt","new_path":"c.kt"}}]},
                {"notes":[]}]"#,
        )
        .await;
    let threads = host
        .gitlab()
        .conversation(&repository(), &request, Some(&user("ana")))
        .await
        .unwrap();
    let seen: Vec<_> = threads
        .iter()
        .map(|it| (it.id.as_str(), it.kind, it.is_resolved))
        .collect();
    assert_eq!(
        seen,
        [
            ("d4", CodeReviewThreadKind::Line, Some(true)),
            ("d3", CodeReviewThreadKind::General, None),
            // One of its comments is not.
            ("d2", CodeReviewThreadKind::Line, Some(false)),
            ("d5", CodeReviewThreadKind::General, None),
        ]
    );
    assert_eq!(
        threads[0].position,
        Some(CodeReviewLinePosition {
            path: "b.kt".into(),
            old_path: None,
            old_line: Some(3),
            new_line: None,
            side: CodeReviewLineSide::Old,
        })
    );
    let page_it = threads[2].position.as_ref().unwrap();
    assert_eq!(page_it.side, CodeReviewLineSide::New);
    assert_eq!((page_it.old_line, page_it.new_line), (Some(40), Some(42)));
    assert_eq!(page_it.old_path.as_deref(), Some("old.kt"));
    assert!(!threads[2].comments[0].is_viewer && threads[2].comments[1].is_viewer);
}

#[tokio::test]
async fn the_checks_are_the_pipelines_of_the_head() {
    let host = Host::start().await;
    let mut request = detail_of(&host).await;
    host.get(&at("/pipelines"))
        .query("sha", "head")
        .body(r#"[{"id":9,"status":"running","ref":"refs/merge-requests/7/head","sha":"head"}]"#)
        .await;
    let gitlab = host.gitlab();
    let checks = gitlab.checks(&repository(), &request).await.unwrap();
    assert_eq!(checks[0].status, CodePipelineStatus::Running);
    assert_eq!(checks[0].pull_request_number, Some(7));
    request.head_sha = None;
    assert_eq!(gitlab.checks(&repository(), &request).await, Ok(vec![]));
}

fn listed(number: i64) -> CodePullRequest {
    let mut request = CodePullRequest::from(
        serde_json::from_str::<MergeRequestWire>(r#"{"iid":1,"title":"t"}"#).unwrap(),
    );
    request.number = number;
    request.requested_reviewers = vec!["ana".into()];
    request
}

#[tokio::test]
async fn a_row_sums_up_the_reviews() {
    let host = Host::start().await;
    host.get(&at("/merge_requests"))
        .body(r#"[{"iid":7,"has_conflicts":true},{"iid":8}]"#)
        .await;
    for (number, approved) in [
        (7, r#"[{"user":{"username":"marina"}}]"#),
        (8, r#"[{"user":{"username":"ana"}}]"#),
    ] {
        host.get(&at(&format!("/merge_requests/{number}/approvals")))
            .body(&format!(r#"{{"approved_by":{approved}}}"#))
            .await;
    }
    // The approvals of 9 cannot be read.
    let requests = [listed(7), listed(8), listed(9)];
    let gitlab = host.gitlab();
    let rows = gitlab
        .review_summaries(&repository(), &requests, Some(&user("ana")))
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].approvals, 1);
    assert!(rows[0].awaits_viewer && !rows[1].awaits_viewer);
    assert_eq!(rows[0].has_conflicts, Some(true));
    assert_eq!(rows[1].has_conflicts, None);

    let asked = host.all_requests().await.len();
    let none = gitlab.review_summaries(&repository(), &[], None).await;
    assert_eq!(none, Ok(vec![]));
    assert_eq!(host.all_requests().await.len(), asked);
}

#[tokio::test]
async fn a_sync_reads_the_notes_of_what_was_updated() {
    let host = Host::start().await;
    host.get(&at("/merge_requests"))
        .body(
            r#"[{"iid":7,"title":"Tags","user_notes_count":2,"web_url":"https://gitlab.com/northwind/app/-/merge_requests/7"},
                {"iid":8,"title":"Quiet","user_notes_count":0},
                {"iid":9,"title":"Gone","user_notes_count":1}]"#,
        )
        .await;
    host.get(&at("/merge_requests/7/notes"))
        .body(
            r#"[{"id":1,"body":"Before","created_at":"2026-12-01T09:00:00Z"},
                {"id":2,"body":"After","author":{"username":"ana"},"created_at":"2026-12-01T11:00:00Z",
                 "position":{"new_path":"a.kt","new_line":4}},
                {"id":3,"body":"Later","created_at":"2026-12-01T12:00:00Z"},
                {"id":4,"body":"added 1 commit","system":true,"created_at":"2026-12-01T12:00:00Z"}]"#,
        )
        .await;
    let since = ms("2026-12-01T10:00:00Z").unwrap();
    let gitlab = host.gitlab();
    let comments = gitlab
        .comments_since(&repository(), since, &[])
        .await
        .unwrap();
    let ids: Vec<_> = comments.iter().map(|it| it.id.as_str()).collect();
    assert_eq!(ids, ["note.3", "note.2"]);
    let after = &comments[1];
    assert_eq!(after.pull_request_number, 7);
    assert_eq!(after.file_path.as_deref(), Some("a.kt"));
    assert_eq!(after.line, Some(4));
    assert_eq!(
        after.web_url.as_deref(),
        Some("https://gitlab.com/northwind/app/-/merge_requests/7#note_2")
    );
    assert!(host
        .requests(&at("/merge_requests/8/notes"))
        .await
        .is_empty());
    let request = &host.requests(&at("/merge_requests")).await[0];
    assert_eq!(query(request, "state").as_deref(), Some("all"));
    assert_eq!(ms(&query(request, "updated_after").unwrap()), Some(since));
}

#[tokio::test]
async fn a_sync_of_notes_stops_when_the_token_does() {
    let host = Host::start().await;
    host.get(&at("/merge_requests"))
        .body(r#"[{"iid":7,"title":"Tags"}]"#)
        .await;
    host.get(&at("/merge_requests/7/notes"))
        .status(401)
        .mount()
        .await;
    let result = host.gitlab().comments_since(&repository(), 0, &[]).await;
    assert_eq!(result, Err(CodeHostError::InvalidToken));
}
