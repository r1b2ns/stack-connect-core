use super::super::test_support::*;
use super::*;
use crate::providers::codehost::areas::feed::FeedApi;
use crate::providers::codehost::error::CodeHostError;
use crate::providers::codehost::model::repository::testing;

const DAY_MS: i64 = 24 * 3_600 * 1_000;

fn pull(number: i64, day: u8, more: &str) -> String {
    format!(
        r#"{{"pullRequestId":{number},"title":"Fix {number}","status":"active",
            "creationDate":"2026-12-{day:02}T10:00:00Z","repository":{{"name":"web site"}}{more}}}"#
    )
}

/// Everything of `Mobile App` that waits for Ana.
async fn has_everything(host: &Host) {
    let pulls = project("/git/pullrequests");
    let reviewer = |vote: i64| format!(r#","reviewers":[{{"id":"{ANA}","vote":{vote}}}]"#);
    host.get(&pulls)
        .query("searchCriteria.reviewerId", &ANA.to_uppercase())
        .query("searchCriteria.status", "active")
        .body(&list(&format!(
            "{},{},{}",
            pull(1, 1, &reviewer(0)),
            pull(2, 2, &reviewer(10)),
            pull(3, 3, &format!(r#","isDraft":true{}"#, reviewer(0))),
        )))
        .await;
    host.get(&pulls)
        .query("searchCriteria.creatorId", &ANA.to_uppercase())
        .body(&list(&pull(4, 4, "")))
        .await;
    host.post(&project("/wit/wiql"))
        .body_contains("[System.AssignedTo] = @Me")
        .body(r#"{"workItems":[{"id":12}]}"#)
        .await;
    host.get(&project("/wit/workitems"))
        .query("ids", "12")
        .body(&list(
            r#"{"id":12,"fields":{"System.Title":"Crash","System.ChangedDate":"2026-12-05T10:00:00Z"}}"#,
        ))
        .await;
    host.get(&project("/build/builds"))
        .query("requestedFor", &ANA.to_uppercase())
        .query("resultFilter", "failed")
        .body(&list(
            r#"{"id":42,"buildNumber":"7","finishTime":"2026-12-06T10:00:00Z","definition":{"name":"CI"},
                "repository":{"name":"app"},"_links":{"web":{"href":"https://dev.azure.com/northwind/b"}}}"#,
        ))
        .await;
}

#[tokio::test]
async fn what_waits_is_put_together() {
    let host = Host::start().await;
    has_everything(&host).await;
    let azure = host.azure();
    let items = azure
        .inbox(CodeInboxFilter::Unread, Some(&ana()), &[repository()])
        .await
        .unwrap();
    let rows: Vec<_> = items
        .iter()
        .map(|it| (it.id.as_str(), it.reason, it.title.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            ("build.42", CodeInboxReason::CiFailed, "CI #7"),
            ("workitem.12", CodeInboxReason::Assigned, "Crash"),
            ("pr.4.author", CodeInboxReason::Author, "Fix 4"),
            (
                "pr.1.reviewRequested",
                CodeInboxReason::ReviewRequested,
                "Fix 1"
            ),
        ]
    );
    assert!(items.iter().all(|it| it.is_unread && !it.can_mark_read));
    let site = "https://dev.azure.com/northwind";
    let build = &items[0];
    assert_eq!(build.repository_path, "northwind/Mobile App/app");
    assert_eq!(build.subject_kind, CodeInboxSubjectKind::Run);
    assert_eq!(
        build.target,
        CodeFeedTarget::Run {
            run_id: Some("42".into()),
            job_id: None
        }
    );
    // A work item belongs to the project.
    assert_eq!(items[1].repository_path, "northwind/Mobile App");
    assert_eq!(
        items[1].web_url,
        Some(format!("{site}/Mobile%20App/_workitems/edit/12"))
    );
    let review = &items[3];
    assert_eq!(review.repository_path, "northwind/Mobile App/web site");
    assert_eq!(
        review.web_url,
        Some(format!("{site}/Mobile%20App/_git/web%20site/pullrequest/1"))
    );
    assert_eq!(
        review.target,
        CodeFeedTarget::PullRequest {
            number: 1,
            comment_id: None,
            opens_review: true
        }
    );
    let builds = &host.requests(&project("/build/builds")).await[0];
    let since = ms(&query(builds, "minTime").unwrap()).unwrap();
    let age = azure.http.now_ms() - since;
    assert!((6 * DAY_MS..=8 * DAY_MS).contains(&age), "{age}");

    // A build that failed is nobody's conversation.
    let items = azure
        .inbox(
            CodeInboxFilter::Participating,
            Some(&ana()),
            &[repository()],
        )
        .await
        .unwrap();
    assert_eq!(items.len(), 3);
}

#[tokio::test]
async fn each_project_is_looked_at_once_and_ten_at_most() {
    let host = Host::start().await;
    let of = |path: String| CodeHostRepository {
        host: CodeHostKind::AzureDevOps,
        ..testing::repository(&path)
    };
    let mut repositories = vec![of("northwind/P0/a".into()), of("Northwind/p0/b".into())];
    repositories.extend((1..15).map(|n| of(format!("northwind/P{n}/a"))));
    repositories.push(testing::repository("octocat/app"));
    let result = host
        .azure()
        .inbox(CodeInboxFilter::All, Some(&ana()), &repositories)
        .await;
    // Nothing could be read.
    assert_eq!(result, Err(CodeHostError::NotFound));
    let calls = host.calls().await;
    let queries = calls.iter().filter(|call| call.ends_with("/wit/wiql"));
    assert_eq!(queries.count(), PROJECTS);
    assert_eq!(calls.len(), PROJECTS * 4);

    let other = [testing::repository("octocat/app")];
    let items = host
        .azure()
        .inbox(CodeInboxFilter::All, None, &other)
        .await
        .unwrap();
    assert!(items.is_empty());
}

#[tokio::test]
async fn a_part_that_fails_does_not_cost_the_others() {
    let host = Host::start().await;
    host.post(&project("/wit/wiql"))
        .body(r#"{"workItems":[{"id":12}]}"#)
        .await;
    host.get(&project("/wit/workitems"))
        .body(&list(r#"{"id":12,"fields":{"System.Title":"Crash"}}"#))
        .await;
    let azure = host.azure();
    // Known, and every other listing answers 404.
    let items = azure
        .inbox(CodeInboxFilter::All, Some(&ana()), &[repository()])
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    // Not known: only the host can tell whose work items they are.
    let calls = host.all_requests().await.len();
    let items = azure
        .inbox(CodeInboxFilter::All, None, &[repository()])
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(host.all_requests().await.len(), calls + 3);
}
