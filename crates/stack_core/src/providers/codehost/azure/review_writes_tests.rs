use super::super::test_support::*;
use super::*;
use crate::providers::codehost::model::pull_requests::CodeReviewDraftComment;

const THREAD: &str =
    r#"{"id":9,"status":"active","comments":[{"id":1,"content":"Hi","commentType":"text"}]}"#;

fn threads() -> String {
    at("/pullrequests/12/threads")
}

fn vote_path() -> String {
    at(&format!("/pullrequests/12/reviewers/{ANA}"))
}

fn changes() -> String {
    at("/pullrequests/12/iterations/3/changes")
}

fn on_line(path: &str, line: Option<u32>) -> CodeReviewLinePosition {
    CodeReviewLinePosition {
        path: path.into(),
        old_path: None,
        old_line: None,
        new_line: line,
        side: CodeReviewLineSide::New,
    }
}

fn submission(
    verdict: CodeReviewSubmissionVerdict,
    summary: &str,
    positions: Vec<CodeReviewLinePosition>,
) -> CodeReviewSubmission {
    CodeReviewSubmission {
        verdict,
        summary: summary.into(),
        comments: positions
            .into_iter()
            .map(|position| CodeReviewDraftComment {
                position,
                body: "Why?".into(),
            })
            .collect(),
    }
}

