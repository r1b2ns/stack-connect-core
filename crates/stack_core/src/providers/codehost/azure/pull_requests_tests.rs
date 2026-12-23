use super::super::test_support::*;
use super::*;
use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::model::history::CodeFileChangeKind;
use crate::providers::codehost::model::pull_requests::{
    code_merge_bypass_is_offered, code_pull_request_awaits_review_from, CodeMergeBlock,
    CodeMergeability, CodeReviewLineSide, CodeReviewThreadKind, CodeReviewVerdict,
};

const PAGE: &str = "https://dev.azure.com/northwind/Mobile%20App/_git/app/pullrequest";

/// Pull request `number`, with `more` of its fields.
fn pull(number: i64, more: &str) -> String {
    format!(
        r#"{{"pullRequestId":{number},"title":"Fix {number}","creationDate":"2026-12-0{number}T10:00:00Z",
            "createdBy":{{"id":"{ANA}","displayName":"Ana Lima","uniqueName":"ana@example.com"}},
            "sourceRefName":"refs/heads/feature/login","targetRefName":"refs/heads/main",
            "lastMergeSourceCommit":{{"commitId":"head"}},"lastMergeTargetCommit":{{"commitId":"target"}},
            "repository":{{"id":"repo-1","name":"app","project":{{"id":"{PROJECT_ID}","name":"Mobile App"}}}}{more}}}"#
    )
}

const REVIEWERS: &str = r#","reviewers":[
    {"id":"b","displayName":"Bruno","uniqueName":"bruno@example.com","vote":-5,"isRequired":true},
    {"id":"AAAAAAAA-0000-4000-8000-00000000000A","displayName":"Ana Lima","vote":0},
    {"id":"c","displayName":"Clara","vote":5},
    {"id":"d","displayName":"Davi","vote":0,"hasDeclined":true},
    {"id":"t","displayName":"[Mobile App]\\Reviewers","vote":0,"isContainer":true},
    {"displayName":"no id"}]"#;

async fn has_pull(host: &Host, number: i64, more: &str) {
    host.get(&at(&format!("/pullrequests/{number}")))
        .body(&pull(number, more))
        .await;
}

