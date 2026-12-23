use super::super::test_support::*;
use super::*;

const NONE: &str = "0000000000000000000000000000000000000000";

#[tokio::test]
async fn activity_is_pushes_tags_and_merges() {
    let host = Host::start().await;
    host.get(&at("/pushes"))
        .query("searchCriteria.fromDate", "2026-12-01T00:00:00Z")
        .query("searchCriteria.includeRefUpdates", "true")
        .body(&list(&format!(
            r#"{{"pushId":7,"date":"2026-12-02T10:00:00Z","pushedBy":{{"displayName":"Ana Lima"}},"refUpdates":[
                {{"name":"refs/heads/main","newObjectId":"abc"}},
                {{"name":"refs/tags/v1.0","newObjectId":"def"}},
                {{"name":"refs/heads/gone","newObjectId":"{NONE}"}},
                {{"name":"refs/notes/x","newObjectId":"abc"}}]}},
                {{"pushId":6,"date":"2026-11-02T10:00:00Z","refUpdates":[{{"name":"refs/heads/old","newObjectId":"a"}}]}},
                {{"pushId":5,"refUpdates":[{{"name":"refs/heads/undated","newObjectId":"a"}}]}}"#
        )))
        .await;
    host.get(&at("/pullrequests"))
        .query("searchCriteria.status", "completed")
        .query("searchCriteria.queryTimeRangeType", "closed")
        .query("searchCriteria.minTime", "2026-12-01T00:00:00Z")
        .body(&list(
            r#"{"pullRequestId":12,"title":"Fix login","status":"completed","closedDate":"2026-12-03T10:00:00Z",
                "createdBy":{"displayName":"Ana Lima"},"closedBy":{"displayName":"Bruno"},"targetRefName":"refs/heads/main"},
                {"pullRequestId":13,"title":"No date","status":"completed"},
                {"pullRequestId":14,"title":"Open","status":"active","closedDate":"2026-12-03T10:00:00Z"}"#,
        ))
        .await;
    let since = ms("2026-12-01T00:00:00Z").unwrap();
    let events = host
        .azure()
        .repository_activity(&repository(), since)
        .await
        .unwrap();
    let rows: Vec<_> = events
        .iter()
        .map(|it| (it.id.as_str(), it.kind, it.reference.as_deref().unwrap()))
        .collect();
    assert_eq!(
        rows,
        [
            ("pr.12.completed", CodeActivityKind::Merge, "main"),
            ("push.7.refs/tags/v1.0", CodeActivityKind::Tag, "v1.0"),
            ("push.7.refs/heads/main", CodeActivityKind::Push, "main"),
        ]
    );
    let merge = &events[0];
    assert_eq!(merge.actor.as_deref(), Some("Bruno"));
    assert_eq!(merge.title.as_deref(), Some("Fix login"));
    assert_eq!(merge.number, Some(12));
    let page = "https://dev.azure.com/northwind/Mobile%20App/_git/app";
    assert_eq!(merge.web_url, Some(format!("{page}/pullrequest/12")));
    assert_eq!(events[1].web_url, Some(format!("{page}?version=GTv1.0")));
    assert_eq!(events[2].web_url, Some(format!("{page}?version=GBmain")));
    assert_eq!(events[2].actor.as_deref(), Some("Ana Lima"));
}

#[tokio::test]
async fn activity_needs_both_listings() {
    let host = Host::start().await;
    host.get(&at("/pushes")).body(&list("")).await;
    let result = host.azure().repository_activity(&repository(), 0).await;
    assert_eq!(result, Err(crate::CodeHostError::NotFound));
}
