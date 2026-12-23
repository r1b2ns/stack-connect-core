use super::*;
use crate::providers::codehost::github::test_support::{body, query, repository, user, Host};

const ISSUES: &str = "/repos/octocat/hello/issues";
const ISSUE: &str = "/repos/octocat/hello/issues/117";
const ANSWER: &str = r#"{"number":117,"title":"Sync crashes","state":"open","labels":[{"name":"bug","color":"d73a4a"}]}"#;

#[tokio::test]
async fn the_issues_assigned_to_the_viewer_leave_pull_requests_out() {
    let host = Host::start().await;
    host.get(ISSUES)
        .has_next()
        .body(
            r#"[{"number":117,"title":"Investigate","state":"open","user":{"login":"octocat"},
            "labels":[{"name":"help wanted","color":"34C759"}],"assignees":[{"login":"octocat"}],"comments":2,
            "body":"- [x] one\n- [ ] two","sub_issues_summary":{"total":2,"completed":1}},
            {"number":118,"title":"A pull request","state":"open","pull_request":{}}]"#,
        )
        .await;
    let viewer = user("octocat");
    let page = host
        .github()
        .issues(
            &repository(),
            CodeIssueFilter::AssignedToMe,
            Some(&viewer),
            None,
        )
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.next_cursor.as_deref(), Some("2"));
    let issue = &page.items[0];
    let half = Some(CodeTaskProgress {
        completed: 1,
        total: 2,
    });
    assert_eq!(issue.labels[0].color_hex.as_deref(), Some("34c759"));
    assert_eq!(
        (issue.task_progress, issue.sub_issue_progress),
        (half, half)
    );
    assert_eq!(issue.comment_count, Some(2));
    assert_eq!(issue.assignees, ["octocat"]);
    let request = &host.requests(ISSUES).await[0];
    assert_eq!(query(request, "assignee").as_deref(), Some("octocat"));
    assert_eq!(query(request, "state").as_deref(), Some("open"));
}

#[tokio::test]
async fn each_filter_asks_its_own_question() {
    let host = Host::start().await;
    host.get(ISSUES).body("[]").await;
    let github = host.github();
    let viewer = user("octocat");
    for (filter, cursor) in [
        (CodeIssueFilter::Mine, None),
        (CodeIssueFilter::Closed, Some("3")),
    ] {
        github
            .issues(&repository(), filter, Some(&viewer), cursor)
            .await
            .unwrap();
    }
    let requests = host.requests(ISSUES).await;
    assert_eq!(query(&requests[0], "creator").as_deref(), Some("octocat"));
    assert_eq!(query(&requests[1], "creator"), None);
    assert_eq!(query(&requests[1], "state").as_deref(), Some("closed"));
    assert_eq!(query(&requests[1], "page").as_deref(), Some("3"));
    // Without a viewer nothing is theirs.
    let nobody = github
        .issues(&repository(), CodeIssueFilter::AssignedToMe, None, None)
        .await
        .unwrap();
    assert_eq!(nobody.items, []);
    assert_eq!(host.requests(ISSUES).await.len(), 2);
}

#[tokio::test]
async fn an_issue_has_its_sub_issues_and_why_it_was_closed() {
    let host = Host::start().await;
    host.get(ISSUE)
        .body(
            r#"{"number":117,"title":"Investigate","state":"closed","state_reason":"not_planned",
            "sub_issues_summary":{"total":2,"completed":1}}"#,
        )
        .await;
    host.get(&format!("{ISSUE}/sub_issues"))
        .body(
            r#"[{"number":118,"title":"Spike","state":"closed"},{"number":119,"title":"Design","state":"open"}]"#,
        )
        .await;
    let issue = host.github().issue(&repository(), 117).await.unwrap();
    assert_eq!(issue.state, CodeIssueState::Closed);
    assert_eq!(issue.close_reason, Some(CodeIssueCloseReason::NotPlanned));
    let sub_issues: Vec<_> = issue
        .sub_issues
        .iter()
        .map(|issue| (issue.number, issue.state))
        .collect();
    assert_eq!(
        sub_issues,
        [(118, CodeIssueState::Closed), (119, CodeIssueState::Open)]
    );
}

