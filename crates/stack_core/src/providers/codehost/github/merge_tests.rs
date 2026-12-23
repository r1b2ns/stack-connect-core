use super::*;
use crate::providers::codehost::areas::pull_requests::PullRequestsApi;
use crate::providers::codehost::github::test_support::{body, repository, user, Host};
use crate::providers::codehost::model::pull_requests::{
    CodeMergeBlock, CodeMergeability, CodePullRequestState,
};

const MERGE: &str = "/repos/octocat/hello/pulls/128/merge";
const ASYNC: &str = "/repos/octocat/hello/pulls/128/merge-async";
const BRANCH: &str = "/repos/octocat/hello/git/refs/heads/feature/tags";
const RULESETS: &str = "/repos/octocat/hello/rulesets";

fn detail() -> CodePullRequestDetail {
    CodePullRequestDetail {
        number: 128,
        title: "Tags".into(),
        body: String::new(),
        author: Some("ana".into()),
        author_display_name: None,
        state: CodePullRequestState::Open,
        source_branch: "feature/tags".into(),
        target_branch: "main".into(),
        head_sha: Some("head".into()),
        base_sha: None,
        start_sha: None,
        latest_iteration_id: None,
        created_at_ms: None,
        web_url: None,
        is_viewer_author: false,
        mergeability: CodeMergeability::blocked(vec![CodeMergeBlock::ChecksPending]),
        allowed_merge_methods: vec![CodeMergeMethod::Squash],
        default_merge_method: None,
        deletes_source_branch_by_default: false,
        changed_files_count: None,
        additions: None,
        deletions: None,
        is_from_fork: false,
        viewer_can_bypass_rules: true,
    }
}

fn options(method: CodeMergeMethod) -> CodeMergeOptions {
    CodeMergeOptions {
        method,
        title: Some("Tags (#128)".into()),
        commit_message: Some("Body".into()),
        delete_source_branch: false,
        expected_head_sha: Some("head".into()),
        bypass_rules: false,
        bypass_reason: None,
    }
}

fn bypass() -> CodeMergeOptions {
    CodeMergeOptions {
        bypass_rules: true,
        ..options(CodeMergeMethod::Squash)
    }
}

async fn merge(host: &Host, options: &CodeMergeOptions) -> Result<()> {
    host.github().merge(&repository(), &detail(), options).await
}