#[tokio::test]
async fn open_pull_requests_say_who_has_not_voted() {
    let host = Host::start().await;
    host.get(&at("/pullrequests"))
        .query("searchCriteria.status", "active")
        .query("$top", "100")
        .body(&list(&pull(
            2,
            &format!(r#","isDraft":true,"status":"active"{REVIEWERS}"#),
        )))
        .await;
    let azure = host.azure();
    let open = azure.open(&repository()).await.unwrap();
    let first = &open[0];
    assert_eq!(first.title, "Fix 2");
    assert_eq!(first.author.as_deref(), Some("Ana Lima"));
    assert!(first.is_draft);
    assert_eq!(first.source_branch.as_deref(), Some("feature/login"));
    assert_eq!(first.target_branch.as_deref(), Some("main"));
    assert_eq!(first.head_sha.as_deref(), Some("head"));
    assert_eq!(first.web_url, Some(format!("{PAGE}/2")));
    assert_eq!(first.closure, None);
    // Not who declined, nor a team.
    assert_eq!(first.requested_reviewers, [ANA.to_uppercase()]);
    assert!(code_pull_request_awaits_review_from(first.clone(), ana()));

    let counted = azure.open_count(&repository()).await.unwrap();
    assert_eq!((counted.count, counted.is_lower_bound), (1, false));
}

#[tokio::test]
async fn a_full_page_is_a_lower_bound() {
    let host = Host::start().await;
    let pulls = vec![pull(1, ""); 100];
    host.get(&at("/pullrequests"))
        .body(&list(&pulls.join(",")))
        .await;
    let counted = host.azure().open_count(&repository()).await.unwrap();
    assert_eq!((counted.count, counted.is_lower_bound), (100, true));
}

#[tokio::test]
async fn the_closed_ones_were_completed_or_abandoned() {
    let host = Host::start().await;
    for (status, number, closed) in [("completed", 1, "03"), ("abandoned", 2, "04")] {
        host.get(&at("/pullrequests"))
            .query("searchCriteria.status", status)
            .query("$top", "30")
            .body(&list(&pull(
                number,
                &format!(
                    r#","status":"{status}","closedDate":"2026-12-{closed}T10:00:00Z"{REVIEWERS}"#
                ),
            )))
            .await;
    }
    let closed = host.azure().recently_closed(&repository()).await.unwrap();
    let rows: Vec<_> = closed.iter().map(|it| (it.number, it.closure)).collect();
    assert_eq!(
        rows,
        [
            (2, Some(CodePullRequestClosure::Closed)),
            (1, Some(CodePullRequestClosure::Merged)),
        ]
    );
    assert_eq!(closed[0].closed_at_ms, ms("2026-12-04T10:00:00Z"));
    assert!(closed[0].requested_reviewers.is_empty());
}

#[tokio::test]
async fn a_pull_request_in_full_says_what_holds_it_back() {
    let host = Host::start().await;
    has_pull(
        &host,
        2,
        r#","status":"active","description":"Why","mergeStatus":"succeeded",
            "completionOptions":{"deleteSourceBranch":true,"mergeStrategy":"rebaseMerge"}"#,
    )
    .await;
    host.get(&at("/pullrequests/2/iterations"))
        .body(&list(
            r#"{"id":3,"sourceRefCommit":{"commitId":"s3"},"commonRefCommit":{"commitId":"common"}},
                {"id":1,"commonRefCommit":{"commitId":"old"}}"#,
        ))
        .await;
    host.get(&project("/policy/evaluations"))
        .query("api-version", "7.1-preview.1")
        .query(
            "artifactId",
            &format!("vstfs:///CodeReview/CodeReviewId/{PROJECT_ID}/2"),
        )
        .body(&list(
            r#"{"status":"rejected","configuration":{"isEnabled":true,"isBlocking":true,
                "type":{"id":"c6a1889d-b943-4856-b76f-9e46bb6b0df2"}}},
                {"status":"approved","configuration":{"isEnabled":true,"isBlocking":true,
                "type":{"id":"fa4e907d-c16b-4a4c-9dfa-4916e5d171ab"},
                "settings":{"allowSquash":true,"allowRebaseMerge":true}}}"#,
        ))
        .await;
    let detail = host
        .azure()
        .detail(&repository(), 2, Some(&ana()))
        .await
        .unwrap();
    assert_eq!(
        (detail.title.as_str(), detail.body.as_str()),
        ("Fix 2", "Why")
    );
    assert_eq!(detail.state, CodePullRequestState::Open);
    assert_eq!(detail.source_branch, "feature/login");
    assert_eq!(detail.target_branch, "main");
    assert_eq!(detail.head_sha.as_deref(), Some("head"));
    assert_eq!(detail.base_sha.as_deref(), Some("common"));
    assert_eq!(detail.latest_iteration_id, Some(3));
    assert!(detail.is_viewer_author);
    assert_eq!(
        detail.mergeability,
        CodeMergeability::blocked(vec![CodeMergeBlock::UnresolvedThreads])
    );
    assert!(code_merge_bypass_is_offered(
        CodeHostKind::AzureDevOps,
        detail.clone()
    ));
    assert_eq!(
        detail.allowed_merge_methods,
        [CodeMergeMethod::Squash, CodeMergeMethod::RebaseMerge]
    );
    assert_eq!(
        detail.default_merge_method,
        Some(CodeMergeMethod::RebaseMerge)
    );
    assert!(detail.deletes_source_branch_by_default);
    assert_eq!(detail.web_url, Some(format!("{PAGE}/2")));
}

