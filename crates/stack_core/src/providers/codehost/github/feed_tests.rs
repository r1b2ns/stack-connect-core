use super::*;
use crate::providers::codehost::github::test_support::{ms, repository, user, Host};
use crate::providers::codehost::model::feed::CodeFeedCategory;

const RECEIVED: &str = "/users/octocat/received_events";

#[tokio::test]
async fn each_event_of_the_feed_has_its_kind_and_target() {
    let host = Host::start().await;
    host.get(RECEIVED)
        .body(
            r#"[{"id":"1","type":"PullRequestEvent","actor":{"login":"ana","avatar_url":"https://avatars.example.com/1"},"repo":{"name":"org/lib"},"created_at":"2026-12-10T10:00:00Z",
             "payload":{"action":"closed","number":953,"pull_request":{"number":953,"title":"Fix panic","merged":true}}},
            {"id":"2","type":"ReleaseEvent","actor":{"login":"org"},"repo":{"name":"org/lib"},"created_at":"2026-12-10T09:00:00Z",
             "payload":{"action":"published","release":{"tag_name":"2.3.1","name":"2.3.1"}}},
            {"id":"3","type":"WatchEvent","actor":{"login":"fan"},"repo":{"name":"octocat/hello"},"created_at":"2026-12-10T08:00:00Z","payload":{"action":"started"}},
            {"id":"4","type":"ForkEvent","actor":{"login":"dev"},"repo":{"name":"octocat/hello"},"created_at":"2026-12-10T07:00:00Z",
             "payload":{"forkee":{"full_name":"dev/hello","html_url":"https://github.com/dev/hello"}}},
            {"id":"5","type":"PushEvent","actor":{"login":"octocat"},"repo":{"name":"octocat/hello"},"created_at":"2026-12-10T06:00:00Z",
             "payload":{"ref":"refs/heads/main","before":"aaa","head":"bbb","push_id":77,"commits":[{"message":"first"},{"message":"last\nbody"}]}},
            {"id":"6","type":"IssueCommentEvent","actor":{"login":"mona"},"repo":{"name":"octocat/hello"},"created_at":"2026-12-10T05:00:00Z",
             "payload":{"issue":{"number":42,"title":"PR","pull_request":{}},"comment":{"id":900,"body":"Nice\nwork"}}},
            {"id":"7","type":"IssuesEvent","actor":{"login":"mona"},"repo":{"name":"octocat/hello"},"created_at":"2026-12-10T04:00:00Z",
             "payload":{"action":"opened","issue":{"number":117,"title":"Investigate"}}},
            {"id":"8","type":"CreateEvent","repo":{"name":"octocat/hello"},"created_at":"2026-12-10T03:30:00Z","payload":{"ref":"feature/x","ref_type":"branch"}},
            {"id":"9","type":"PushEvent","repo":{"name":"octocat/hello"},"created_at":"2026-12-10T03:20:00Z","payload":{"ref":"refs/tags/v1"}},
            {"id":"10","type":"GollumEvent","repo":{"name":"octocat/hello"},"created_at":"2026-12-10T03:00:00Z","payload":{}},
            {"type":"PushEvent"}]"#,
        )
        .await;
    let events = host.github().activity(&user("octocat"), &[]).await.unwrap();
    let kinds: Vec<_> = events.iter().map(|event| event.kind).collect();
    assert_eq!(
        kinds,
        [
            CodeFeedEventKind::PullRequestMerged,
            CodeFeedEventKind::ReleasePublished,
            CodeFeedEventKind::Star,
            CodeFeedEventKind::Fork,
            CodeFeedEventKind::Push,
            CodeFeedEventKind::PullRequestComment,
            CodeFeedEventKind::IssueOpened,
            CodeFeedEventKind::BranchCreated,
        ]
    );
    let merged = &events[0];
    assert_eq!(
        merged.target,
        CodeFeedTarget::PullRequest {
            number: 953,
            comment_id: None,
            opens_review: false
        }
    );
    assert_eq!(merged.subject.as_deref(), Some("#953"));
    assert_eq!(merged.excerpt.as_deref(), Some("Fix panic"));
    assert_eq!(merged.category, CodeFeedCategory::PullRequests);
    assert!(merged.actor_avatar_url.is_some());
    assert!(merged
        .web_url
        .as_deref()
        .is_some_and(|url| url.ends_with("/org/lib/pull/953")));
    assert_eq!(
        events[1].target,
        CodeFeedTarget::Release {
            tag: Some("2.3.1".into()),
            release_id: None
        }
    );
    assert_eq!(events[2].category, CodeFeedCategory::StarsAndForks);
    assert_eq!(
        events[3].target,
        CodeFeedTarget::Repository {
            path: "dev/hello".into()
        }
    );
    assert_eq!(
        events[4].target,
        CodeFeedTarget::Push {
            reference: CodePushReference {
                branch: "main".into(),
                before_sha: Some("aaa".into()),
                head_sha: Some("bbb".into()),
                push_id: Some("77".into()),
                actor: Some("octocat".into()),
                date_ms: ms("2026-12-10T06:00:00Z"),
                commit_count: Some(2),
            }
        }
    );
    assert_eq!(events[4].excerpt.as_deref(), Some("last"));
    assert_eq!(
        events[5].target,
        CodeFeedTarget::PullRequest {
            number: 42,
            comment_id: Some("900".into()),
            opens_review: false
        }
    );
    assert_eq!(events[5].excerpt.as_deref(), Some("Nice work"));
    assert_eq!(
        events[6].target,
        CodeFeedTarget::Issue {
            number: 117,
            comment_id: None
        }
    );
}

