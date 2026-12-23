use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use super::*;
use crate::providers::codehost::areas::feed::FeedApi;
use crate::providers::codehost::error::CodeHostError;
use crate::providers::codehost::github::test_support::{body, ms, query, Host};

const NOTIFICATIONS: &str = "/notifications";
const THREADS: &str = r#"[
    {"id":"1","unread":true,"reason":"review_requested","updated_at":"2026-12-10T10:00:00Z",
     "subject":{"title":"Bump","url":"https://api.github.com/repos/octocat/hello/pulls/42","type":"PullRequest"},
     "repository":{"full_name":"octocat/hello","html_url":"https://github.com/octocat/hello"}},
    {"id":"2","unread":true,"reason":"ci_activity","subject":{"title":"CI workflow run failed for main branch","type":"CheckSuite"},
     "repository":{"full_name":"octocat/hello"}},
    {"id":"3","unread":false,"reason":"mention","subject":{"title":"Question","url":"https://api.github.com/repos/octocat/hello/issues/7",
     "latest_comment_url":"https://api.github.com/repos/octocat/hello/issues/comments/555","type":"Issue"},"repository":{"full_name":"octocat/hello"}},
    {"id":"4","unread":true,"reason":"subscribed","subject":{"title":"2.3.1","url":"https://api.github.com/repos/org/lib/releases/99","type":"Release"},
     "repository":{"full_name":"org/lib"}},
    {"id":"5","unread":true,"reason":"ci_activity","subject":{"title":"CI workflow run succeeded","type":"CheckSuite"},"repository":{"full_name":"octocat/hello"}},
    {"id":"6","reason":"brand_new","subject":{"title":"?","type":"Something"},"repository":{"full_name":"octocat/hello"}},
    {"id":7}]"#;

async fn inbox(github: &GitHub) -> Vec<CodeInboxItem> {
    github.inbox(CodeInboxFilter::All, None, &[]).await.unwrap()
}

#[tokio::test]
async fn each_notification_has_its_reason_and_target() {
    let host = Host::start().await;
    host.get(NOTIFICATIONS).body(THREADS).await;
    let items = inbox(&host.github()).await;
    let reasons: Vec<_> = items.iter().map(|item| item.reason).collect();
    assert_eq!(
        reasons,
        [
            CodeInboxReason::ReviewRequested,
            CodeInboxReason::CiFailed,
            CodeInboxReason::Mention,
            CodeInboxReason::Watching,
            // CI that passed is no failure.
            CodeInboxReason::Watching,
            CodeInboxReason::Other,
        ]
    );
    let review = &items[0];
    assert_eq!(
        review.target,
        CodeFeedTarget::PullRequest {
            number: 42,
            comment_id: None,
            opens_review: true
        }
    );
    assert_eq!(
        review.web_url.as_deref(),
        Some("https://github.com/octocat/hello/pull/42")
    );
    assert_eq!(review.updated_at_ms, ms("2026-12-10T10:00:00Z"));
    assert!(review.is_participating && review.is_unread && review.can_mark_read);
    assert_eq!(items[1].subject_kind, CodeInboxSubjectKind::Run);
    assert_eq!(
        items[2].target,
        CodeFeedTarget::Issue {
            number: 7,
            comment_id: Some("555".into())
        }
    );
    assert!(!items[2].is_unread);
    assert_eq!(
        items[3].target,
        CodeFeedTarget::Release {
            tag: None,
            release_id: Some("99".into())
        }
    );
}

#[tokio::test]
async fn each_filter_asks_its_own_question() {
    let host = Host::start().await;
    host.get(NOTIFICATIONS).body("[]").await;
    let github = host.github();
    for filter in [
        CodeInboxFilter::Unread,
        CodeInboxFilter::Participating,
        CodeInboxFilter::All,
    ] {
        github.inbox(filter, None, &[]).await.unwrap();
    }
    let asked: Vec<_> = host
        .requests(NOTIFICATIONS)
        .await
        .iter()
        .map(|request| (query(request, "all"), query(request, "participating")))
        .collect();
    let yes = || Some("true".to_string());
    assert_eq!(
        asked,
        [(Some("false".into()), None), (yes(), yes()), (yes(), None)]
    );
}

/// GitHub's notifications take a classic token.
#[tokio::test]
async fn a_fine_grained_token_has_no_inbox() {
    let host = Host::start().await;
    host.get(NOTIFICATIONS)
        .status(403)
        .body(r#"{"message":"Resource not accessible by personal access token"}"#)
        .await;
    let result = host.github().inbox(CodeInboxFilter::All, None, &[]).await;
    assert_eq!(result, Err(CodeHostError::MissingScope));
}

#[tokio::test]
async fn a_write_forgets_what_was_polled() {
    let host = Host::start().await;
    host.get(NOTIFICATIONS)
        .header("x-poll-interval", "60")
        .header("etag", "\"a\"")
        .body(THREADS)
        .await;
    host.patch("/notifications/threads/1")
        .status(205)
        .mount()
        .await;
    host.put("/notifications/threads/1/subscription")
        .body("{}")
        .await;
    host.put(NOTIFICATIONS).status(202).body("{}").await;
    let mut github = host.github();
    let now = Arc::new(AtomicI64::new(1_800_000_000_000));
    let clock = now.clone();
    github
        .http
        .set_clock(Arc::new(move || clock.load(Ordering::Relaxed)));
    let reads = || async {
        let requests = host.requests(NOTIFICATIONS).await;
        requests
            .iter()
            .filter(|request| request.method.as_str() == "GET")
            .count()
    };
    let items = inbox(&github).await;
    inbox(&github).await;
    assert_eq!(reads().await, 1);

    github.mark_read(&items[0]).await.unwrap();
    inbox(&github).await;
    assert_eq!(reads().await, 2);
    let last = host.requests(NOTIFICATIONS).await.pop().unwrap();
    assert!(last.headers.get("if-none-match").is_none());

    github.mute(&items[0]).await.unwrap();
    inbox(&github).await;
    assert_eq!(reads().await, 3);
    let mute = &host.requests("/notifications/threads/1/subscription").await[0];
    assert_eq!(body(mute), json!({ "ignored": true }));

    github.mark_all_read().await.unwrap();
    let all_read = host.requests(NOTIFICATIONS).await.pop().unwrap();
    assert_eq!(
        body(&all_read),
        json!({ "read": true, "last_read_at": "2027-01-15T08:00:00Z" })
    );
    inbox(&github).await;
    assert_eq!(reads().await, 4);
}

#[tokio::test]
async fn a_refused_write_is_a_missing_permission() {
    let host = Host::start().await;
    host.get(NOTIFICATIONS).body(THREADS).await;
    host.patch("/notifications/threads/1")
        .status(403)
        .body("{}")
        .await;
    let github = host.github();
    let items = inbox(&github).await;
    let refused = github.mark_read(&items[0]).await;
    assert_eq!(refused, Err(CodeHostError::MissingScope));
}
