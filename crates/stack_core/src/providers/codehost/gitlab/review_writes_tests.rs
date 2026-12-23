use super::*;
use crate::providers::codehost::areas::pull_requests::PullRequestsApi;
use crate::providers::codehost::gitlab::test_support::{at, body, repository, Host};
use crate::providers::codehost::model::pull_requests::{
    CodeMergeability, CodePullRequestState, CodeReviewDraftComment, CodeReviewThreadKind,
};

const HEAD: &str = "head";

/// Merge request 7, with its diff known.
fn request() -> CodePullRequestDetail {
    CodePullRequestDetail {
        number: 7,
        title: "Tags".into(),
        body: String::new(),
        author: Some("ana".into()),
        author_display_name: None,
        state: CodePullRequestState::Open,
        source_branch: "feature/tags".into(),
        target_branch: "main".into(),
        head_sha: Some(HEAD.into()),
        base_sha: Some("base".into()),
        start_sha: Some("start".into()),
        latest_iteration_id: None,
        created_at_ms: None,
        web_url: None,
        is_viewer_author: false,
        mergeability: CodeMergeability::mergeable(),
        allowed_merge_methods: vec![CodeMergeMethod::Merge],
        default_merge_method: Some(CodeMergeMethod::Merge),
        deletes_source_branch_by_default: false,
        changed_files_count: None,
        additions: None,
        deletions: None,
        is_from_fork: false,
        viewer_can_bypass_rules: false,
    }
}

fn position(old_line: Option<u32>, new_line: Option<u32>) -> CodeReviewLinePosition {
    CodeReviewLinePosition {
        path: "a.kt".into(),
        old_path: None,
        old_line,
        new_line,
        side: if new_line.is_some() {
            CodeReviewLineSide::New
        } else {
            CodeReviewLineSide::Old
        },
    }
}

fn review(
    verdict: CodeReviewSubmissionVerdict,
    summary: &str,
    positions: &[CodeReviewLinePosition],
) -> CodeReviewSubmission {
    CodeReviewSubmission {
        verdict,
        summary: summary.into(),
        comments: positions
            .iter()
            .map(|position| CodeReviewDraftComment {
                position: position.clone(),
                body: "Page it".into(),
            })
            .collect(),
    }
}

/// `METHOD path` of every write, after the merge request's address.
async fn writes(host: &Host) -> Vec<String> {
    let base = at("/merge_requests/7");
    host.calls()
        .await
        .into_iter()
        .filter(|call| !call.starts_with("GET"))
        .map(|call| call.replace(&base, ""))
        .collect()
}

async fn takes(host: &Host, path: &str, answer: &str) {
    host.post(&at(&format!("/merge_requests/7{path}")))
        .status(201)
        .body(answer)
        .await;
}

async fn sent(host: &Host, path: &str) -> Value {
    let requests = host
        .requests(&at(&format!("/merge_requests/7{path}")))
        .await;
    let request = requests
        .iter()
        .find(|request| request.method.as_str() != "GET");
    body(request.unwrap())
}