#[tokio::test]
async fn a_merge_sends_the_method_and_the_head_then_deletes_the_branch() {
    let host = Host::start().await;
    host.put(MERGE).body(r#"{"merged":true}"#).await;
    host.delete(BRANCH).status(204).mount().await;
    let options = CodeMergeOptions {
        delete_source_branch: true,
        ..options(CodeMergeMethod::Squash)
    };
    merge(&host, &options).await.unwrap();
    assert_eq!(
        host.calls().await,
        [format!("PUT {MERGE}"), format!("DELETE {BRANCH}")]
    );
    assert_eq!(
        body(&host.requests(MERGE).await[0]),
        json!({ "merge_method": "squash", "sha": "head", "commit_title": "Tags (#128)", "commit_message": "Body" })
    );
}

#[tokio::test]
async fn a_rebase_writes_no_message() {
    let host = Host::start().await;
    host.put(MERGE).body("{}").await;
    let options = CodeMergeOptions {
        expected_head_sha: None,
        ..options(CodeMergeMethod::Rebase)
    };
    merge(&host, &options).await.unwrap();
    assert_eq!(
        body(&host.requests(MERGE).await[0]),
        json!({ "merge_method": "rebase" })
    );
}

#[tokio::test]
async fn the_branch_is_left_to_the_repository_and_to_a_fork() {
    let options = CodeMergeOptions {
        delete_source_branch: true,
        ..options(CodeMergeMethod::Squash)
    };
    let automatic = CodePullRequestDetail {
        deletes_source_branch_by_default: true,
        ..detail()
    };
    let fork = CodePullRequestDetail {
        is_from_fork: true,
        ..detail()
    };
    for pull in [automatic, fork] {
        let host = Host::start().await;
        host.put(MERGE).body("{}").await;
        let github = host.github();
        github.merge(&repository(), &pull, &options).await.unwrap();
        assert_eq!(host.calls().await.len(), 1);
    }
}

#[tokio::test]
async fn a_branch_that_stays_does_not_undo_the_merge() {
    let host = Host::start().await;
    host.put(MERGE).body("{}").await;
    host.delete(BRANCH).status(403).body("{}").await;
    let options = CodeMergeOptions {
        delete_source_branch: true,
        ..options(CodeMergeMethod::Squash)
    };
    assert_eq!(merge(&host, &options).await, Ok(()));
}

#[tokio::test]
async fn a_refused_merge_says_why() {
    let not_mergeable = "Pull Request is not mergeable";
    for (status, message, expected) in [
        (409, "Head branch was modified.", CodeHostError::HeadChanged),
        (
            405,
            not_mergeable,
            CodeHostError::Rejected {
                host_message: Some(not_mergeable.into()),
            },
        ),
        (
            403,
            "Resource not accessible by personal access token",
            CodeHostError::MissingScope,
        ),
    ] {
        let host = Host::start().await;
        host.put(MERGE)
            .status(status)
            .body(&json!({ "message": message }).to_string())
            .await;
        let result = merge(&host, &options(CodeMergeMethod::Squash)).await;
        assert_eq!(result, Err(expected), "{status}");
    }
}

// MARK: - Bypassing the rules

#[tokio::test]
async fn a_bypass_is_followed_until_it_merges() {
    let host = Host::start().await;
    host.put(ASYNC)
        .status(202)
        .body(r#"{"uuid":"m-1","status":"pending"}"#)
        .await;
    host.get(&format!("{ASYNC}/m-1"))
        .body(r#"{"status":"merged"}"#)
        .await;
    merge(&host, &bypass()).await.unwrap();
    assert_eq!(
        body(&host.requests(ASYNC).await[0]),
        json!({
            "merge_method": "squash", "sha": "head",
            "commit_title": "Tags (#128)", "commit_message": "Body",
            "merge_action": "direct_merge", "bypass_rules": true,
        })
    );
    assert!(host.requests(MERGE).await.is_empty());
}

#[tokio::test]
async fn every_end_of_an_asynchronous_merge() {
    let failed = CodeHostError::Rejected {
        host_message: Some("A required check failed".into()),
    };
    for (status, first, followed, expected) in [
        (200, r#"{"status":"merged"}"#, "", Ok(())),
        (
            202,
            r#"{"id":7,"status":"pending"}"#,
            r#"{"status":"failed","message":"A required check failed"}"#,
            Err(failed),
        ),
        (
            202,
            r#"{"id":7}"#,
            r#"{"status":"enqueued"}"#,
            Err(CodeHostError::MergeQueued),
        ),
        // One was already on its way: it is followed.
        (
            409,
            r#"{"id":7,"message":"Merge already pending"}"#,
            r#"{"status":"merged"}"#,
            Ok(()),
        ),
        // Still pending when the core stops looking.
        (
            202,
            r#"{"id":7}"#,
            r#"{"status":"pending"}"#,
            Err(CodeHostError::MergeStillProcessing),
        ),
        // Taken, without a way to follow it.
        (202, "", "", Err(CodeHostError::MergeStillProcessing)),
    ] {
        let host = Host::start().await;
        host.put(ASYNC).status(status).body(first).await;
        host.get(&format!("{ASYNC}/7")).body(followed).await;
        assert_eq!(merge(&host, &bypass()).await, expected, "{first}");
    }
}

#[tokio::test]
async fn a_server_without_the_bypass_merges_nothing() {
    let host = Host::start().await;
    host.put(MERGE).body("{}").await;
    let result = merge(&host, &bypass()).await;
    assert_eq!(result, Err(CodeHostError::BypassUnsupported));
    assert_eq!(host.calls().await, [format!("PUT {ASYNC}")]);
}

#[tokio::test]
async fn a_refused_bypass_says_why() {
    let rule = "Repository rule violations found";
    let rejected = CodeHostError::Rejected {
        host_message: Some(rule.into()),
    };
    for (status, expected) in [
        (403, CodeHostError::MissingScope),
        (405, rejected.clone()),
        (409, rejected.clone()),
        (422, rejected),
        (500, CodeHostError::Server { status: 500 }),
    ] {
        let host = Host::start().await;
        host.put(ASYNC)
            .status(status)
            .body(&json!({ "message": rule }).to_string())
            .await;
        assert_eq!(merge(&host, &bypass()).await, Err(expected), "{status}");
    }
}

#[tokio::test]
async fn a_hiccup_while_following_is_looked_at_again_but_a_lost_token_is_not() {
    for (status, calls, expected) in [
        (502, 3, CodeHostError::MergeStillProcessing),
        (401, 1, CodeHostError::InvalidToken),
    ] {
        let host = Host::start().await;
        host.put(ASYNC).status(202).body(r#"{"id":7}"#).await;
        let follow = format!("{ASYNC}/7");
        host.get(&follow).status(status).body("{}").await;
        assert_eq!(merge(&host, &bypass()).await, Err(expected));
        assert_eq!(host.requests(&follow).await.len(), calls);
    }
}

// MARK: - May the viewer bypass

fn as_admin(can: bool) -> String {
    json!({ "data": { "repository": { "pullRequest": { "viewerCanMergeAsAdmin": can } } } })
        .to_string()
}

#[tokio::test]
async fn an_admin_may_bypass() {
    let host = Host::start().await;
    host.post("/graphql").body(&as_admin(true)).await;
    let github = host.github();
    assert!(github.viewer_can_bypass_rules(&repository(), 128).await);
    let sent = body(&host.requests("/graphql").await[0]);
    assert_eq!(
        sent["variables"],
        json!({ "owner": "octocat", "name": "hello", "number": 128 })
    );
}

#[tokio::test]
async fn a_ruleset_says_who_may_bypass_it() {
    for (ruleset, expected) in [
        (
            json!({ "enforcement": "active", "current_user_can_bypass": "always" }),
            true,
        ),
        (
            json!({ "enforcement": "active", "target": "branch", "current_user_can_bypass": "pull_requests_only" }),
            true,
        ),
        (
            json!({ "enforcement": "active", "current_user_can_bypass": "exempt" }),
            true,
        ),
        (
            json!({ "enforcement": "active", "current_user_can_bypass": "never" }),
            false,
        ),
        (
            json!({ "enforcement": "evaluate", "current_user_can_bypass": "always" }),
            false,
        ),
        (
            json!({ "enforcement": "active", "target": "tag", "current_user_can_bypass": "always" }),
            false,
        ),
    ] {
        let host = Host::start().await;
        host.post("/graphql").body(&as_admin(false)).await;
        host.get(RULESETS).body(&json!([ruleset]).to_string()).await;
        let can = host
            .github()
            .viewer_can_bypass_rules(&repository(), 128)
            .await;
        assert_eq!(can, expected, "{ruleset}");
    }
}

#[tokio::test]
async fn an_enterprise_server_has_its_own_graphql_address() {
    let host = Host::start().await;
    host.get("/api/v3/repos/octocat/hello/pulls/128")
        .body(r#"{"number":128,"title":"t","state":"open","mergeable":true,"mergeable_state":"blocked"}"#)
        .await;
    host.post("/api/graphql").body(&as_admin(true)).await;
    let viewer = user("me");
    let detail = host
        .github_at("/api/v3")
        .detail(&repository(), 128, Some(&viewer))
        .await
        .unwrap();
    assert!(detail.viewer_can_bypass_rules);
}

#[tokio::test]
async fn what_cannot_be_read_is_a_no() {
    let host = Host::start().await;
    host.post("/graphql")
        .body(r#"{"errors":[{"message":"nope"}]}"#)
        .await;
    host.get(RULESETS).status(500).body("{}").await;
    let github = host.github();
    assert!(!github.viewer_can_bypass_rules(&repository(), 128).await);
}
