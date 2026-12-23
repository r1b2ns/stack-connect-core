use super::*;
use crate::providers::codehost::github::test_support::{body, repository, Host};

const REPOSITORY: &str = "/repos/octocat/hello";
const ALERTS: &str = "/repos/octocat/hello/vulnerability-alerts";
const RULESETS: &str = "/repos/octocat/hello/rulesets";
const PROTECTION: &str = "/repos/octocat/hello/branches/main/protection";
const PLAN: &str =
    r#"{"message":"Upgrade to GitHub Pro or make this repository public to enable this feature."}"#;
const SCOPE: &str = r#"{"message":"Resource not accessible by personal access token"}"#;

/// A private repository of an organization.
fn wire(admin: bool) -> String {
    json!({
        "name": "hello", "description": null, "homepage": "https://hello.example.com",
        "topics": ["ios", "swift"], "default_branch": "main", "private": true, "visibility": "private",
        "archived": false, "has_issues": true, "has_projects": false, "has_wiki": true,
        "allow_merge_commit": false, "allow_squash_merge": true, "allow_rebase_merge": true,
        "allow_forking": true, "squash_merge_commit_title": "PR_TITLE",
        "owner": { "type": "Organization" },
        "permissions": { "admin": admin, "maintain": true, "push": true },
        "security_and_analysis": {
            "secret_scanning": { "status": "enabled" },
            "secret_scanning_push_protection": { "status": "disabled" },
        },
    })
    .to_string()
}

fn github_settings(settings: &CodeRepositorySettings) -> &GitHubSettings {
    let CodeHostSettings::GitHub { settings } = &settings.host_settings else {
        panic!("another host's settings");
    };
    settings
}

fn flag(settings: &CodeRepositorySettings, flag: CodeSettingFlag) -> Option<bool> {
    settings
        .flags
        .iter()
        .find(|value| value.flag == flag)
        .map(|value| value.is_on)
}

#[tokio::test]
async fn an_admin_reads_every_setting() {
    let host = Host::start().await;
    host.get(REPOSITORY).body(&wire(true)).await;
    host.get(ALERTS).status(204).mount().await;
    host.get(RULESETS)
        .body(r#"[{"enforcement":"active"},{"enforcement":"disabled"},{"enforcement":"active"}]"#)
        .await;
    host.get(PROTECTION)
        .body(
            r#"{"required_pull_request_reviews":{"required_approving_review_count":2,"dismiss_stale_reviews":true},
            "required_status_checks":{"strict":true,"contexts":["build"]},"enforce_admins":{"enabled":false},
            "required_linear_history":{"enabled":true},
            "restrictions":{"users":[{"login":"octocat"}],"teams":[{"slug":"ios"}],"apps":[]}}"#,
        )
        .await;
    let settings = host.github().settings(&repository()).await.unwrap();
    assert_eq!(settings.access, CodeSettingsAccess::CanEdit);
    assert_eq!(settings.role_name.as_deref(), Some("Admin"));
    assert_eq!(settings.description.as_deref(), Some(""));
    assert_eq!(settings.visibility, Some(CodeRepositoryVisibility::Private));
    for (name, expected) in [
        (CodeSettingFlag::Issues, Some(true)),
        (CodeSettingFlag::Projects, Some(false)),
        (CodeSettingFlag::Forking, Some(true)),
        (CodeSettingFlag::DependabotAlerts, Some(true)),
        (CodeSettingFlag::SecretScanning, Some(true)),
        (CodeSettingFlag::PushProtection, Some(false)),
        // Not in the answer: not shown.
        (CodeSettingFlag::Discussions, None),
    ] {
        assert_eq!(flag(&settings, name), expected, "{name:?}");
    }
    let github = github_settings(&settings);
    assert!(!github.merge.allow_merge_commit);
    assert_eq!(
        github.merge.squash_title,
        GitHubSquashTitle::PullRequestTitle
    );
    assert_eq!(github.active_rulesets, Some(2));
    let protection = github.default_branch_protection.as_ref().unwrap();
    assert_eq!(protection.required_approvals, 2);
    assert!(protection.require_status_checks && protection.require_up_to_date);
    assert!(protection.require_linear_history && !protection.enforce_admins);
    assert_eq!(protection.status_checks, ["build"]);
    assert_eq!(protection.restrictions.as_ref().unwrap().teams, ["ios"]);
}

