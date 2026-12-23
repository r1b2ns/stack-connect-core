use super::super::test_support::*;
use super::*;

const PAGE: &str = "https://dev.azure.com/northwind/Mobile%20App/_workitems/edit";

fn wiql() -> String {
    project("/wit/wiql")
}

fn items() -> String {
    project("/wit/workitems")
}

fn item(number: i64, state: &str) -> String {
    format!(
        r#"{{"id":{number},"fields":{{"System.Title":"Item {number}","System.State":"{state}",
            "System.WorkItemType":"User Story","System.Tags":"mobile;  login ;",
            "System.AssignedTo":{{"displayName":"Ana Lima","uniqueName":"ana@example.com"}},
            "System.CreatedBy":{{"displayName":"Bruno"}},"System.AreaPath":"Mobile App",
            "System.IterationPath":"Mobile App\\Sprint 1","System.CreatedDate":"2026-12-01T10:00:00Z",
            "System.ChangedDate":"2026-12-02T10:00:00Z","Microsoft.VSTS.Common.ClosedDate":"2026-12-02T10:00:00Z",
            "System.CommentCount":2,"System.Description":"<div>Steps</div><ul><li>[x] one</li><li>[ ] two</li></ul>"}}}}"#
    )
}

/// A query that finds `numbers`.
async fn finds(host: &Host, numbers: impl Iterator<Item = i64>) {
    let found: Vec<String> = numbers.map(|id| format!(r#"{{"id":{id}}}"#)).collect();
    host.post(&wiql())
        .body(&format!(r#"{{"workItems":[{}]}}"#, found.join(",")))
        .await;
}

async fn query_of(filter: CodeIssueFilter) -> String {
    let host = Host::start().await;
    finds(&host, 0..0).await;
    let page = host
        .azure()
        .issues(&repository(), filter, None, None)
        .await
        .unwrap();
    assert!(page.items.is_empty() && page.next_cursor.is_none());
    // Nothing found, nothing read.
    let requests = host.all_requests().await;
    assert_eq!(requests.len(), 1);
    assert_eq!(query(&requests[0], "$top").as_deref(), Some("200"));
    body(&requests[0])["query"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn each_filter_is_a_query_of_the_project() {
    use CodeIssueFilter::*;
    let closed = "('Closed', 'Done', 'Removed')";
    for (filter, expected) in [
        (Open, format!("NOT IN {closed} ORDER")),
        (
            Mine,
            format!("NOT IN {closed} AND [System.CreatedBy] = @Me ORDER"),
        ),
        (
            AssignedToMe,
            "NOT IN ('Closed', 'Done', 'Removed', 'Resolved') AND [System.AssignedTo] = @Me ORDER"
                .to_string(),
        ),
        (Closed, format!("[System.State] IN {closed} ORDER")),
        (New, "[System.State] IN ('New'".to_string()),
        (Active, "[System.State] IN ('Active'".to_string()),
        (Resolved, "[System.State] IN ('Resolved'".to_string()),
    ] {
        let query = query_of(filter).await;
        assert!(query.contains(&expected), "{query}");
        assert!(query.contains("[System.TeamProject] = @project"), "{query}");
        assert!(query.ends_with("ORDER BY [System.ChangedDate] DESC"));
    }
}

#[tokio::test]
async fn a_page_keeps_the_order_of_the_query() {
    let host = Host::start().await;
    finds(&host, (1..=35).rev()).await;
    host.get(&items())
        .query("ids", "5,4,3,2,1")
        .query("errorPolicy", "omit")
        // One of them is gone: a null stands for it.
        .body(&list(&format!(
            "{},null,{}",
            item(1, "Active"),
            item(4, "Done")
        )))
        .await;
    host.get(&items()).body(&list("")).await;
    let azure = host.azure();
    let of = |cursor: Option<&'static str>| {
        let azure = &azure;
        async move {
            azure
                .issues(&repository(), CodeIssueFilter::Open, None, cursor)
                .await
                .unwrap()
        }
    };
    assert_eq!(of(None).await.next_cursor.as_deref(), Some("30"));
    let page = of(Some("30")).await;
    let numbers: Vec<_> = page.items.iter().map(|it| it.number).collect();
    assert_eq!(numbers, [4, 1]);
    assert_eq!(page.next_cursor, None);
    assert!(of(Some("900")).await.items.is_empty());

    let issue = &page.items[1];
    assert_eq!(issue.title, "Item 1");
    assert_eq!(issue.author.as_deref(), Some("Bruno"));
    assert_eq!(issue.assignees, ["Ana Lima"]);
    let labels: Vec<_> = issue.labels.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(labels, ["mobile", "login"]);
    assert_eq!(issue.comment_count, Some(2));
    assert_eq!(issue.updated_at_ms, ms("2026-12-02T10:00:00Z"));
    assert_eq!(issue.web_url, Some(format!("{PAGE}/1")));
    let fields = issue.work_item.as_ref().unwrap();
    assert_eq!(fields.item_type, "User Story");
    assert_eq!(fields.process_state, "Active");
    assert_eq!(
        fields.iteration_path.as_deref(),
        Some("Mobile App\\Sprint 1")
    );
    // Opened again: it keeps the date it was closed at.
    assert_eq!(
        (issue.state, issue.closed_at_ms),
        (CodeIssueState::Open, None)
    );
    assert_eq!(page.items[0].state, CodeIssueState::Closed);
    assert!(page.items[0].closed_at_ms.is_some());
}

#[tokio::test]
async fn a_work_item_comes_with_its_children() {
    let host = Host::start().await;
    let link = |rel: &str, number: i64| {
        format!(
            r#"{{"rel":"{rel}","url":"https://dev.azure.com/northwind/_apis/wit/workItems/{number}"}}"#
        )
    };
    let relations = [
        link("System.LinkTypes.Hierarchy-Reverse", 1),
        link(CHILD_LINK, 21),
        link(CHILD_LINK, 22),
        r#"{"rel":"AttachedFile","url":"https://dev.azure.com/x"}"#.to_string(),
    ];
    let parent = item(12, "Active");
    let parent = format!(
        r#"{},"relations":[{}]}}"#,
        parent.strip_suffix('}').unwrap(),
        relations.join(",")
    );
    host.get(&project("/wit/workitems/12"))
        .query("$expand", "relations")
        .body(&parent)
        .await;
    host.get(&items())
        .query("ids", "21,22")
        .body(&list(&format!(
            "{},{}",
            item(21, "Closed"),
            item(22, "New")
        )))
        .await;
    let issue = host.azure().issue(&repository(), 12).await.unwrap();
    let children: Vec<_> = issue
        .sub_issues
        .iter()
        .map(|it| (it.number, it.title.as_str(), it.state))
        .collect();
    assert_eq!(
        children,
        [
            (21, "Item 21", CodeIssueState::Closed),
            (22, "Item 22", CodeIssueState::Open),
        ]
    );
    assert_eq!(issue.sub_issues[0].web_url, Some(format!("{PAGE}/21")));
    let progress = CodeTaskProgress {
        completed: 1,
        total: 2,
    };
    assert_eq!(issue.sub_issue_progress, Some(progress));
    let text = issue.body.unwrap();
    assert!(text.starts_with("Steps") && !text.contains('<'), "{text}");

    // Its children cannot be read: it still can.
    let host = Host::start().await;
    host.get(&project("/wit/workitems/12")).body(&parent).await;
    let issue = host.azure().issue(&repository(), 12).await.unwrap();
    assert!(issue.sub_issues.is_empty() && issue.sub_issue_progress.is_none());
}

/// Both answer a 401: only a token that lacks the scope reads the projects.
#[tokio::test]
async fn a_missing_scope_is_told_from_a_bad_token() {
    let host = Host::start().await;
    host.post(&wiql()).status(401).body("").await;
    host.get(&project("/wit/workitems/1"))
        .status(401)
        .body("")
        .await;
    let azure = host.azure();
    let repository = repository();
    let read = || azure.issues(&repository, CodeIssueFilter::Open, None, None);
    assert_eq!(read().await, Err(CodeHostError::InvalidToken));
    host.has_projects().await;
    assert_eq!(read().await, Err(CodeHostError::MissingScope));
    assert_eq!(
        azure.issue(&repository, 1).await,
        Err(CodeHostError::MissingScope)
    );
}

fn comments() -> String {
    project("/wit/workItems/12/comments")
}

#[tokio::test]
async fn comments_are_plain_text_both_ways() {
    let host = Host::start().await;
    let comment = r#"{"id":5,"text":"<p>A &amp; B</p>","createdBy":{"displayName":"Bruno"},
        "createdDate":"2026-12-01T10:00:00Z"}"#;
    host.get(&comments())
        .query("order", "asc")
        .query("$top", "200")
        .query("api-version", "7.1-preview.4")
        .body(&format!(
            r#"{{"totalCount":2,"comments":[{comment},{{"id":6}}]}}"#
        ))
        .await;
    host.post(&comments()).body(comment).await;
    let azure = host.azure();
    let read = azure.issue_comments(&repository(), 12).await.unwrap();
    assert_eq!((read[0].id.as_str(), read[0].body.as_str()), ("5", "A & B"));
    assert_eq!(read[0].author.as_deref(), Some("Bruno"));
    assert_eq!(read[0].web_url, Some(format!("{PAGE}/12")));
    assert_eq!(read[1].body, "");
    azure
        .add_issue_comment(&repository(), 12, "a < b\nc")
        .await
        .unwrap();
    let sent = body(&host.requests(&comments()).await[1]);
    assert_eq!(
        sent,
        json!({ "text": html_text::from_plain_text("a < b\nc") })
    );
    assert!(sent["text"].as_str().unwrap().contains("a &lt; b"));
}

fn draft(title: &str) -> CodeIssueDraft {
    CodeIssueDraft {
        title: title.into(),
        body: String::new(),
        labels: vec![],
        assignees: vec![],
        work_item_type: None,
    }
}

#[tokio::test]
async fn a_new_work_item_is_a_json_patch() {
    let host = Host::start().await;
    host.post(&project("/wit/workitems/$User%20Story"))
        .body(&item(30, "New"))
        .await;
    host.post(&project("/wit/workitems/$Bug"))
        .body(&item(31, "New"))
        .await;
    let azure = host.azure();
    let made = azure
        .create_issue(
            &repository(),
            &CodeIssueDraft {
                body: "Why".into(),
                labels: vec!["mobile".into(), "login".into()],
                assignees: vec!["ana@example.com".into(), "bruno@example.com".into()],
                work_item_type: Some("User Story".into()),
                ..draft("Crash")
            },
        )
        .await
        .unwrap();
    assert_eq!(made.number, 30);
    azure
        .create_issue(&repository(), &draft("Crash"))
        .await
        .unwrap();
    let requests = host.all_requests().await;
    let sent_as = requests[0].headers.get("content-type").unwrap();
    assert_eq!(sent_as, JSON_PATCH);
    let add = |field: &str, value: &str| json!({ "op": "add", "path": format!("/fields/{field}"), "value": value });
    assert_eq!(
        body(&requests[0]),
        json!([
            add("System.Title", "Crash"),
            add("System.Description", &html_text::from_plain_text("Why")),
            add("System.Tags", "mobile; login"),
            add("System.AssignedTo", "ana@example.com"),
        ])
    );
    assert_eq!(body(&requests[1]), json!([add("System.Title", "Crash")]));
}

#[tokio::test]
async fn an_edit_only_changes_what_it_names() {
    let host = Host::start().await;
    host.patch(&project("/wit/workitems/12"))
        .body(&item(12, "New"))
        .await;
    host.azure()
        .edit_issue(
            &repository(),
            12,
            &CodeIssueEdit {
                title: Some("New title".into()),
                body: Some(String::new()),
                labels: Some(vec![]),
                assignees: Some(vec![]),
                ..CodeIssueEdit::default()
            },
        )
        .await
        .unwrap();
    let sent = body(&host.all_requests().await[0]);
    let values: Vec<_> = sent
        .as_array()
        .unwrap()
        .iter()
        .map(|change| {
            (
                change["path"].as_str().unwrap(),
                change["value"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        values,
        [
            ("/fields/System.Title", "New title"),
            ("/fields/System.Description", ""),
            ("/fields/System.Tags", ""),
            ("/fields/System.AssignedTo", ""),
        ]
    );
}

#[tokio::test]
async fn closing_goes_to_the_last_state_of_its_process() {
    let scrum = r#"{"name":"To Do","category":"Proposed"},{"name":"Doing","category":"InProgress"},
        {"name":"Done","category":"Completed"}"#;
    for (states, state, expected) in [
        (Some(scrum), CodeIssueState::Closed, "Done"),
        (Some(scrum), CodeIssueState::Open, "To Do"),
        (Some(""), CodeIssueState::Closed, "Closed"),
        (None, CodeIssueState::Open, "New"),
    ] {
        let host = Host::start().await;
        let path = project("/wit/workitems/12");
        host.get(&path)
            .query("fields", "System.WorkItemType")
            .body(r#"{"id":12,"fields":{"System.WorkItemType":"User Story"}}"#)
            .await;
        if let Some(states) = states {
            host.get(&project("/wit/workitemtypes/User%20Story/states"))
                .body(&list(states))
                .await;
        }
        host.patch(&path).body(&item(12, expected)).await;
        let edit = CodeIssueEdit {
            state: Some(state),
            ..CodeIssueEdit::default()
        };
        host.azure()
            .edit_issue(&repository(), 12, &edit)
            .await
            .unwrap();
        let requests = host.requests(&path).await;
        assert_eq!(
            body(&requests[1]),
            json!([{ "op": "add", "path": "/fields/System.State", "value": expected }])
        );
    }
}

#[tokio::test]
async fn a_refused_work_item_says_why() {
    let host = Host::start().await;
    host.post(&project("/wit/workitems/$Bug"))
        .status(400)
        .body(r#"{"message":"TF401320: Rule Error for field Severity"}"#)
        .await;
    assert_eq!(
        host.azure()
            .create_issue(&repository(), &draft("Crash"))
            .await,
        Err(CodeHostError::Rejected {
            host_message: Some("TF401320: Rule Error for field Severity".into())
        })
    );
    assert_eq!(host.azure().issue_labels(&repository()).await, Ok(vec![]));
}