/// The pushes and the policies are extras; the pull request is not.
#[tokio::test]
async fn a_pull_request_is_read_without_its_extras() {
    for (more, state) in [
        (
            r#","status":"active","isDraft":true"#,
            CodePullRequestState::Draft,
        ),
        (r#","status":"completed""#, CodePullRequestState::Merged),
        (r#","status":"abandoned""#, CodePullRequestState::Closed),
    ] {
        let host = Host::start().await;
        has_pull(&host, 2, more).await;
        let azure = host.azure();
        let detail = azure.detail(&repository(), 2, None).await.unwrap();
        assert_eq!(detail.state, state);
        assert_eq!(detail.base_sha.as_deref(), Some("target"));
        assert_eq!(detail.latest_iteration_id, None);
        assert!(!detail.is_viewer_author);
        assert_eq!(detail.allowed_merge_methods.len(), 4);
        assert_eq!(detail.default_merge_method, Some(CodeMergeMethod::Merge));
        assert_eq!(
            azure.detail(&repository(), 3, None).await,
            Err(CodeHostError::NotFound)
        );
    }
}

#[tokio::test]
async fn the_files_are_of_the_whole_pull_request() {
    let host = Host::start().await;
    host.get(&at("/pullrequests/12/iterations/3/changes"))
        .query("$compareTo", "0")
        .query("$skip", "100")
        .query("$top", "100")
        .body(
            r#"{"changeEntries":[
                {"changeTrackingId":7,"changeType":"edit","item":{"path":"/src/a.kt","objectId":"n","originalObjectId":"o"}},
                {"changeTrackingId":8,"changeType":"rename","originalPath":"/old.kt","item":{"path":"/new.kt"}},
                {"changeType":"add","item":{"path":"/src","isFolder":true}}],
                "nextSkip":200,"nextTop":100}"#,
        )
        .await;
    host.get(&at("/pullrequests/12/iterations/3/changes"))
        .body(r#"{"changeEntries":[],"nextSkip":0,"nextTop":0}"#)
        .await;
    let azure = host.azure();
    let page = azure
        .changed_files(&repository(), &pull_request(), Some("100"))
        .await
        .unwrap();
    assert_eq!(page.next_cursor.as_deref(), Some("200"));
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].path, "src/a.kt");
    assert_eq!(page.items[0].change_tracking_id, Some(7));
    assert_eq!(page.items[1].kind, CodeFileChangeKind::Renamed);
    assert_eq!(page.items[1].previous_path.as_deref(), Some("old.kt"));
    let first = azure
        .changed_files(&repository(), &pull_request(), None)
        .await
        .unwrap();
    assert_eq!(first.next_cursor, None);
}

