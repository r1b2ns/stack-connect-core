use super::*;
use crate::providers::codehost::gitlab::test_support::{
    at, body, ms, query, repository, user, Host,
};

const ISSUE: &str = r##"{"iid":3,"title":"Crash","state":"opened","author":{"username":"ana"},
    "assignees":[{"username":"diego"},{"username":""}],
    "labels":[{"name":"bug","color":"#ff0000"},"plain"],
    "description":"- [x] one\n- [ ] two","user_notes_count":4,
    "task_completion_status":{"count":5,"completed_count":2},
    "web_url":"https://gitlab.com/northwind/app/-/issues/3",
    "created_at":"2026-12-01T10:00:00Z","updated_at":"2026-12-02T10:00:00Z","closed_at":null}"##;

#[tokio::test]
async fn an_issue_has_its_labels_people_and_tasks() {
    let host = Host::start().await;
    host.get(&at("/issues/3")).body(ISSUE).await;
    let gitlab = host.gitlab();
    let issue = gitlab.issue(&repository(), 3).await.unwrap();
    assert_eq!(issue.number, 3);
    assert_eq!(issue.state, CodeIssueState::Open);
    assert_eq!(issue.author.as_deref(), Some("ana"));
    assert_eq!(issue.assignees, ["diego"]);
    let labels: Vec<_> = issue.labels.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(labels, ["bug", "plain"]);
    assert_eq!(issue.comment_count, Some(4));
    assert_eq!(issue.updated_at_ms, ms("2026-12-02T10:00:00Z"));
    let tasks = issue.task_progress.unwrap();
    // GitLab's own count, not the text's.
    assert_eq!((tasks.completed, tasks.total), (2, 5));

    host.get(&at("/issues/4"))
        .body(r#"{"iid":4,"title":"Old","state":"closed","description":"- [x] one\n- [ ] two","task_completion_status":{"count":0}}"#)
        .await;
    let issue = gitlab.issue(&repository(), 4).await.unwrap();
    assert_eq!(issue.state, CodeIssueState::Closed);
    let tasks = issue.task_progress.unwrap();
    assert_eq!((tasks.completed, tasks.total), (1, 2));
}

#[tokio::test]
async fn each_filter_asks_for_its_issues() {
    let host = Host::start().await;
    host.get(&at("/issues"))
        .status(200)
        .has_next()
        .body(&format!("[{ISSUE}]"))
        .await;
    let gitlab = host.gitlab();
    let me = user("ana");
    for (filter, state, person) in [
        (CodeIssueFilter::Open, "opened", None),
        (CodeIssueFilter::Closed, "closed", None),
        (
            CodeIssueFilter::AssignedToMe,
            "opened",
            Some("assignee_username"),
        ),
        (CodeIssueFilter::Mine, "opened", Some("author_username")),
    ] {
        let page = gitlab
            .issues(&repository(), filter, Some(&me), None)
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.next_cursor.as_deref(), Some("2"));
        let requests = host.requests(&at("/issues")).await;
        let request = requests.last().unwrap();
        assert_eq!(query(request, "state").as_deref(), Some(state));
        for name in ["assignee_username", "author_username"] {
            let expected = (person == Some(name)).then_some("ana");
            assert_eq!(query(request, name).as_deref(), expected, "{filter:?}");
        }
    }
    // Nobody to look for: not everyone's issues.
    let asked = host.all_requests().await.len();
    let page = gitlab
        .issues(&repository(), CodeIssueFilter::Mine, None, None)
        .await
        .unwrap();
    assert!(page.items.is_empty() && page.next_cursor.is_none());
    assert_eq!(host.all_requests().await.len(), asked);
}

#[tokio::test]
async fn comments_leave_gitlabs_own_out() {
    let host = Host::start().await;
    host.get(&at("/issues/3/notes"))
        .body(
            r#"[{"id":1,"body":"Same here","author":{"username":"ana"},"created_at":"2026-12-01T10:00:00Z","system":false},
                {"id":2,"body":"closed","system":true},{"body":"no id"}]"#,
        )
        .await;
    let comments = host
        .gitlab()
        .issue_comments(&repository(), 3)
        .await
        .unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].body, "Same here");
    assert_eq!(
        comments[0].web_url.as_deref(),
        Some("https://example.com/northwind/mobile/app/-/issues/3#note_1")
    );
}