#[tokio::test]
async fn a_review_is_its_comments_then_its_summary_then_the_vote() {
    let host = Host::start().await;
    host.signs_in_ana().await;
    host.get(&changes())
        .query("$skip", "0")
        .body(
            r#"{"changeEntries":[{"changeTrackingId":1,"item":{"path":"/b.kt"}}],"nextSkip":100}"#,
        )
        .await;
    host.get(&changes())
        .query("$skip", "100")
        .body(r#"{"changeEntries":[{"changeTrackingId":7,"item":{"path":"/a.kt"}}],"nextSkip":0}"#)
        .await;
    host.post(&threads()).body(THREAD).await;
    host.put(&vote_path()).body(r#"{"vote":10}"#).await;
    let review = submission(
        CodeReviewSubmissionVerdict::Approve,
        " Good ",
        vec![on_line("a.kt", Some(8))],
    );
    host.azure()
        .submit_review(&repository(), &pull_request(), &review)
        .await
        .unwrap();
    let calls = host.calls().await;
    assert_eq!(
        calls[calls.len() - 3..],
        [
            format!("POST {}", threads()),
            format!("POST {}", threads()),
            format!("PUT {}", vote_path()),
        ]
    );
    let sent = host.requests(&threads()).await;
    assert_eq!(
        body(&sent[0]),
        json!({
            "comments": [{ "parentCommentId": 0, "content": "Why?", "commentType": 1 }],
            "status": 1,
            "threadContext": { "filePath": "/a.kt",
                "rightFileStart": { "line": 8, "offset": 1 }, "rightFileEnd": { "line": 8, "offset": 1 } },
            "pullRequestThreadContext": { "changeTrackingId": 7,
                "iterationContext": { "firstComparingIteration": 1, "secondComparingIteration": 3 } },
        })
    );
    assert_eq!(
        body(&sent[1]),
        json!({ "status": 1,
            "comments": [{ "parentCommentId": 0, "content": "Good", "commentType": 1 }] })
    );
    let vote = &host.requests(&vote_path()).await[0];
    assert_eq!(body(vote), json!({ "vote": 10 }));
}

#[tokio::test]
async fn each_verdict_is_a_vote() {
    use CodeReviewSubmissionVerdict::*;
    for (verdict, vote) in [
        (ApproveWithSuggestions, Some(5)),
        (WaitForAuthor, Some(-5)),
        (RequestChanges, Some(-10)),
        (Comment, None),
    ] {
        let host = Host::start().await;
        host.signs_in_ana().await;
        host.put(&vote_path()).body("{}").await;
        host.azure()
            .submit_review(
                &repository(),
                &pull_request(),
                &submission(verdict, "", vec![]),
            )
            .await
            .unwrap();
        let sent = host.requests(&vote_path()).await;
        assert_eq!(
            sent.first().map(body),
            vote.map(|vote| json!({ "vote": vote })),
            "{verdict:?}"
        );
    }
}

#[tokio::test]
async fn nothing_is_sent_of_a_review_that_cannot_be() {
    // Its second comment has no line.
    let host = Host::start().await;
    let review = submission(
        CodeReviewSubmissionVerdict::Comment,
        "",
        vec![on_line("a.kt", Some(1)), on_line("a.kt", None)],
    );
    let azure = host.azure();
    assert!(matches!(
        azure
            .submit_review(&repository(), &pull_request(), &review)
            .await,
        Err(CodeHostError::InvalidArgument { .. })
    ));
    assert!(matches!(
        azure
            .add_line_comment(&repository(), &pull_request(), &on_line("a", None), "x")
            .await,
        Err(CodeHostError::InvalidArgument { .. })
    ));
    assert!(host.all_requests().await.is_empty());

    // Nobody knows whose vote it is.
    host.get("/northwind/_apis/connectionData").body("{}").await;
    let review = submission(
        CodeReviewSubmissionVerdict::Approve,
        "Good",
        vec![on_line("a.kt", Some(1))],
    );
    assert!(matches!(
        azure
            .submit_review(&repository(), &pull_request(), &review)
            .await,
        Err(CodeHostError::InvalidResponse { .. })
    ));
    assert_eq!(host.all_requests().await.len(), 1);
}

#[tokio::test]
async fn a_line_that_was_removed_is_on_the_left() {
    let host = Host::start().await;
    host.post(&threads())
        .body(
            r#"{"id":9,"status":"active","threadContext":{"filePath":"/a.kt","leftFileStart":{"line":4}},
                "comments":[{"id":1,"content":"Hi"}]}"#,
        )
        .await;
    let position = CodeReviewLinePosition {
        old_line: Some(4),
        new_line: None,
        side: CodeReviewLineSide::Old,
        ..on_line("a.kt", None)
    };
    let thread = host
        .azure()
        .add_line_comment(&repository(), &pull_request(), &position, "Hi")
        .await
        .unwrap();
    assert_eq!(thread.id, "9");
    assert_eq!(thread.position, Some(position));
    assert!(thread.comments[0].is_viewer);
    // The files could not be read: the thread is on its line all the same.
    let sent = body(&host.requests(&threads()).await[0]);
    assert_eq!(sent["threadContext"]["leftFileStart"]["line"], 4);
    assert_eq!(
        sent["pullRequestThreadContext"],
        json!({ "iterationContext": { "firstComparingIteration": 1, "secondComparingIteration": 3 } })
    );
}

#[tokio::test]
async fn comments_and_answers_are_the_viewer_s() {
    let host = Host::start().await;
    host.post(&threads()).body(THREAD).await;
    host.post(&at("/pullrequests/12/threads/9/comments"))
        .body(r#"{"id":2,"content":"Done","publishedDate":"2026-12-01T10:00:00Z"}"#)
        .await;
    let azure = host.azure();
    let comment = azure
        .add_comment(&repository(), &pull_request(), "Hi")
        .await
        .unwrap();
    assert_eq!((comment.id.as_str(), comment.is_viewer), ("9.1", true));
    let thread = CodeReviewThread {
        id: "9".into(),
        kind: crate::providers::codehost::model::pull_requests::CodeReviewThreadKind::General,
        position: None,
        comments: vec![],
        is_resolved: None,
        is_outdated: false,
        can_reply: true,
    };
    let answer = azure
        .reply(&repository(), &pull_request(), &thread, "Done")
        .await
        .unwrap();
    assert_eq!((answer.id.as_str(), answer.is_viewer), ("9.2", true));
    assert_eq!(
        body(
            &host
                .requests(&at("/pullrequests/12/threads/9/comments"))
                .await[0]
        ),
        json!({ "parentCommentId": 1, "content": "Done", "commentType": 1 })
    );
}

fn options(method: CodeMergeMethod) -> CodeMergeOptions {
    CodeMergeOptions {
        method,
        title: Some("Fix login".into()),
        commit_message: Some("Closes 3".into()),
        delete_source_branch: true,
        expected_head_sha: Some("seen".into()),
        bypass_rules: false,
        bypass_reason: None,
    }
}

fn bypassing(reason: Option<&str>) -> CodeMergeOptions {
    CodeMergeOptions {
        bypass_rules: true,
        bypass_reason: reason.map(Into::into),
        ..options(CodeMergeMethod::Squash)
    }
}

fn pull(status: &str, merge_status: &str) -> String {
    format!(
        r#"{{"pullRequestId":12,"title":"Fix","status":"{status}","mergeStatus":"{merge_status}",
            "mergeFailureMessage":"Why not"}}"#
    )
}

/// Completes it when the first answer is `taken` and every later one `seen`.
async fn completed(options: &CodeMergeOptions, taken: &str, seen: &str) -> (Host, Result<()>) {
    let host = Host::start().await;
    let path = at("/pullrequests/12");
    host.patch(&path).body(taken).await;
    host.get(&path).body(seen).await;
    let result = host
        .azure()
        .merge(&repository(), &pull_request(), options)
        .await;
    (host, result)
}