#[tokio::test]
async fn asking_for_changes_takes_the_approval_back_and_says_so() {
    let host = Host::start().await;
    takes(&host, "/draft_notes", r#"{"id":1}"#).await;
    takes(&host, "/draft_notes/bulk_publish", "").await;
    takes(&host, "/unapprove", "{}").await;
    takes(&host, "/notes", r#"{"id":9,"body":"x"}"#).await;
    host.get(&at("/merge_requests/7/approvals"))
        .body(r#"{"user_has_approved":true}"#)
        .await;
    // An unchanged line has both numbers.
    let submission = review(
        CodeReviewSubmissionVerdict::RequestChanges,
        " Please page. ",
        &[position(Some(40), Some(42))],
    );
    host.gitlab()
        .submit_review(&repository(), &request(), &submission)
        .await
        .unwrap();
    assert_eq!(
        writes(&host).await,
        [
            "POST /draft_notes",
            "POST /draft_notes/bulk_publish",
            "POST /unapprove",
            "POST /notes"
        ]
    );
    assert_eq!(
        sent(&host, "/draft_notes").await,
        json!({
            "note": "Page it",
            "position": {
                "position_type": "text",
                "base_sha": "base",
                "start_sha": "start",
                "head_sha": "head",
                "old_path": "a.kt",
                "new_path": "a.kt",
                "old_line": 40,
                "new_line": 42,
            },
        })
    );
    assert_eq!(
        sent(&host, "/notes").await,
        json!({ "body": "**Changes requested**\n\nPlease page." })
    );
}

#[tokio::test]
async fn without_an_approval_asking_for_changes_is_only_the_note() {
    let host = Host::start().await;
    takes(&host, "/notes", r#"{"id":9}"#).await;
    let submission = review(CodeReviewSubmissionVerdict::RequestChanges, "", &[]);
    host.gitlab()
        .submit_review(&repository(), &request(), &submission)
        .await
        .unwrap();
    assert_eq!(writes(&host).await, ["POST /notes"]);
    assert_eq!(
        sent(&host, "/notes").await,
        json!({ "body": "**Changes requested**" })
    );
}

#[tokio::test]
async fn an_approval_names_the_commit_the_person_saw() {
    let host = Host::start().await;
    takes(&host, "/draft_notes", r#"{"id":1}"#).await;
    takes(&host, "/draft_notes/bulk_publish", "").await;
    takes(&host, "/approve", "{}").await;
    let submission = review(
        CodeReviewSubmissionVerdict::Approve,
        "  ",
        &[position(Some(7), None)],
    );
    host.gitlab()
        .submit_review(&repository(), &request(), &submission)
        .await
        .unwrap();
    assert_eq!(writes(&host).await.last().unwrap(), "POST /approve");
    assert_eq!(sent(&host, "/approve").await, json!({ "sha": HEAD }));
    // A removed line has only its old number.
    let draft = sent(&host, "/draft_notes").await;
    assert_eq!(draft["position"]["old_line"], 7);
    assert!(draft["position"].get("new_line").is_none());
}

#[tokio::test]
async fn a_comment_without_anything_to_say_sends_nothing() {
    let host = Host::start().await;
    let submission = review(CodeReviewSubmissionVerdict::Comment, " \n", &[]);
    host.gitlab()
        .submit_review(&repository(), &request(), &submission)
        .await
        .unwrap();
    assert!(writes(&host).await.is_empty());
}

#[tokio::test]
async fn a_comment_without_a_line_is_said_before_anything_is_sent() {
    let host = Host::start().await;
    let gitlab = host.gitlab();
    let submission = review(
        CodeReviewSubmissionVerdict::Comment,
        "",
        &[position(None, Some(1)), position(None, None)],
    );
    let no_line = gitlab
        .submit_review(&repository(), &request(), &submission)
        .await;
    assert!(matches!(
        no_line,
        Err(CodeHostError::InvalidArgument { .. })
    ));
    let mut no_diff = request();
    no_diff.base_sha = None;
    let refused = gitlab
        .add_line_comment(&repository(), &no_diff, &position(None, Some(1)), "Nit")
        .await;
    assert!(matches!(
        refused,
        Err(CodeHostError::InvalidArgument { .. })
    ));
    assert!(host.all_requests().await.is_empty());
}

#[tokio::test]
async fn a_review_that_is_refused_leaves_no_draft_behind() {
    // The second comment is refused, or publishing is.
    for refused_draft in [true, false] {
        let host = Host::start().await;
        if refused_draft {
            host.post(&at("/merge_requests/7/draft_notes"))
                .body_contains(r#""new_line":2"#)
                .status(400)
                .body(r#"{"message":"line_code can't be blank"}"#)
                .await;
        }
        takes(&host, "/draft_notes", r#"{"id":1}"#).await;
        host.post(&at("/merge_requests/7/draft_notes/bulk_publish"))
            .status(400)
            .mount()
            .await;
        host.delete(&at("/merge_requests/7/draft_notes/1"))
            .status(204)
            .mount()
            .await;
        let submission = review(
            CodeReviewSubmissionVerdict::Approve,
            "Fine",
            &[position(None, Some(1)), position(None, Some(2))],
        );
        let result = host
            .gitlab()
            .submit_review(&repository(), &request(), &submission)
            .await;
        assert!(matches!(result, Err(CodeHostError::Rejected { .. })));
        let writes = writes(&host).await;
        assert_eq!(writes.last().unwrap(), "DELETE /draft_notes/1");
        // Neither the summary nor the verdict goes out without them.
        assert!(!writes.iter().any(|call| call.contains("approve")));
        assert!(!writes.contains(&"POST /notes".to_string()));
    }
}

#[tokio::test]
async fn a_refused_approval_is_not_a_bad_token() {
    for (status, expected) in [
        (
            401,
            CodeHostError::Rejected {
                host_message: Some("401 Unauthorized".into()),
            },
        ),
        (403, CodeHostError::MissingScope),
        (409, CodeHostError::HeadChanged),
    ] {
        let host = Host::start().await;
        host.post(&at("/merge_requests/7/approve"))
            .status(status)
            .body(r#"{"message":"401 Unauthorized"}"#)
            .await;
        let submission = review(CodeReviewSubmissionVerdict::Approve, "", &[]);
        let result = host
            .gitlab()
            .submit_review(&repository(), &request(), &submission)
            .await;
        assert_eq!(result, Err(expected), "{status}");
    }
}

#[tokio::test]
async fn a_comment_on_a_line_starts_a_thread_that_takes_replies() {
    let host = Host::start().await;
    takes(
        &host,
        "/discussions",
        r#"{"id":"d9","notes":[{"id":11,"body":"Nit","author":{"username":"marina"},
            "position":{"old_path":"a.kt","new_path":"a.kt","new_line":3}}]}"#,
    )
    .await;
    takes(&host, "/discussions/d9/notes", r#"{"id":12,"body":"Done"}"#).await;
    takes(&host, "/notes", r#"{"id":13,"body":"Thanks"}"#).await;
    let gitlab = host.gitlab();
    let mut thread = gitlab
        .add_line_comment(&repository(), &request(), &position(None, Some(3)), "Nit")
        .await
        .unwrap();
    assert_eq!(thread.id, "d9");
    assert_eq!(thread.kind, CodeReviewThreadKind::Line);
    assert!(thread.comments[0].is_viewer);
    let reply = gitlab
        .reply(&repository(), &request(), &thread, "Done")
        .await
        .unwrap();
    assert_eq!(reply.id, "12");
    assert!(reply.is_viewer);
    // A general thread takes replies here too.
    thread.kind = CodeReviewThreadKind::General;
    let reply = gitlab
        .reply(&repository(), &request(), &thread, "Done")
        .await
        .unwrap();
    assert_eq!(reply.id, "12");
    let comment = gitlab
        .add_comment(&repository(), &request(), "Thanks")
        .await
        .unwrap();
    assert_eq!(comment.id, "13");
}

fn options(method: CodeMergeMethod) -> CodeMergeOptions {
    CodeMergeOptions {
        method,
        title: None,
        commit_message: None,
        delete_source_branch: false,
        expected_head_sha: None,
        bypass_rules: false,
        bypass_reason: None,
    }
}

#[tokio::test]
async fn a_merge_sends_the_message_of_the_commit_it_writes() {
    let host = Host::start().await;
    host.put(&at("/merge_requests/7/merge"))
        .body(r#"{"iid":7,"state":"merged"}"#)
        .await;
    let gitlab = host.gitlab();
    let with_text = |method| CodeMergeOptions {
        title: Some("Tags (!7)".into()),
        commit_message: Some("They page.".into()),
        delete_source_branch: true,
        expected_head_sha: Some(HEAD.into()),
        ..options(method)
    };
    let text = "Tags (!7)\n\nThey page.";
    let cases = [
        (
            with_text(CodeMergeMethod::Squash),
            json!({
                "squash": true, "should_remove_source_branch": true, "sha": HEAD,
                "squash_commit_message": text,
            }),
        ),
        (
            with_text(CodeMergeMethod::Merge),
            json!({
                "squash": false, "should_remove_source_branch": true, "sha": HEAD,
                "merge_commit_message": text,
            }),
        ),
        // It writes no commit.
        (
            with_text(CodeMergeMethod::FastForward),
            json!({ "squash": false, "should_remove_source_branch": true, "sha": HEAD }),
        ),
        (
            options(CodeMergeMethod::RebaseMerge),
            json!({ "squash": false, "should_remove_source_branch": false }),
        ),
    ];
    for (options, expected) in cases {
        gitlab
            .merge(&repository(), &request(), &options)
            .await
            .unwrap();
        let requests = host.requests(&at("/merge_requests/7/merge")).await;
        assert_eq!(body(requests.last().unwrap()), expected);
    }
}

#[tokio::test]
async fn a_merge_that_is_refused_says_why() {
    for (status, expected) in [
        (
            405,
            CodeHostError::Rejected {
                host_message: Some("405 Method Not Allowed".into()),
            },
        ),
        (
            401,
            CodeHostError::Rejected {
                host_message: Some("405 Method Not Allowed".into()),
            },
        ),
        (409, CodeHostError::HeadChanged),
    ] {
        let host = Host::start().await;
        host.put(&at("/merge_requests/7/merge"))
            .status(status)
            .body(r#"{"message":"405 Method Not Allowed"}"#)
            .await;
        let options = options(CodeMergeMethod::Merge);
        let result = host
            .gitlab()
            .merge(&repository(), &request(), &options)
            .await;
        assert_eq!(result, Err(expected), "{status}");
    }
}

#[tokio::test]
async fn the_rules_are_never_bypassed() {
    let host = Host::start().await;
    let options = CodeMergeOptions {
        bypass_rules: true,
        ..options(CodeMergeMethod::Merge)
    };
    let result = host
        .gitlab()
        .merge(&repository(), &request(), &options)
        .await;
    assert_eq!(result, Err(CodeHostError::BypassUnsupported));
    assert!(host.all_requests().await.is_empty());
}