#[tokio::test]
async fn an_issue_is_assigned_by_the_ids_of_its_people() {
    let host = Host::start().await;
    for (name, id) in [("ana", 7), ("diego", 8)] {
        host.get("/api/v4/users")
            .query("username", name)
            .body(&format!(r#"[{{"id":{id},"username":"{name}"}}]"#))
            .await;
    }
    host.post(&at("/issues")).status(201).body(ISSUE).await;
    let gitlab = host.gitlab();
    let draft = CodeIssueDraft {
        title: "Crash".into(),
        body: "It stops".into(),
        labels: vec!["bug".into(), "ios".into()],
        assignees: vec!["ana".into(), "diego".into()],
        work_item_type: None,
    };
    gitlab.create_issue(&repository(), &draft).await.unwrap();
    let plain = CodeIssueDraft {
        title: "Crash".into(),
        body: String::new(),
        labels: vec![],
        assignees: vec![],
        work_item_type: None,
    };
    gitlab.create_issue(&repository(), &plain).await.unwrap();
    let sent = host.requests(&at("/issues")).await;
    assert_eq!(
        body(&sent[0]),
        json!({
            "title": "Crash",
            "description": "It stops",
            "labels": "bug,ios",
            "assignee_ids": [7, 8],
        })
    );
    assert_eq!(body(&sent[1]), json!({ "title": "Crash" }));
}

#[tokio::test]
async fn an_unknown_assignee_is_said_before_anything_is_written() {
    let host = Host::start().await;
    host.get("/api/v4/users").body("[]").await;
    let edit = CodeIssueEdit {
        assignees: Some(vec!["nobody".into()]),
        ..CodeIssueEdit::default()
    };
    let result = host.gitlab().edit_issue(&repository(), 3, &edit).await;
    assert!(matches!(result, Err(CodeHostError::InvalidArgument { .. })));
    assert_eq!(host.calls().await, ["GET /api/v4/users"]);
}

#[tokio::test]
async fn an_edit_sends_only_what_changes() {
    let host = Host::start().await;
    host.put(&at("/issues/3")).body(ISSUE).await;
    let gitlab = host.gitlab();
    let edits = [
        (
            CodeIssueEdit {
                state: Some(CodeIssueState::Closed),
                ..CodeIssueEdit::default()
            },
            json!({ "state_event": "close" }),
        ),
        (
            CodeIssueEdit {
                state: Some(CodeIssueState::Open),
                ..CodeIssueEdit::default()
            },
            json!({ "state_event": "reopen" }),
        ),
        (
            // Empty takes them all off.
            CodeIssueEdit {
                labels: Some(vec![]),
                assignees: Some(vec![]),
                ..CodeIssueEdit::default()
            },
            json!({ "labels": "", "assignee_ids": [] }),
        ),
        (
            CodeIssueEdit {
                title: Some("New".into()),
                body: Some(String::new()),
                ..CodeIssueEdit::default()
            },
            json!({ "title": "New", "description": "" }),
        ),
    ];
    for (edit, expected) in edits {
        gitlab.edit_issue(&repository(), 3, &edit).await.unwrap();
        let sent = host.requests(&at("/issues/3")).await;
        assert_eq!(body(sent.last().unwrap()), expected);
    }
}

#[tokio::test]
async fn a_comment_and_the_labels_of_the_project() {
    let host = Host::start().await;
    host.post(&at("/issues/3/notes"))
        .status(201)
        .body(r#"{"id":9,"body":"Fixed","author":{"username":"ana"}}"#)
        .await;
    host.get(&at("/labels"))
        .body(r##"[{"name":"bug","color":"#ff0000"}]"##)
        .await;
    let gitlab = host.gitlab();
    let comment = gitlab
        .add_issue_comment(&repository(), 3, "Fixed")
        .await
        .unwrap();
    assert_eq!(comment.id, "9");
    let sent = &host.requests(&at("/issues/3/notes")).await[0];
    assert_eq!(body(sent), json!({ "body": "Fixed" }));
    let labels = gitlab.issue_labels(&repository()).await.unwrap();
    assert_eq!(labels[0].name, "bug");
}