#[tokio::test]
async fn someone_else_reads_nothing_more() {
    let host = Host::start().await;
    host.get(REPOSITORY).body(&wire(false)).await;
    let settings = host.github().settings(&repository()).await.unwrap();
    assert_eq!(settings.access, CodeSettingsAccess::NotAdmin);
    assert_eq!(settings.role_name.as_deref(), Some("Maintain"));
    assert_eq!(host.calls().await.len(), 1);
}

#[tokio::test]
async fn a_limit_of_the_plan_only_marks_the_protection() {
    let host = Host::start().await;
    host.get(REPOSITORY)
        .header("x-oauth-scopes", "repo, admin:repo_hook")
        .body(&wire(true))
        .await;
    host.get(ALERTS).status(204).mount().await;
    host.get(RULESETS).status(403).body(PLAN).await;
    host.get(PROTECTION).status(403).body(PLAN).await;
    let settings = host.github().settings(&repository()).await.unwrap();
    assert_eq!(settings.access, CodeSettingsAccess::CanEdit);
    assert_eq!(
        flag(&settings, CodeSettingFlag::DependabotAlerts),
        Some(true)
    );
    let github = github_settings(&settings);
    assert!(github.protection_needs_paid_plan);
    assert_eq!(github.active_rulesets, None);
    assert_eq!(github.default_branch_protection, None);
}

#[tokio::test]
async fn a_classic_token_without_repo_only_reads() {
    let host = Host::start().await;
    host.get(REPOSITORY)
        .header("x-oauth-scopes", "read:org, public_repo")
        .body(&wire(true))
        .await;
    let settings = host.github().settings(&repository()).await.unwrap();
    assert_eq!(settings.access, CodeSettingsAccess::ReadOnlyToken);
    // 404 is how GitHub says off.
    assert_eq!(
        flag(&settings, CodeSettingFlag::DependabotAlerts),
        Some(false)
    );
}

fn set(flag: CodeSettingFlag, is_on: bool) -> CodeSettingChange {
    CodeSettingChange::Flag { flag, is_on }
}

#[tokio::test]
async fn a_change_is_one_patch_and_its_answer_is_checked() {
    let host = Host::start().await;
    host.patch(REPOSITORY).body(&wire(true)).await;
    let github = host.github();
    let wiki = |is_on| set(CodeSettingFlag::Wiki, is_on);
    github
        .apply_setting(&repository(), &wiki(true))
        .await
        .unwrap();
    // The answer still has it on.
    assert_eq!(
        github.apply_setting(&repository(), &wiki(false)).await,
        Err(CodeHostError::NotApplied)
    );
    assert_eq!(
        github
            .apply_setting(&repository(), &CodeSettingChange::Archived { value: true })
            .await,
        Err(CodeHostError::NotApplied)
    );
    let requests = host.requests(REPOSITORY).await;
    assert_eq!(body(&requests[0]), json!({ "has_wiki": true }));
    assert_eq!(body(&requests[2]), json!({ "archived": true }));
}

#[tokio::test]
async fn security_settings_have_their_own_shapes() {
    let host = Host::start().await;
    host.patch(REPOSITORY).body(&wire(true)).await;
    host.put(ALERTS).status(204).mount().await;
    host.delete(ALERTS).status(204).mount().await;
    let github = host.github();
    for change in [
        set(CodeSettingFlag::PushProtection, false),
        set(CodeSettingFlag::DependabotAlerts, true),
        set(CodeSettingFlag::DependabotAlerts, false),
    ] {
        github.apply_setting(&repository(), &change).await.unwrap();
    }
    assert_eq!(
        body(&host.requests(REPOSITORY).await[0]),
        json!({ "security_and_analysis": { "secret_scanning_push_protection": { "status": "disabled" } } })
    );
    assert_eq!(
        host.calls().await[1..],
        [format!("PUT {ALERTS}"), format!("DELETE {ALERTS}")]
    );
}

#[tokio::test]
async fn a_setting_of_another_host_is_refused_before_anything_is_sent() {
    let host = Host::start().await;
    let change = set(CodeSettingFlag::PipelineMustSucceed, true);
    let result = host.github().apply_setting(&repository(), &change).await;
    assert!(matches!(result, Err(CodeHostError::InvalidArgument { .. })));
    assert!(host.calls().await.is_empty());
}