#[tokio::test]
async fn the_feed_is_polled_politely() {
    let host = Host::start().await;
    host.get(RECEIVED)
        .header("x-poll-interval", "60")
        .body("[]")
        .await;
    let github = host.github();
    for _ in 0..2 {
        github.activity(&user("octocat"), &[]).await.unwrap();
    }
    assert_eq!(host.requests(RECEIVED).await.len(), 1);
}

#[tokio::test]
async fn the_activity_of_a_repository_reads_trimmed_payloads() {
    let host = Host::start().await;
    host.get("/repos/octocat/hello/events")
        .body(
            r#"[{"id":"9","type":"PushEvent","actor":{"login":"ana"},"payload":{"ref":"refs/heads/main","head":"9f1","before":"a2c"},"created_at":"2026-12-07T15:00:00Z"},
            {"id":"8","type":"PullRequestEvent","actor":{"login":"bo"},"payload":{"action":"merged","number":42,"pull_request":{"number":42}},"created_at":"2026-12-07T14:00:00Z"},
            {"id":"7","type":"PullRequestEvent","actor":{"login":"cy"},"payload":{"action":"closed","number":41,"pull_request":{"number":41,"title":"Old flow","merged_at":"2026-12-07T13:00:00Z","base":{"ref":"main"}}},"created_at":"2026-12-07T13:00:00Z"},
            {"id":"6","type":"PullRequestEvent","payload":{"action":"closed","number":40,"pull_request":{"number":40,"merged":false}},"created_at":"2026-12-07T12:50:00Z"},
            {"id":"5","type":"PullRequestEvent","payload":{"action":"opened","number":43},"created_at":"2026-12-07T12:00:00Z"},
            {"id":"4","type":"CreateEvent","payload":{"ref":"v2.0.0","ref_type":"tag"},"created_at":"2026-12-07T11:30:00Z"},
            {"id":"3","type":"CreateEvent","payload":{"ref":"feature/x","ref_type":"branch"},"created_at":"2026-12-07T11:20:00Z"},
            {"id":"2","type":"ReleaseEvent","payload":{"action":"published","release":{"tag_name":"v2.0.0","name":"Two"}},"created_at":"2026-12-07T11:31:00Z"},
            {"id":"1","type":"IssueCommentEvent","payload":{"action":"created","issue":{"number":43,"title":"New screen","pull_request":{}}},"created_at":"2026-12-07T11:10:00Z"},
            {"id":"0","type":"WatchEvent","payload":{"action":"started"},"created_at":"2026-12-07T11:00:00Z"},
            {"id":"-1","type":"PushEvent","payload":{"ref":"refs/heads/main"},"created_at":"2026-12-06T08:00:00Z"}]"#,
        )
        .await;
    let since = ms("2026-12-07T10:00:00Z").unwrap();
    let events = host
        .github()
        .repository_activity(&repository(), since)
        .await
        .unwrap();
    let found: Vec<_> = events
        .iter()
        .map(|event| (event.id.as_str(), event.kind, event.number))
        .collect();
    assert_eq!(
        found,
        [
            ("9", CodeActivityKind::Push, None),
            ("8", CodeActivityKind::Merge, Some(42)),
            ("7", CodeActivityKind::Merge, Some(41)),
            ("5", CodeActivityKind::PullRequestOpened, Some(43)),
            ("2", CodeActivityKind::Release, None),
            ("4", CodeActivityKind::Tag, None),
            ("1", CodeActivityKind::Comment, Some(43)),
        ]
    );
    let push = &events[0];
    assert_eq!(push.reference.as_deref(), Some("main"));
    assert_eq!(push.commit_count, None, "not said");
    assert_eq!(
        push.web_url.as_deref(),
        Some("https://example.com/octocat/hello/compare/a2c...9f1")
    );
    assert_eq!(events[1].title, None, "trimmed");
    assert_eq!(
        events[1].web_url.as_deref(),
        Some("https://example.com/octocat/hello/pull/42")
    );
    assert_eq!(events[2].reference.as_deref(), Some("main"));
    assert_eq!(events[4].title.as_deref(), Some("Two"));
}