#[tokio::test]
async fn the_last_push_is_looked_for_when_it_is_not_known() {
    let unknown = CodePullRequestDetail {
        latest_iteration_id: None,
        ..pull_request()
    };
    let host = Host::start().await;
    host.get(&at("/pullrequests/12/iterations"))
        .body(&list(r#"{"id":4},{"id":5}"#))
        .await;
    host.get(&at("/pullrequests/12/iterations/5/changes"))
        .body(r#"{"changeEntries":[{"item":{"path":"/a"}}]}"#)
        .await;
    let page = host
        .azure()
        .changed_files(&repository(), &unknown, None)
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);

    let host = Host::start().await;
    host.get(&at("/pullrequests/12/iterations"))
        .body(&list(""))
        .await;
    let page = host
        .azure()
        .changed_files(&repository(), &unknown, None)
        .await
        .unwrap();
    assert!(page.items.is_empty() && page.next_cursor.is_none());
}

#[tokio::test]
async fn a_file_is_compared_from_the_common_commit() {
    let host = Host::start().await;
    let version = "versionDescriptor.version";
    host.get(&at("/items"))
        .query(version, "head")
        .body("a\nb\n")
        .await;
    host.get(&at("/items"))
        .query(version, "base")
        .body("a\n")
        .await;
    let file = CodeFileChange {
        path: "src/a.kt".into(),
        previous_path: None,
        kind: CodeFileChangeKind::Modified,
        additions: None,
        deletions: None,
        patch: None,
        is_binary: false,
        is_too_large: false,
        object_id: None,
        previous_object_id: None,
        change_tracking_id: None,
    };
    let azure = host.azure();
    let diff = azure
        .file_diff(&repository(), &pull_request(), &file)
        .await
        .unwrap();
    assert_eq!((diff.additions, diff.deletions), (1, 0));
    let empty = CodePullRequestDetail {
        head_sha: None,
        ..pull_request()
    };
    assert!(matches!(
        azure.file_diff(&repository(), &empty, &file).await,
        Err(CodeHostError::InvalidArgument { .. })
    ));
}

#[tokio::test]
async fn the_viewer_is_the_first_reviewer() {
    let host = Host::start().await;
    has_pull(&host, 12, REVIEWERS).await;
    host.signs_in_ana().await;
    // Whose token it is, asked of the host.
    let reviewers = host
        .azure()
        .reviewers(&repository(), &pull_request(), None)
        .await
        .unwrap();
    let rows: Vec<_> = reviewers
        .iter()
        .map(|it| (it.display_name.as_deref().unwrap(), it.verdict))
        .collect();
    assert_eq!(
        rows,
        [
            ("Ana Lima", CodeReviewVerdict::Pending),
            ("Bruno", CodeReviewVerdict::WaitingForAuthor),
            ("Clara", CodeReviewVerdict::ApprovedWithSuggestions),
            ("[Mobile App]\\Reviewers", CodeReviewVerdict::Pending),
        ]
    );
    assert!(reviewers[0].is_viewer && !reviewers[1].is_viewer);
    assert!(reviewers[1].is_required && !reviewers[2].is_required);
    assert!(reviewers[3].is_team && !reviewers[0].is_team);
    assert_eq!(reviewers[1].login.as_deref(), Some("bruno@example.com"));
}

const THREADS: &str = r#"
    {"id":2,"status":"active","threadContext":{"filePath":"/src/a.kt","rightFileStart":{"line":8,"offset":1}},
     "comments":[{"id":2,"content":"Agreed","publishedDate":"2026-12-03T10:00:00Z","commentType":"text","author":{"displayName":"Bruno","id":"b"}},
        {"id":1,"content":"Why?","publishedDate":"2026-12-02T10:00:00Z","commentType":"text","author":{"displayName":"Ana Lima","id":"AAAAAAAA-0000-4000-8000-00000000000A"}},
        {"id":3,"content":"gone","isDeleted":true},{"id":4,"content":"voted","commentType":"system"}]},
    {"id":1,"status":"fixed","comments":[{"id":1,"content":"Hello","publishedDate":"2026-12-01T10:00:00Z"}]},
    {"id":3,"threadContext":{"filePath":"/src/b.kt","leftFileStart":{"line":4}},
     "comments":[{"id":1,"content":"Removed?","publishedDate":"2026-12-04T10:00:00Z"}]},
    {"id":4,"properties":{"CodeReviewThreadType":{"$value":"VoteUpdate"}},"comments":[{"id":1,"content":"Ana voted 10"}]},
    {"id":5,"isDeleted":true,"comments":[{"id":1,"content":"x"}]},
    {"id":6,"comments":[{"id":1,"isDeleted":true}]}"#;

#[tokio::test]
async fn the_conversation_is_what_people_wrote() {
    let host = Host::start().await;
    host.get(&at("/pullrequests/12/threads"))
        .body(&list(THREADS))
        .await;
    let threads = host
        .azure()
        .conversation(&repository(), &pull_request(), Some(&ana()))
        .await
        .unwrap();
    let rows: Vec<_> = threads
        .iter()
        .map(|it| (it.id.as_str(), it.kind, it.is_resolved))
        .collect();
    assert_eq!(
        rows,
        [
            ("1", CodeReviewThreadKind::General, Some(true)),
            ("2", CodeReviewThreadKind::Line, Some(false)),
            ("3", CodeReviewThreadKind::Line, None),
        ]
    );
    assert!(threads.iter().all(|thread| thread.can_reply));
    let line = &threads[1];
    let position = line.position.as_ref().unwrap();
    assert_eq!(
        (position.path.as_str(), position.new_line, position.side),
        ("src/a.kt", Some(8), CodeReviewLineSide::New)
    );
    let comments: Vec<_> = line
        .comments
        .iter()
        .map(|it| (it.id.as_str(), it.body.as_str(), it.is_viewer))
        .collect();
    assert_eq!(comments, [("2.1", "Why?", true), ("2.2", "Agreed", false)]);
    let old = threads[2].position.as_ref().unwrap();
    assert_eq!((old.old_line, old.side), (Some(4), CodeReviewLineSide::Old));
}

#[tokio::test]
async fn the_checks_are_the_builds_of_the_merge() {
    let host = Host::start().await;
    host.get(&project("/build/builds"))
        .query("branchName", "refs/pull/12/merge")
        .body(&list(
            r#"{"id":2,"definition":{"id":5,"name":"CI"},"queueTime":"2026-12-02T10:00:00Z"},
                {"id":1,"definition":{"id":5,"name":"CI"},"queueTime":"2026-12-01T10:00:00Z"},
                {"id":3,"definition":{"id":6,"name":"Lint"},"queueTime":"2026-12-01T10:00:00Z"}"#,
        ))
        .await;
    let checks = host
        .azure()
        .checks(&repository(), &pull_request())
        .await
        .unwrap();
    let mut ids: Vec<_> = checks.iter().map(|run| run.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["2", "3"]);
}

fn listed(number: i64, date: &str) -> CodePullRequest {
    CodePullRequest {
        number,
        title: String::new(),
        author: None,
        created_at_ms: ms(date),
        web_url: Some(format!("{PAGE}/{number}")),
        is_draft: false,
        source_branch: None,
        target_branch: None,
        requested_reviewers: vec![],
        head_sha: None,
        closure: None,
        closed_at_ms: None,
    }
}

#[tokio::test]
async fn one_listing_sums_the_reviews_up() {
    let host = Host::start().await;
    host.get(&at("/pullrequests"))
        .body(&list(&format!(
            "{},{}",
            pull(1, &format!(r#","mergeStatus":"conflicts"{REVIEWERS}"#)),
            pull(2, "")
        )))
        .await;
    let azure = host.azure();
    let wanted = [listed(1, "2026-12-01T10:00:00Z")];
    let summaries = azure
        .review_summaries(&repository(), &wanted, Some(&ana()))
        .await
        .unwrap();
    assert_eq!(
        summaries,
        [CodeReviewSummary {
            pull_request_number: 1,
            approvals: 1,
            changes_requested: true,
            awaits_viewer: true,
            has_conflicts: Some(true),
        }]
    );
    let calls = host.all_requests().await.len();
    assert_eq!(
        azure.review_summaries(&repository(), &[], None).await,
        Ok(vec![])
    );
    assert_eq!(host.all_requests().await.len(), calls);
}

#[tokio::test]
async fn a_sync_reads_the_comments_of_the_newest() {
    let host = Host::start().await;
    host.get(&at("/pullrequests/12/threads"))
        .body(&list(THREADS))
        .await;
    let mut pulls: Vec<_> = (1..=10)
        .map(|number| listed(number, "2026-11-01T10:00:00Z"))
        .collect();
    pulls.push(listed(12, "2026-12-01T10:00:00Z"));
    let azure = host.azure();
    let since = ms("2026-12-03T00:00:00Z").unwrap();
    // The others answer 404: they cost nothing.
    let comments = azure
        .comments_since(&repository(), since, &pulls)
        .await
        .unwrap();
    let rows: Vec<_> = comments
        .iter()
        .map(|it| (it.id.as_str(), it.body.as_str(), it.line))
        .collect();
    assert_eq!(
        rows,
        [
            ("thread.12.3.1", "Removed?", Some(4)),
            ("thread.12.2.2", "Agreed", Some(8)),
        ]
    );
    assert_eq!(comments[1].file_path.as_deref(), Some("src/a.kt"));
    assert_eq!(comments[1].author.as_deref(), Some("Bruno"));
    assert_eq!(
        comments[1].web_url,
        Some(format!("{PAGE}/12?discussionId=2"))
    );
    assert_eq!(host.all_requests().await.len(), COMMENT_LOOKUPS);
}

#[tokio::test]
async fn a_token_refused_midway_ends_a_sync() {
    let host = Host::start().await;
    host.get(&at("/pullrequests/12/threads"))
        .status(401)
        .body("")
        .await;
    let result = host
        .azure()
        .comments_since(&repository(), 0, &[listed(12, "2026-12-01T10:00:00Z")])
        .await;
    assert_eq!(result, Err(CodeHostError::InvalidToken));
}