#[tokio::test]
async fn topics_replace_the_list() {
    let host = Host::start().await;
    let path = format!("{REPOSITORY}/topics");
    host.put(&path).body(r#"{"names":["ios"]}"#).await;
    let change = CodeSettingChange::Topics {
        values: vec!["ios".into(), "swiftui".into()],
    };
    let github = host.github();
    github.apply_setting(&repository(), &change).await.unwrap();
    assert_eq!(
        body(&host.requests(&path).await[0]),
        json!({ "names": ["ios", "swiftui"] })
    );
}

#[tokio::test]
async fn merge_settings_are_sent_as_a_combination_github_takes() {
    let host = Host::start().await;
    host.patch(REPOSITORY).body(&wire(true)).await;
    let change = CodeSettingChange::GitHubMerge {
        settings: GitHubMergeSettings {
            allow_squash_merge: false,
            squash_message: GitHubSquashMessage::PullRequestBody,
            merge_message: GitHubMergeMessage::Blank,
            ..GitHubMergeSettings::default()
        },
    };
    let github = host.github();
    github.apply_setting(&repository(), &change).await.unwrap();
    assert_eq!(
        body(&host.requests(REPOSITORY).await[0]),
        json!({
            "allow_merge_commit": true, "allow_squash_merge": false, "allow_rebase_merge": true,
            "squash_merge_commit_title": "COMMIT_OR_PR_TITLE",
            "squash_merge_commit_message": "COMMIT_MESSAGES",
            "merge_commit_title": "MERGE_MESSAGE", "merge_commit_message": "PR_TITLE",
        })
    );
}

#[tokio::test]
async fn a_forbidden_change_says_why() {
    let archived = "Repository was archived so is read-only.";
    for (answer, expected) in [
        (
            json!({ "message": archived }).to_string(),
            CodeHostError::Rejected {
                host_message: Some(archived.into()),
            },
        ),
        (SCOPE.to_string(), CodeHostError::MissingScope),
        (PLAN.to_string(), CodeHostError::PlanRequired),
    ] {
        let host = Host::start().await;
        host.patch(REPOSITORY).status(403).body(&answer).await;
        let change = CodeSettingChange::Name {
            value: "renamed".into(),
        };
        let result = host.github().apply_setting(&repository(), &change).await;
        assert_eq!(result, Err(expected));
    }
}

// MARK: - Branch rules

fn protection(branch: &str) -> GitHubBranchProtection {
    GitHubBranchProtection {
        branch: branch.into(),
        require_pull_request: true,
        required_approvals: 9,
        dismiss_stale_reviews: false,
        require_code_owner_reviews: false,
        require_status_checks: false,
        status_checks: vec!["build".into()],
        require_up_to_date: false,
        require_conversation_resolution: false,
        require_linear_history: false,
        allow_force_pushes: true,
        allow_deletions: false,
        enforce_admins: false,
        restrictions: Some(GitHubPushRestrictions {
            users: vec!["octocat".into()],
            ..GitHubPushRestrictions::default()
        }),
    }
}

#[tokio::test]
async fn a_branch_without_rules_is_none() {
    let host = Host::start().await;
    host.get(PROTECTION).status(403).body(PLAN).await;
    let github = host.github();
    assert_eq!(github.branch_rules(&repository(), "dev").await, Ok(None));
    assert_eq!(
        github.branch_rules(&repository(), "main").await,
        Err(CodeHostError::PlanRequired)
    );
}

#[tokio::test]
async fn saved_rules_send_every_key_github_requires() {
    let host = Host::start().await;
    let path = "/repos/octocat/hello/branches/release%2F1/protection";
    host.put(path)
        .body(r#"{"required_pull_request_reviews":{"required_approving_review_count":6}}"#)
        .await;
    let rules = CodeBranchRules::GitHub {
        protection: protection("release/1"),
    };
    let saved = host.github().save_branch_rules(&repository(), &rules).await;
    let CodeBranchRules::GitHub { protection } = saved.unwrap() else {
        panic!("another host's rules");
    };
    assert_eq!(
        (protection.branch.as_str(), protection.required_approvals),
        ("release/1", 6)
    );
    assert_eq!(
        body(&host.requests(path).await[0]),
        json!({
            "enforce_admins": false, "required_linear_history": false,
            "allow_force_pushes": true, "allow_deletions": false,
            "required_conversation_resolution": false,
            "required_status_checks": null,
            "required_pull_request_reviews": {
                "dismiss_stale_reviews": false, "require_code_owner_reviews": false,
                "required_approving_review_count": 6,
            },
            "restrictions": { "users": ["octocat"], "teams": [], "apps": [] },
        })
    );
}

#[tokio::test]
async fn rules_are_removed() {
    let host = Host::start().await;
    host.delete(PROTECTION).status(204).mount().await;
    let github = host.github();
    github
        .remove_branch_rules(&repository(), "main")
        .await
        .unwrap();
    assert_eq!(host.calls().await, [format!("DELETE {PROTECTION}")]);
}