#[tokio::test]
async fn a_merge_names_the_commit_that_was_seen() {
    for (method, strategy, has_message) in [
        (CodeMergeMethod::Merge, "noFastForward", true),
        (CodeMergeMethod::Squash, "squash", true),
        (CodeMergeMethod::RebaseMerge, "rebaseMerge", true),
        (CodeMergeMethod::Rebase, "rebase", false),
    ] {
        let done = pull("completed", "succeeded");
        let (host, result) = completed(&options(method), &done, "").await;
        assert_eq!(result, Ok(()));
        let mut completion = json!({ "mergeStrategy": strategy, "deleteSourceBranch": true });
        if has_message {
            completion["mergeCommitMessage"] = "Fix login\n\nCloses 3".into();
        }
        let requests = host.all_requests().await;
        assert_eq!(requests.len(), 1);
        assert_eq!(
            body(&requests[0]),
            json!({ "status": "completed", "lastMergeSourceCommit": { "commitId": "seen" },
                "completionOptions": completion })
        );
    }
}

#[tokio::test]
async fn a_merge_is_followed_until_it_is_done() {
    let queued = pull("active", "queued");
    let squash = options(CodeMergeMethod::Squash);
    let done = pull("completed", "succeeded");
    assert_eq!(completed(&squash, &queued, &done).await.1, Ok(()));
    // An answer that cannot be read was taken all the same.
    assert_eq!(completed(&squash, "", &done).await.1, Ok(()));

    let (host, result) = completed(&squash, &queued, &queued).await;
    assert_eq!(result, Err(CodeHostError::MergeStillProcessing));
    assert_eq!(host.all_requests().await.len(), 3);
    // A look that fails is not an end.
    let (_, result) = completed(&squash, &queued, "nonsense").await;
    assert_eq!(result, Err(CodeHostError::MergeStillProcessing));

    let why = Err(CodeHostError::Rejected {
        host_message: Some("Why not".into()),
    });
    for status in ["conflicts", "failure", "rejectedByPolicy"] {
        let seen = pull("active", status);
        assert_eq!(completed(&squash, &queued, &seen).await.1, why, "{status}");
    }
    assert_eq!(
        completed(&squash, &queued, &pull("abandoned", "queued"))
            .await
            .1,
        Err(CodeHostError::Rejected { host_message: None })
    );
}

#[tokio::test]
async fn a_bypass_needs_a_reason_and_the_right() {
    for reason in [None, Some("  ")] {
        let (host, result) = completed(&bypassing(reason), "", "").await;
        assert!(matches!(result, Err(CodeHostError::InvalidArgument { .. })));
        assert!(host.all_requests().await.is_empty());
    }
    // It is still "rejected by policy" until it is merged.
    let rejected = pull("active", "rejectedByPolicy");
    let (host, result) = completed(&bypassing(Some(" Hotfix ")), &rejected, &rejected).await;
    assert_eq!(result, Err(CodeHostError::MergeStillProcessing));
    let sent = body(&host.all_requests().await[0]);
    assert_eq!(sent["completionOptions"]["bypassPolicy"], true);
    assert_eq!(sent["completionOptions"]["bypassReason"], "Hotfix");

    for (options, expected) in [
        (
            bypassing(Some("Hotfix")),
            CodeHostError::Rejected {
                host_message: Some("TF401027: You need PullRequestBypassPolicy".into()),
            },
        ),
        (
            options(CodeMergeMethod::Squash),
            CodeHostError::MissingScope,
        ),
    ] {
        let host = Host::start().await;
        host.patch(&at("/pullrequests/12"))
            .status(403)
            .body(r#"{"message":"TF401027: You need PullRequestBypassPolicy"}"#)
            .await;
        let result = host
            .azure()
            .merge(&repository(), &pull_request(), &options)
            .await;
        assert_eq!(result, Err(expected));
    }
}

#[tokio::test]
async fn a_push_since_it_was_seen_stops_the_merge() {
    let host = Host::start().await;
    host.patch(&at("/pullrequests/12"))
        .status(409)
        .body(r#"{"message":"TF401192: The pull request was updated"}"#)
        .await;
    let result = host
        .azure()
        .merge(
            &repository(),
            &pull_request(),
            &options(CodeMergeMethod::Squash),
        )
        .await;
    assert_eq!(result, Err(CodeHostError::HeadChanged));
}

#[tokio::test]
async fn without_an_expected_commit_the_detail_s_goes() {
    let host = Host::start().await;
    host.patch(&at("/pullrequests/12"))
        .body(&pull("completed", "succeeded"))
        .await;
    let azure = host.azure();
    let unseen = CodeMergeOptions {
        expected_head_sha: None,
        ..options(CodeMergeMethod::Squash)
    };
    azure
        .merge(&repository(), &pull_request(), &unseen)
        .await
        .unwrap();
    assert_eq!(
        body(&host.all_requests().await[0])["lastMergeSourceCommit"]["commitId"],
        "head"
    );
    let empty = CodePullRequestDetail {
        head_sha: None,
        ..pull_request()
    };
    assert!(matches!(
        azure.merge(&repository(), &empty, &unseen).await,
        Err(CodeHostError::InvalidArgument { .. })
    ));
}