#[tokio::test]
async fn an_issue_shows_without_its_sub_issues_and_a_pull_request_is_none() {
    let host = Host::start().await;
    host.get(ISSUE)
        .body(r#"{"number":117,"title":"t","state":"open","sub_issues_summary":{"total":2}}"#)
        .await;
    host.get(&format!("{ISSUES}/8"))
        .body(r#"{"number":8,"title":"t","state":"open","pull_request":{}}"#)
        .await;
    let github = host.github();
    let issue = github.issue(&repository(), 117).await.unwrap();
    assert_eq!(issue.sub_issues, []);
    assert_eq!(
        github.issue(&repository(), 8).await,
        Err(CodeHostError::NotFound)
    );
}

#[tokio::test]
async fn comments_are_read_and_written() {
    let host = Host::start().await;
    let path = format!("{ISSUE}/comments");
    host.get(&path)
        .body(r#"[{"id":5,"body":"Looks good","user":{"login":"mona"}}]"#)
        .await;
    host.post(&path)
        .status(201)
        .body(r#"{"id":9,"body":"Thanks","user":{"login":"octocat"}}"#)
        .await;
    let github = host.github();
    let comments = github.issue_comments(&repository(), 117).await.unwrap();
    assert_eq!(comments[0].author.as_deref(), Some("mona"));
    let comment = github
        .add_issue_comment(&repository(), 117, "Thanks")
        .await
        .unwrap();
    assert_eq!(comment.id, "9");
    assert_eq!(
        body(&host.requests(&path).await[1]),
        json!({ "body": "Thanks" })
    );
}

fn draft(body: &str, names: &[&str]) -> CodeIssueDraft {
    CodeIssueDraft {
        title: "Sync crashes".into(),
        body: body.into(),
        labels: names.iter().map(ToString::to_string).collect(),
        assignees: names.iter().map(ToString::to_string).collect(),
        work_item_type: None,
    }
}

#[tokio::test]
async fn a_new_issue_sends_only_what_is_set() {
    let host = Host::start().await;
    host.post(ISSUES).status(201).body(ANSWER).await;
    let github = host.github();
    let created = github
        .create_issue(&repository(), &draft("- [ ] One", &["bug"]))
        .await
        .unwrap();
    assert_eq!(created.number, 117);
    github
        .create_issue(&repository(), &draft("", &[]))
        .await
        .unwrap();
    let requests = host.requests(ISSUES).await;
    assert_eq!(
        body(&requests[0]),
        json!({ "title": "Sync crashes", "body": "- [ ] One", "labels": ["bug"], "assignees": ["bug"] })
    );
    assert_eq!(body(&requests[1]), json!({ "title": "Sync crashes" }));
}

#[tokio::test]
async fn an_edit_sends_only_what_changed() {
    let host = Host::start().await;
    host.patch(ISSUE).body(ANSWER).await;
    let github = host.github();
    let nothing = CodeIssueEdit {
        title: None,
        body: None,
        labels: None,
        assignees: None,
        state: None,
        close_reason: None,
    };
    let state = |state, close_reason| CodeIssueEdit {
        state: Some(state),
        close_reason,
        ..nothing.clone()
    };
    let cases = [
        (
            CodeIssueEdit {
                body: Some("- [x] One".into()),
                ..nothing.clone()
            },
            json!({ "body": "- [x] One" }),
        ),
        (
            CodeIssueEdit {
                labels: Some(vec![]),
                ..nothing.clone()
            },
            json!({ "labels": [] }),
        ),
        (
            state(CodeIssueState::Closed, None),
            json!({ "state": "closed", "state_reason": "completed" }),
        ),
        (
            state(
                CodeIssueState::Closed,
                Some(CodeIssueCloseReason::NotPlanned),
            ),
            json!({ "state": "closed", "state_reason": "not_planned" }),
        ),
        (
            state(
                CodeIssueState::Closed,
                Some(CodeIssueCloseReason::Duplicate),
            ),
            json!({ "state": "closed", "state_reason": "duplicate" }),
        ),
        (
            state(CodeIssueState::Open, None),
            json!({ "state": "open", "state_reason": "reopened" }),
        ),
    ];
    for (edit, _) in &cases {
        github.edit_issue(&repository(), 117, edit).await.unwrap();
    }
    let requests = host.requests(ISSUE).await;
    for (request, (_, expected)) in requests.iter().zip(&cases) {
        assert_eq!(&body(request), expected);
    }
}

#[tokio::test]
async fn labels_carry_their_colors() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/labels")
        .body(r#"[{"name":"bug","color":"d73a4a"},{"color":"0075ca"}]"#)
        .await;
    let labels = host.github().issue_labels(&repository()).await.unwrap();
    assert_eq!(labels.len(), 1);
    assert_eq!(labels[0].color_hex.as_deref(), Some("d73a4a"));
}

#[tokio::test]
async fn a_read_only_token_cannot_write_an_issue() {
    let host = Host::start().await;
    host.post(ISSUES)
        .status(403)
        .body(r#"{"message":"Resource not accessible by personal access token"}"#)
        .await;
    let result = host
        .github()
        .create_issue(&repository(), &draft("", &[]))
        .await;
    assert_eq!(result, Err(CodeHostError::MissingScope));
}
