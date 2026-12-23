use super::*;
use crate::providers::codehost::areas::feed::FeedApi;
use crate::providers::codehost::error::CodeHostError;
use crate::providers::codehost::gitlab::test_support::{query, Host};

fn todo(id: i64, action: &str, target_type: &str, target: &str, state: &str) -> String {
    format!(
        r#"{{"id":{id},"action_name":"{action}","target_type":"{target_type}","target":{target},"state":"{state}",
            "target_url":"https://gitlab.com/northwind/app/-/thing/{id}","body":"Body {id}",
            "project":{{"path_with_namespace":"northwind/app"}},"updated_at":"2026-12-01T10:00:0{id}Z"}}"#
    )
}

#[test]
fn every_action_has_its_reason() {
    for (action, expected) in [
        ("review_requested", CodeInboxReason::ReviewRequested),
        ("build_failed", CodeInboxReason::CiFailed),
        ("mentioned", CodeInboxReason::Mention),
        ("directly_addressed", CodeInboxReason::Mention),
        ("assigned", CodeInboxReason::Assigned),
        ("approval_required", CodeInboxReason::ApprovalRequired),
        ("unmergeable", CodeInboxReason::StateChange),
        ("review_submitted", CodeInboxReason::Comment),
        ("marked", CodeInboxReason::Other),
    ] {
        assert_eq!(reason(Some(action)), expected, "{action}");
    }
    assert_eq!(reason(None), CodeInboxReason::Other);
}

#[tokio::test]
async fn a_todo_opens_what_it_is_about() {
    let host = Host::start().await;
    let request = r#"{"id":100,"iid":7,"title":"Tags"}"#;
    let commit = r#"{"id":"abc123","title":"Fix login"}"#;
    let todos = [
        todo(1, "review_requested", "MergeRequest", request, "pending"),
        todo(2, "build_failed", "MergeRequest", request, "pending"),
        todo(
            3,
            "assigned",
            "Issue",
            r#"{"id":5,"iid":3,"title":"Crash"}"#,
            "pending",
        ),
        todo(4, "mentioned", "Commit", commit, "pending"),
        todo(5, "build_failed", "Commit", commit, "pending"),
        todo(
            6,
            "mentioned",
            "DesignManagement::Design",
            "null",
            "pending",
        ),
        // A group's epic, and one that does not say which merge request.
        r#"{"id":7,"target_type":"Epic","state":"pending"}"#.into(),
        todo(8, "assigned", "MergeRequest", "{}", "pending"),
    ];
    host.get("/api/v4/todos")
        .body(&format!("[{}]", todos.join(",")))
        .await;
    let items = host
        .gitlab()
        .inbox(CodeInboxFilter::Unread, None, &[])
        .await
        .unwrap();
    let run = CodeFeedTarget::Run {
        run_id: None,
        job_id: None,
    };
    let seen: Vec<_> = items
        .iter()
        .map(|item| (item.id.as_str(), item.subject_kind, item.target.clone()))
        .collect();
    assert_eq!(
        seen,
        [
            (
                "1",
                CodeInboxSubjectKind::PullRequest,
                CodeFeedTarget::PullRequest {
                    number: 7,
                    comment_id: None,
                    opens_review: true,
                }
            ),
            ("2", CodeInboxSubjectKind::PullRequest, run.clone()),
            (
                "3",
                CodeInboxSubjectKind::Issue,
                CodeFeedTarget::Issue {
                    number: 3,
                    comment_id: None,
                }
            ),
            (
                "4",
                CodeInboxSubjectKind::Commit,
                CodeFeedTarget::Commit {
                    sha: "abc123".into()
                }
            ),
            ("5", CodeInboxSubjectKind::Run, run),
            (
                "6",
                CodeInboxSubjectKind::Other,
                CodeFeedTarget::Web {
                    url: "https://gitlab.com/northwind/app/-/thing/6".into()
                }
            ),
        ]
    );
    assert_eq!(items[0].title, "Tags");
    assert_eq!(items[5].title, "Body 6");
    assert!(items[0].is_unread && items[0].can_mark_read);
}

#[tokio::test]
async fn each_filter_asks_for_its_states() {
    let host = Host::start().await;
    let issue = r#"{"id":5,"iid":3,"title":"Crash"}"#;
    host.get("/api/v4/todos")
        .query("state", "pending")
        .body(&format!(
            "[{},{}]",
            todo(1, "assigned", "Issue", issue, "pending"),
            todo(3, "marked", "Issue", issue, "pending"),
        ))
        .await;
    host.get("/api/v4/todos")
        .query("state", "done")
        .body(&format!(
            "[{}]",
            todo(2, "assigned", "Issue", issue, "done")
        ))
        .await;
    let gitlab = host.gitlab();
    for (filter, expected, calls) in [
        (CodeInboxFilter::Unread, &["1", "3"][..], 1),
        // One marked by hand is not something the person takes part in.
        (CodeInboxFilter::Participating, &["1"][..], 2),
        (CodeInboxFilter::All, &["3", "2", "1"][..], 4),
    ] {
        let items = gitlab.inbox(filter, None, &[]).await.unwrap();
        let ids: Vec<_> = items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, expected, "{filter:?}");
        let requests = host.requests("/api/v4/todos").await;
        assert_eq!(requests.len(), calls, "{filter:?}");
        assert!(query(&requests[0], "state").is_some());
    }
    let all = gitlab.inbox(CodeInboxFilter::All, None, &[]).await;
    let done = &all.unwrap()[1];
    assert!(!done.is_unread && !done.can_mark_read);
}

#[tokio::test]
async fn marking_one_or_all_done_takes_the_api_scope() {
    let host = Host::start().await;
    let issue = r#"{"id":5,"iid":3,"title":"Crash"}"#;
    host.get("/api/v4/todos")
        .body(&format!(
            "[{}]",
            todo(1, "assigned", "Issue", issue, "pending")
        ))
        .await;
    host.post("/api/v4/todos/1/mark_as_done").body("{}").await;
    host.post("/api/v4/todos/mark_as_done")
        .status(403)
        .body(r#"{"error":"insufficient_scope"}"#)
        .await;
    let gitlab = host.gitlab();
    let items = gitlab
        .inbox(CodeInboxFilter::Unread, None, &[])
        .await
        .unwrap();
    assert_eq!(gitlab.mark_read(&items[0]).await, Ok(()));
    assert_eq!(
        gitlab.mark_all_read().await,
        Err(CodeHostError::MissingScope)
    );
}
