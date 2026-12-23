use super::*;
use crate::providers::codehost::gitlab::test_support::{at, body, repository, Host};
use crate::providers::codehost::model::settings::{GitHubBranchProtection, GitHubMergeSettings};

fn project(level: i64) -> String {
    format!(
        r#"{{"id":42,"name":"App","description":null,"topics":["notes"],"default_branch":"main",
            "visibility":"internal","archived":false,"merge_method":"ff","squash_option":"always",
            "issues_access_level":"enabled","merge_requests_access_level":"private","wiki_access_level":"disabled",
            "builds_access_level":"something new","container_registry_access_level":"enabled",
            "only_allow_merge_if_pipeline_succeeds":true,"allow_merge_on_skipped_pipeline":null,
            "remove_source_branch_after_merge":false,
            "permissions":{{"project_access":{{"access_level":{level}}},"group_access":null}}}}"#
    )
}

async fn has_scopes(host: &Host, scopes: &str) {
    host.get("/api/v4/personal_access_tokens/self")
        .body(&format!(r#"{{"scopes":{scopes}}}"#))
        .await;
}

fn gitlab_settings(settings: &CodeRepositorySettings) -> &GitLabSettings {
    match &settings.host_settings {
        CodeHostSettings::GitLab { settings } => settings,
        CodeHostSettings::GitHub { .. } => panic!("another host's settings"),
    }
}

#[tokio::test]
async fn the_settings_are_what_the_project_and_its_rules_say() {
    let host = Host::start().await;
    host.get(&at("")).body(&project(50)).await;
    has_scopes(&host, r#"["api"]"#).await;
    host.get(&at("/protected_branches"))
        .body(
            r#"[{"name":"main","push_access_levels":[{"access_level":0}],
                 "merge_access_levels":[{"access_level":40},{"access_level":30}],"allow_force_push":true},
                {"name":"release/*","push_access_levels":[{"access_level":40,"user_id":7}]}]"#,
        )
        .await;
    host.get(&at("/approval_rules"))
        .body(r#"[{"id":1},{"id":2}]"#)
        .await;
    let settings = host.gitlab().settings(&repository()).await.unwrap();
    assert_eq!(settings.name, "App");
    assert_eq!(settings.description.as_deref(), Some(""));
    assert_eq!(settings.topics.as_deref(), Some(&["notes".to_string()][..]));
    assert_eq!(
        settings.visibility,
        Some(CodeRepositoryVisibility::Internal)
    );
    assert_eq!(settings.role_name.as_deref(), Some("Owner"));
    assert_eq!(settings.access, CodeSettingsAccess::CanEdit);
    assert!(settings.can_archive);
    // The flags this server says, and only them.
    let flags: Vec<_> = settings
        .flags
        .iter()
        .map(|it| (it.flag, it.is_on))
        .collect();
    assert_eq!(
        flags,
        [
            (CodeSettingFlag::PipelineMustSucceed, true),
            (CodeSettingFlag::RemoveSourceBranch, false),
        ]
    );
    let gitlab = gitlab_settings(&settings);
    let features: Vec<_> = gitlab
        .features
        .iter()
        .map(|it| (it.feature, it.level))
        .collect();
    assert_eq!(
        features,
        [
            (GitLabFeature::Issues, GitLabAccessLevel::Enabled),
            (GitLabFeature::MergeRequests, GitLabAccessLevel::Private),
            (GitLabFeature::Wiki, GitLabAccessLevel::Disabled),
            (GitLabFeature::ContainerRegistry, GitLabAccessLevel::Enabled),
        ]
    );
    assert_eq!(gitlab.merge_method, GitLabMergeMethod::FastForward);
    assert_eq!(gitlab.squash_option, GitLabSquashOption::Always);
    assert_eq!(gitlab.approval_rules, Some(2));
    assert!(!gitlab.approvals_need_paid_plan);
    let branches = gitlab.protected_branches.as_ref().unwrap();
    assert_eq!(
        branches[0],
        GitLabProtectedBranch {
            name: "main".into(),
            push_access: GitLabBranchAccess::NoOne,
            merge_access: GitLabBranchAccess::Developers,
            allow_force_push: true,
        }
    );
    // One person may push, no role does.
    assert_eq!(branches[1].push_access, GitLabBranchAccess::NoOne);
}

#[tokio::test]
async fn who_may_change_them_depends_on_the_token_and_the_role() {
    for (level, scopes, access, needs_paid_plan) in [
        (40, r#"["api"]"#, CodeSettingsAccess::CanEdit, true),
        (
            50,
            r#"["read_api"]"#,
            CodeSettingsAccess::ReadOnlyToken,
            true,
        ),
        // The refusal is about the role: the plan is unknown.
        (30, r#"["api"]"#, CodeSettingsAccess::NotAdmin, false),
    ] {
        let host = Host::start().await;
        host.get(&at("")).body(&project(level)).await;
        has_scopes(&host, scopes).await;
        host.get(&at("/protected_branches"))
            .status(403)
            .mount()
            .await;
        host.get(&at("/approval_rules")).status(403).mount().await;
        let settings = host.gitlab().settings(&repository()).await.unwrap();
        assert_eq!(settings.access, access, "{level} {scopes}");
        assert_eq!(settings.can_archive, level == 50);
        let gitlab = gitlab_settings(&settings);
        assert_eq!(gitlab.protected_branches, None);
        assert_eq!(gitlab.approval_rules, None);
        assert_eq!(gitlab.approvals_need_paid_plan, needs_paid_plan);
    }
}

#[tokio::test]
async fn without_a_role_the_write_decides() {
    let host = Host::start().await;
    host.get(&at("")).body(r#"{"name":"App"}"#).await;
    let settings = host.gitlab().settings(&repository()).await.unwrap();
    assert_eq!(settings.access, CodeSettingsAccess::CanEdit);
    assert_eq!(settings.role_name, None);
    assert!(!settings.can_archive && settings.flags.is_empty());
    let gitlab = gitlab_settings(&settings);
    assert_eq!(gitlab.merge_method, GitLabMergeMethod::Merge);
    assert_eq!(gitlab.squash_option, GitLabSquashOption::DefaultOff);
}

#[test]
fn every_role_has_its_name() {
    for (level, name) in [
        (5, "Guest"),
        (10, "Guest"),
        (15, "Planner"),
        (20, "Reporter"),
        (30, "Developer"),
        (40, "Maintainer"),
        (50, "Owner"),
    ] {
        assert_eq!(role_name(level), name);
    }
}

#[tokio::test]
async fn each_change_is_one_field() {
    let host = Host::start().await;
    host.put(&at("")).body("{}").await;
    let gitlab = host.gitlab();
    let changes = [
        (
            CodeSettingChange::Name {
                value: "Notes".into(),
            },
            json!({ "name": "Notes" }),
        ),
        (
            CodeSettingChange::Topics {
                values: vec!["a".into(), "b".into()],
            },
            json!({ "topics": ["a", "b"] }),
        ),
        (
            CodeSettingChange::DefaultBranch {
                value: "develop".into(),
            },
            json!({ "default_branch": "develop" }),
        ),
        (
            CodeSettingChange::Visibility {
                value: CodeRepositoryVisibility::Internal,
            },
            json!({ "visibility": "internal" }),
        ),
        (
            CodeSettingChange::Flag {
                flag: CodeSettingFlag::AllThreadsResolved,
                is_on: true,
            },
            json!({ "only_allow_merge_if_all_discussions_are_resolved": true }),
        ),
        (
            CodeSettingChange::GitLabAccess {
                feature: GitLabFeature::PackageRegistry,
                level: GitLabAccessLevel::Private,
            },
            json!({ "package_registry_access_level": "private" }),
        ),
        (
            CodeSettingChange::GitLabMergeMethod {
                method: GitLabMergeMethod::RebaseMerge,
            },
            json!({ "merge_method": "rebase_merge" }),
        ),
        (
            CodeSettingChange::GitLabSquash {
                option: GitLabSquashOption::DefaultOn,
            },
            json!({ "squash_option": "default_on" }),
        ),
    ];
    for (change, expected) in changes {
        gitlab.apply_setting(&repository(), &change).await.unwrap();
        let sent = host.requests(&at("")).await;
        assert_eq!(body(sent.last().unwrap()), expected);
    }
}

#[tokio::test]
async fn archiving_has_calls_of_its_own() {
    let host = Host::start().await;
    host.post(&at("/archive")).status(201).body("{}").await;
    host.post(&at("/unarchive"))
        .status(403)
        .body(r#"{"message":"403 Forbidden"}"#)
        .await;
    let gitlab = host.gitlab();
    let archived = |value| CodeSettingChange::Archived { value };
    let done = gitlab.apply_setting(&repository(), &archived(true)).await;
    assert_eq!(done, Ok(()));
    // Only the owner may.
    let refused = gitlab.apply_setting(&repository(), &archived(false)).await;
    assert_eq!(refused, Err(CodeHostError::NotAdmin));
}

#[tokio::test]
async fn a_setting_of_another_host_is_not_sent() {
    let host = Host::start().await;
    let gitlab = host.gitlab();
    for change in [
        CodeSettingChange::Homepage {
            value: "https://example.com".into(),
        },
        CodeSettingChange::Flag {
            flag: CodeSettingFlag::Wiki,
            is_on: true,
        },
        CodeSettingChange::GitHubMerge {
            settings: GitHubMergeSettings::default(),
        },
    ] {
        let result = gitlab.apply_setting(&repository(), &change).await;
        assert!(
            matches!(result, Err(CodeHostError::InvalidArgument { .. })),
            "{change:?}"
        );
    }
    let rules = CodeBranchRules::GitHub {
        protection: GitHubBranchProtection {
            branch: "main".into(),
            require_pull_request: true,
            required_approvals: 1,
            dismiss_stale_reviews: false,
            require_code_owner_reviews: false,
            require_status_checks: false,
            status_checks: vec![],
            require_up_to_date: false,
            require_conversation_resolution: false,
            require_linear_history: false,
            allow_force_pushes: false,
            allow_deletions: false,
            enforce_admins: false,
            restrictions: None,
        },
    };
    let result = gitlab.save_branch_rules(&repository(), &rules).await;
    assert!(matches!(result, Err(CodeHostError::InvalidArgument { .. })));
    assert!(host.all_requests().await.is_empty());
}

#[tokio::test]
async fn a_change_the_answer_does_not_show_was_not_applied() {
    let host = Host::start().await;
    host.put(&at(""))
        .body(r#"{"name":"  App  ","visibility":"private","squash_option":null}"#)
        .await;
    let gitlab = host.gitlab();
    for (change, expected) in [
        (
            CodeSettingChange::Visibility {
                value: CodeRepositoryVisibility::Public,
            },
            Err(CodeHostError::NotApplied),
        ),
        (
            CodeSettingChange::Visibility {
                value: CodeRepositoryVisibility::Private,
            },
            Ok(()),
        ),
        // Not said, or only tidied up.
        (
            CodeSettingChange::GitLabSquash {
                option: GitLabSquashOption::Never,
            },
            Ok(()),
        ),
        (
            CodeSettingChange::Name {
                value: "App".into(),
            },
            Ok(()),
        ),
    ] {
        let result = gitlab.apply_setting(&repository(), &change).await;
        assert_eq!(result, expected, "{change:?}");
    }
}

#[tokio::test]
async fn a_refusal_is_about_the_token_the_role_or_the_value() {
    for (status, answer, expected) in [
        (
            403,
            r#"{"error":"insufficient_scope","scope":"api"}"#,
            CodeHostError::MissingScope,
        ),
        (
            403,
            r#"{"message":"403 Forbidden"}"#,
            CodeHostError::NotAdmin,
        ),
        (
            400,
            r#"{"message":{"visibility_level":["public is not allowed in a private group."]}}"#,
            CodeHostError::Rejected {
                host_message: Some(
                    "visibility_level public is not allowed in a private group.".into(),
                ),
            },
        ),
        (404, "", CodeHostError::NotFound),
    ] {
        let host = Host::start().await;
        host.put(&at("")).status(status).body(answer).await;
        let change = CodeSettingChange::Visibility {
            value: CodeRepositoryVisibility::Public,
        };
        let result = host.gitlab().apply_setting(&repository(), &change).await;
        assert_eq!(result, Err(expected), "{answer}");
    }
}

// MARK: - Protected branches

const MAIN: &str = "/protected_branches/release%2F1";

fn wanted() -> GitLabProtectedBranch {
    GitLabProtectedBranch {
        name: "release/1".into(),
        push_access: GitLabBranchAccess::NoOne,
        merge_access: GitLabBranchAccess::Developers,
        allow_force_push: false,
    }
}

fn rules() -> CodeBranchRules {
    CodeBranchRules::GitLab { branch: wanted() }
}

#[tokio::test]
async fn a_branch_may_have_no_rules() {
    let host = Host::start().await;
    let gitlab = host.gitlab();
    let none = gitlab.branch_rules(&repository(), "release/1").await;
    assert_eq!(none, Ok(None));
    host.get(&at(MAIN))
        .body(
            r#"{"name":"release/1","push_access_levels":[{"access_level":0}],
                "merge_access_levels":[{"access_level":30}]}"#,
        )
        .await;
    let found = gitlab.branch_rules(&repository(), "release/1").await;
    assert_eq!(found, Ok(Some(rules())));
}

#[tokio::test]
async fn a_branch_without_rules_is_only_protected() {
    let host = Host::start().await;
    host.post(&at("/protected_branches"))
        .status(201)
        .body(r#"{"name":"release/1","push_access_levels":[{"access_level":40}],"merge_access_levels":[{"access_level":40}]}"#)
        .await;
    let saved = host
        .gitlab()
        .save_branch_rules(&repository(), &rules())
        .await
        .unwrap();
    // As GitLab then has them.
    let CodeBranchRules::GitLab { branch } = saved else {
        panic!("another host's rules");
    };
    assert_eq!(branch.push_access, GitLabBranchAccess::Maintainers);
    let calls = host.calls().await;
    assert_eq!(
        calls,
        [
            format!("GET {}", at(MAIN)),
            format!("POST {}", at("/protected_branches")),
        ]
    );
    let sent = body(&host.requests(&at("/protected_branches")).await[0]);
    assert_eq!(
        sent,
        json!({
            "name": "release/1",
            "push_access_level": 0,
            "merge_access_level": 30,
            "allow_force_push": false,
        })
    );
}

/// The rules of `release/1` with everything the app does not show.
const RICH: &str = r#"{"name":"release/1",
    "push_access_levels":[{"access_level":40},{"access_level":40,"user_id":7},{"access_level":40,"deploy_key_id":3}],
    "merge_access_levels":[{"access_level":40},{"access_level":30,"group_id":9}],
    "unprotect_access_levels":[{"access_level":60}],
    "allow_force_push":true,"code_owner_approval_required":true}"#;

#[tokio::test]
async fn saving_keeps_what_the_app_does_not_show() {
    let host = Host::start().await;
    host.get(&at(MAIN)).body(RICH).await;
    host.delete(&at(MAIN)).status(204).mount().await;
    host.post(&at("/protected_branches"))
        .status(201)
        .body(RICH)
        .await;
    host.gitlab()
        .save_branch_rules(&repository(), &rules())
        .await
        .unwrap();
    let sent = body(&host.requests(&at("/protected_branches")).await[0]);
    assert_eq!(
        sent,
        json!({
            "name": "release/1",
            "push_access_level": 0,
            "merge_access_level": 30,
            "allow_force_push": false,
            "allowed_to_push": [{ "user_id": 7 }, { "deploy_key_id": 3 }],
            "allowed_to_merge": [{ "group_id": 9 }],
            "unprotect_access_level": 60,
            "code_owner_approval_required": true,
        })
    );
}

#[tokio::test]
async fn rules_gitlab_refuses_leave_the_old_ones() {
    let host = Host::start().await;
    host.get(&at(MAIN)).body(RICH).await;
    host.delete(&at(MAIN)).status(204).mount().await;
    host.post(&at("/protected_branches"))
        .body_contains(r#""push_access_level":0"#)
        .status(422)
        .body(r#"{"message":"No"}"#)
        .await;
    host.post(&at("/protected_branches"))
        .status(201)
        .body(RICH)
        .await;
    let result = host
        .gitlab()
        .save_branch_rules(&repository(), &rules())
        .await;
    assert!(matches!(result, Err(CodeHostError::Rejected { .. })));
    let sent = host.requests(&at("/protected_branches")).await;
    assert_eq!(sent.len(), 2);
    let restored = body(&sent[1]);
    assert_eq!(restored["push_access_level"], 40);
    assert_eq!(restored["merge_access_level"], 40);
    assert_eq!(restored["allow_force_push"], true);
    assert_eq!(restored["allowed_to_merge"], json!([{ "group_id": 9 }]));
}

#[tokio::test]
async fn a_branch_that_cannot_be_unprotected_is_left_alone() {
    let host = Host::start().await;
    host.get(&at(MAIN)).body(RICH).await;
    host.delete(&at(MAIN))
        .status(403)
        .body(r#"{"message":"403 Forbidden"}"#)
        .await;
    let result = host
        .gitlab()
        .save_branch_rules(&repository(), &rules())
        .await;
    assert_eq!(result, Err(CodeHostError::NotAdmin));
    let posts = host.requests(&at("/protected_branches")).await;
    assert!(posts.is_empty());
}
