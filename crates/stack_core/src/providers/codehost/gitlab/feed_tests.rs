use super::*;
use crate::providers::codehost::error::CodeHostError;
use crate::providers::codehost::gitlab::test_support::{at, ms, query, repository, user, Host};
use crate::providers::codehost::model::feed::CodeFeedCategory;
use crate::providers::codehost::model::repository::testing;

const DATE: &str = "2026-12-07T10:00:00Z";

fn event(id: i64, action: &str, rest: &str) -> String {
    format!(
        r#"{{"id":{id},"action_name":"{action}","created_at":"{DATE}",
            "author":{{"username":"ana","avatar_url":"https://gitlab.com/ana.png"}}{rest}}}"#
    )
}

fn push(id: i64, data: &str) -> String {
    event(id, "pushed to", &format!(r#","push_data":{data}"#))
}

fn about(id: i64, action: &str, target: &str) -> String {
    event(
        id,
        action,
        &format!(r#","target_type":"{target}","target_iid":7,"target_title":"Tags""#),
    )
}

fn note(id: i64, on: &str, is_system: bool) -> String {
    event(
        id,
        "commented on",
        &format!(
            r#","target_title":"Tags","note":{{"id":55,"body":"Looks\n good","noteable_type":"{on}","noteable_iid":7,"system":{is_system}}}"#
        ),
    )
}

fn events() -> String {
    let events = [
        push(
            1,
            r#"{"action":"pushed","ref_type":"branch","ref":"main","commit_count":2,"commit_title":"Fix",
                "commit_from":"aaa","commit_to":"bbb"}"#,
        ),
        push(
            2,
            r#"{"action":"created","ref_type":"branch","ref":"feature/x","commit_from":null,"commit_to":"ccc"}"#,
        ),
        push(3, r#"{"action":"created","ref_type":"tag","ref":"v1.0"}"#),
        push(4, r#"{"action":"removed","ref_type":"branch","ref":"old"}"#),
        about(5, "opened", "MergeRequest"),
        about(6, "accepted", "MergeRequest"),
        about(7, "closed", "MergeRequest"),
        about(8, "approved", "MergeRequest"),
        about(9, "opened", "Issue"),
        about(10, "closed", "Issue"),
        note(11, "MergeRequest", false),
        note(12, "Issue", false),
        note(13, "MergeRequest", true),
        note(14, "Snippet", false),
        about(15, "opened", "Milestone"),
        r#"{"action_name":"opened"}"#.to_string(),
    ];
    format!("[{}]", events.join(","))
}

#[tokio::test]
async fn the_feed_shows_what_happened_in_each_project() {
    let host = Host::start().await;
    host.get(&at("/events")).body(&events()).await;
    let feed = host
        .gitlab()
        .activity(&user("ana"), &[repository()])
        .await
        .unwrap();
    let seen: Vec<_> = feed
        .iter()
        .map(|it| (it.id.as_str(), it.kind, it.subject.as_deref().unwrap()))
        .collect();
    assert_eq!(
        seen,
        [
            ("42.1", CodeFeedEventKind::Push, "main"),
            ("42.2", CodeFeedEventKind::BranchCreated, "feature/x"),
            ("42.3", CodeFeedEventKind::TagCreated, "v1.0"),
            ("42.5", CodeFeedEventKind::PullRequestOpened, "!7"),
            ("42.6", CodeFeedEventKind::PullRequestMerged, "!7"),
            ("42.7", CodeFeedEventKind::PullRequestClosed, "!7"),
            ("42.8", CodeFeedEventKind::PullRequestReview, "!7"),
            ("42.9", CodeFeedEventKind::IssueOpened, "#7"),
            ("42.10", CodeFeedEventKind::IssueClosed, "#7"),
            ("42.11", CodeFeedEventKind::PullRequestComment, "!7"),
            ("42.12", CodeFeedEventKind::IssueComment, "#7"),
        ]
    );
    let push = &feed[0];
    assert_eq!(push.category, CodeFeedCategory::Other);
    assert_eq!(push.actor.as_deref(), Some("ana"));
    assert_eq!(push.repository_path, "northwind/mobile/app");
    assert_eq!(push.excerpt.as_deref(), Some("Fix"));
    let CodeFeedTarget::Push { reference } = &push.target else {
        panic!("{:?}", push.target);
    };
    assert_eq!(reference.before_sha.as_deref(), Some("aaa"));
    assert_eq!(reference.head_sha.as_deref(), Some("bbb"));
    assert_eq!(reference.commit_count, Some(2));
    assert!(feed[1]
        .web_url
        .as_ref()
        .unwrap()
        .ends_with("/-/commits/feature/x"));
    let comment = &feed[9];
    assert_eq!(comment.excerpt.as_deref(), Some("Looks good"));
    assert_eq!(
        comment.target,
        CodeFeedTarget::PullRequest {
            number: 7,
            comment_id: Some("55".into()),
            opens_review: false,
        }
    );
}

#[tokio::test]
async fn a_project_that_fails_does_not_cost_the_feed() {
    let host = Host::start().await;
    host.get(&at("/events")).body(&events()).await;
    let gone = CodeHostRepository {
        external_id: "43".into(),
        ..repository()
    };
    let elsewhere = testing::repository("octocat/hello");
    let gitlab = host.gitlab();
    let me = user("ana");
    let feed = gitlab
        .activity(&me, &[elsewhere.clone(), gone.clone(), repository()])
        .await;
    assert_eq!(feed.unwrap().len(), 11);
    assert_eq!(host.all_requests().await.len(), 2);
    // All of them do.
    let feed = gitlab.activity(&me, &[gone]).await;
    assert_eq!(feed, Err(CodeHostError::NotFound));
    // Nothing to read is nothing, not a failure.
    assert_eq!(gitlab.activity(&me, &[elsewhere]).await, Ok(Vec::new()));
}

#[tokio::test]
async fn only_the_first_ten_projects_are_read() {
    let host = Host::start().await;
    let projects: Vec<_> = (0..12)
        .map(|id| CodeHostRepository {
            external_id: id.to_string(),
            ..repository()
        })
        .collect();
    for project in &projects {
        host.get(&format!("/api/v4/projects/{}/events", project.external_id))
            .body("[]")
            .await;
    }
    let feed = host.gitlab().activity(&user("ana"), &projects).await;
    assert_eq!(feed, Ok(Vec::new()));
    assert_eq!(host.all_requests().await.len(), 10);
}

#[tokio::test]
async fn the_activity_of_a_project_starts_at_the_time_asked() {
    let host = Host::start().await;
    let earlier = r#"{"id":90,"action_name":"opened","target_type":"MergeRequest","target_iid":1,
        "created_at":"2026-12-07T07:59:59Z"}"#;
    let body = events().replacen('[', &format!("[{earlier},"), 1);
    host.get(&at("/events")).body(&body).await;
    let since = ms("2026-12-07T08:00:00Z").unwrap();
    let activity = host
        .gitlab()
        .repository_activity(&repository(), since)
        .await
        .unwrap();
    let mut seen: Vec<_> = activity
        .iter()
        .map(|it| (it.id.parse::<i64>().unwrap(), it.kind))
        .collect();
    seen.sort_by_key(|(id, _)| *id);
    assert_eq!(
        seen,
        [
            (1, CodeActivityKind::Push),
            (2, CodeActivityKind::Push),
            (3, CodeActivityKind::Tag),
            (5, CodeActivityKind::PullRequestOpened),
            (6, CodeActivityKind::Merge),
            (11, CodeActivityKind::Comment),
        ]
    );
    let push = activity.iter().find(|it| it.id == "1").unwrap();
    assert_eq!(push.reference.as_deref(), Some("main"));
    assert_eq!(push.commit_count, Some(2));
    let merge = activity.iter().find(|it| it.id == "6").unwrap();
    assert_eq!(merge.number, Some(7));
    assert!(merge
        .web_url
        .as_ref()
        .unwrap()
        .ends_with("/-/merge_requests/7"));
    // GitLab leaves the day itself out.
    let request = &host.requests(&at("/events")).await[0];
    assert_eq!(query(request, "after").as_deref(), Some("2026-12-06"));
}
