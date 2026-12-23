use super::super::test_support::*;
use super::policy_type::{
    BUILD, COMMENT_RESOLUTION, FILE_SIZE, LINKED_WORK_ITEMS, MERGE_STRATEGY, MINIMUM_REVIEWERS,
    REPOSITORY_SETTINGS,
};
use super::*;

fn listing() -> String {
    project("/git/policy/configurations")
}

fn configuration(id: i64) -> String {
    project(&format!("/policy/configurations/{id}"))
}

fn on_branch(name: &str) -> Value {
    json!({ "repositoryId": "REPO-1", "refName": format!("refs/heads/{name}"), "matchKind": "Exact" })
}

/// A policy that is on and required.
fn policy(id: i64, kind: &str, scope: Value, settings: Value) -> Value {
    let mut policy = json!({ "id": id, "isEnabled": true, "isBlocking": true,
        "type": { "id": kind.to_uppercase() }, "settings": settings });
    policy["settings"]["scope"] = scope;
    policy
}

fn off(mut policy: Value) -> Value {
    policy["isEnabled"] = json!(false);
    policy["isBlocking"] = json!(false);
    policy
}

async fn has_policies(host: &Host, policies: Value) {
    host.get(&listing())
        .query("repositoryId", "repo-1")
        .body(&json!({ "value": policies }).to_string())
        .await;
}

fn permission(bit: u32) -> String {
    format!("/northwind/_apis/permissions/{GIT_NAMESPACE}/{bit}")
}

fn azure_settings(settings: &CodeRepositorySettings) -> &AzureSettings {
    match &settings.host_settings {
        CodeHostSettings::AzureDevOps { settings } => settings,
        _ => panic!("another host's settings"),
    }
}

#[tokio::test]
async fn the_settings_are_the_repository_s_and_its_policies() {
    let host = Host::start().await;
    host.has_repository().await;
    let whole = || json!([{ "repositoryId": "repo-1" }]);
    has_policies(
        &host,
        json!([
            policy(1, REPOSITORY_SETTINGS, whole(), json!({ "enforceConsistentCase": true })),
            policy(2, FILE_SIZE, whole(), json!({ "maximumGitBlobSizeInBytes": 10_485_760 })),
            policy(3, BUILD, json!([on_branch("main"), on_branch("release")]), json!({})),
            off(policy(4, COMMENT_RESOLUTION, json!([on_branch("main")]), json!({}))),
            // A pattern, another repository's, the whole project's, a deleted one.
            policy(5, BUILD, json!([{ "repositoryId": "repo-1", "refName": "refs/heads/x", "matchKind": "Prefix" }]), json!({})),
            policy(6, BUILD, json!([{ "repositoryId": "repo-2", "refName": "refs/heads/other" }]), json!({})),
            policy(7, FILE_SIZE, json!([{ "repositoryId": null }]), json!({ "maximumGitBlobSizeInBytes": 1 })),
            { "id": 8, "isDeleted": true, "type": { "id": BUILD }, "settings": { "scope": [on_branch("gone")] } },
            { "nonsense": true },
        ]),
    )
    .await;
    host.get(&permission(2_048))
        .query("tokens", &format!("repoV2/{PROJECT_ID}/repo-1"))
        .query("alwaysAllowAdministrators", "true")
        .body(r#"{"value":[false]}"#)
        .await;
    host.get(&permission(1_024))
        .body(r#"{"value":[true]}"#)
        .await;
    let settings = host.azure().settings(&repository()).await.unwrap();
    assert_eq!(settings.name, "app");
    assert_eq!(settings.default_branch.as_deref(), Some("main"));
    assert!(!settings.is_archived && settings.can_archive);
    assert_eq!(
        (settings.description.as_ref(), settings.visibility),
        (None, None)
    );
    // The third could not be told.
    assert_eq!(settings.access, CodeSettingsAccess::CanEdit);
    assert_eq!(
        settings.denied_permissions,
        [CodeSettingsPermission::EditPolicies]
    );
    assert_eq!(
        settings.flags,
        [CodeSettingFlagValue {
            flag: CodeSettingFlag::CaseEnforcement,
            is_on: true
        }]
    );
    let of_azure = azure_settings(&settings);
    assert_eq!(of_azure.maximum_file_size_bytes, Some(10_485_760));
    let counts: Vec<_> = of_azure
        .branch_policies
        .iter()
        .flatten()
        .map(|it| (it.branch.as_str(), it.count))
        .collect();
    assert_eq!(counts, [("main", 1), ("release", 1)]);
}

#[tokio::test]
async fn settings_are_read_without_the_policies() {
    let host = Host::start().await;
    host.has_repository().await;
    for (_, bit) in PERMISSIONS {
        host.get(&permission(bit))
            .body(r#"{"value":[false]}"#)
            .await;
    }
    let settings = host.azure().settings(&repository()).await.unwrap();
    assert_eq!(settings.access, CodeSettingsAccess::NotAdmin);
    assert_eq!(settings.denied_permissions.len(), 3);
    assert_eq!(azure_settings(&settings).branch_policies, None);
    assert!(!settings.flags[0].is_on);
}

#[tokio::test]
async fn the_policies_of_the_project_do_when_the_repository_s_are_not_there() {
    let host = Host::start().await;
    let pages = project("/policy/configurations");
    let one = |id: i64, name: &str| {
        json!({ "value": [policy(id, BUILD, json!([on_branch(name)]), json!({}))] }).to_string()
    };
    host.get(&pages)
        .query("continuationToken", "9")
        .body(&one(2, "release"))
        .await;
    host.get(&pages)
        .status(200)
        .header("x-ms-continuationtoken", "9")
        .body(&one(1, "main"))
        .await;
    let azure = host.azure();
    let policies = azure.policies(&repository()).await.unwrap();
    assert_eq!(policies.len(), 2);
}

#[tokio::test]
async fn each_setting_is_saved_by_itself() {
    use CodeSettingChange::{Archived, DefaultBranch, Name};
    let host = Host::start().await;
    host.patch(&at("")).body("{}").await;
    let azure = host.azure();
    for (change, expected) in [
        (
            Name {
                value: "mobile".into(),
            },
            json!({ "name": "mobile" }),
        ),
        (
            DefaultBranch {
                value: "develop".into(),
            },
            json!({ "defaultBranch": "refs/heads/develop" }),
        ),
        (Archived { value: true }, json!({ "isDisabled": true })),
    ] {
        azure.apply_setting(&repository(), &change).await.unwrap();
        let requests = host.requests(&at("")).await;
        assert_eq!(body(requests.last().unwrap()), expected);
    }
    let calls = host.all_requests().await.len();
    for change in [
        CodeSettingChange::Homepage { value: "x".into() },
        CodeSettingChange::Flag {
            flag: CodeSettingFlag::Wiki,
            is_on: true,
        },
    ] {
        assert!(matches!(
            azure.apply_setting(&repository(), &change).await,
            Err(CodeHostError::InvalidArgument { .. })
        ));
    }
    assert_eq!(host.all_requests().await.len(), calls);
}

#[tokio::test]
async fn a_refused_setting_is_of_the_person_or_of_the_token() {
    for (status, expected) in [
        (403, CodeHostError::NotAdmin),
        (401, CodeHostError::MissingScope),
        (
            400,
            CodeHostError::Rejected {
                host_message: Some("The name is taken".into()),
            },
        ),
    ] {
        let host = Host::start().await;
        host.patch(&at(""))
            .status(status)
            .body(r#"{"message":"The name is taken"}"#)
            .await;
        let change = CodeSettingChange::Name { value: "x".into() };
        assert_eq!(
            host.azure().apply_setting(&repository(), &change).await,
            Err(expected),
            "{status}"
        );
    }
}

#[tokio::test]
async fn case_enforcement_is_a_policy_of_the_repository() {
    let whole = || json!([{ "repositoryId": "repo-1" }]);
    let existing = policy(
        1,
        REPOSITORY_SETTINGS,
        whole(),
        json!({ "enforceConsistentCase": false, "other": 1 }),
    );
    let new_body = json!({ "isEnabled": true, "isBlocking": true, "type": { "id": REPOSITORY_SETTINGS },
        "settings": { "enforceConsistentCase": true, "scope": whole() } });
    let updated_body = json!({ "id": 1, "isEnabled": true, "isBlocking": true, "type": { "id": REPOSITORY_SETTINGS },
        "settings": { "enforceConsistentCase": true, "other": 1, "scope": whole() } });
    let create = format!("POST {}", project("/policy/configurations"));
    let update = format!("PUT {}", configuration(1));
    for (policies, is_on, expected) in [
        (json!([]), true, Some((create, new_body))),
        (json!([]), false, None),
        (
            json!([existing.clone()]),
            true,
            Some((update, updated_body)),
        ),
        (json!([existing]), false, None),
    ] {
        let host = Host::start().await;
        has_policies(&host, policies).await;
        host.post(&project("/policy/configurations"))
            .body("{}")
            .await;
        host.put(&configuration(1)).body("{}").await;
        let change = CodeSettingChange::Flag {
            flag: CodeSettingFlag::CaseEnforcement,
            is_on,
        };
        host.azure()
            .apply_setting(&repository(), &change)
            .await
            .unwrap();
        let requests = host.all_requests().await;
        let sent = requests
            .get(1)
            .map(|it| (format!("{} {}", it.method, it.url.path()), body(it)));
        assert_eq!(sent, expected);
    }
}

fn policies_of(rules: CodeBranchRules) -> AzureBranchPolicies {
    match rules {
        CodeBranchRules::AzureDevOps { policies } => policies,
        _ => panic!("another host's rules"),
    }
}

fn main_policies() -> Value {
    let main = || json!([on_branch("main")]);
    json!([
        policy(
            1,
            MINIMUM_REVIEWERS,
            main(),
            json!({ "minimumApproverCount": 3, "creatorVoteCounts": true, "allowDownvotes": true })
        ),
        policy(
            2,
            MERGE_STRATEGY,
            json!([on_branch("main"), on_branch("release")]),
            json!({ "allowSquash": true })
        ),
        off(policy(3, LINKED_WORK_ITEMS, main(), json!({}))),
        policy(
            4,
            BUILD,
            main(),
            json!({ "displayName": "CI", "validDuration": 720.0 })
        ),
        off(policy(5, BUILD, main(), json!({ "validDuration": -1 }))),
        policy(6, BUILD, json!([on_branch("release")]), json!({})),
    ])
}

fn main_rules() -> AzureBranchPolicies {
    AzureBranchPolicies {
        require_minimum_reviewers: true,
        minimum_reviewers: 3,
        creator_vote_counts: true,
        limit_merge_types: true,
        allow_no_fast_forward: false,
        allow_rebase: false,
        allow_rebase_merge: false,
        builds: vec![
            AzureBuildPolicy {
                id: 4,
                display_name: Some("CI".into()),
                is_enabled: true,
                is_blocking: true,
                valid_minutes: Some(720),
            },
            AzureBuildPolicy {
                id: 5,
                display_name: None,
                is_enabled: false,
                is_blocking: false,
                valid_minutes: None,
            },
        ],
        ..AzureBranchPolicies::of("main".into())
    }
}

#[tokio::test]
async fn the_rules_of_a_branch_are_its_policies() {
    let host = Host::start().await;
    has_policies(&host, main_policies()).await;
    let azure = host.azure();
    let rules = azure.branch_rules(&repository(), "main").await.unwrap();
    assert_eq!(policies_of(rules.unwrap()), main_rules());
    assert_eq!(azure.branch_rules(&repository(), "develop").await, Ok(None));
}

/// Saves `rules` over [`main_policies`]: `METHOD path` and body of each write.
async fn writes_of(rules: AzureBranchPolicies) -> Vec<(String, Option<Value>)> {
    let host = Host::start().await;
    has_policies(&host, main_policies()).await;
    host.post(&project("/policy/configurations"))
        .body("{}")
        .await;
    for id in 1..=6 {
        host.put(&configuration(id)).body("{}").await;
        host.delete(&configuration(id)).status(204).mount().await;
    }
    host.azure()
        .save_branch_rules(
            &repository(),
            &CodeBranchRules::AzureDevOps { policies: rules },
        )
        .await
        .unwrap();
    host.all_requests()
        .await
        .iter()
        .filter(|request| request.method.as_str() != "GET")
        .map(|request| {
            let id = request.url.path().rsplit('/').next().unwrap();
            let sent = (!request.body.is_empty()).then(|| body(request));
            (format!("{} {id}", request.method), sent)
        })
        .collect()
}

#[tokio::test]
async fn a_save_without_a_change_writes_nothing() {
    assert_eq!(writes_of(main_rules()).await, []);
}

#[tokio::test]
async fn a_save_only_writes_what_changed() {
    let mut wanted = main_rules();
    wanted.minimum_reviewers = 2;
    wanted.require_comment_resolution = true;
    wanted.builds[0].is_blocking = false;
    // Not one of the branch: left alone.
    wanted.builds[1].id = 99;
    let main = || json!([on_branch("main")]);
    assert_eq!(
        writes_of(wanted).await,
        [
            (
                "PUT 1".to_string(),
                Some(
                    json!({ "id": 1, "isEnabled": true, "isBlocking": true, "type": { "id": MINIMUM_REVIEWERS },
                    "settings": { "minimumApproverCount": 2, "creatorVoteCounts": true,
                        "allowDownvotes": true, "scope": main() } })
                ),
            ),
            (
                "POST configurations".to_string(),
                Some(
                    json!({ "isEnabled": true, "isBlocking": true, "type": { "id": COMMENT_RESOLUTION },
                    "settings": { "scope": [{ "repositoryId": "repo-1", "refName": "refs/heads/main", "matchKind": "exact" }] } })
                ),
            ),
            (
                "PUT 4".to_string(),
                Some(
                    json!({ "id": 4, "isEnabled": true, "isBlocking": false, "type": { "id": BUILD },
                    "settings": { "displayName": "CI", "validDuration": 720.0, "scope": main() } })
                ),
            ),
        ]
    );
}

/// One on another branch too only leaves this one; one that is off comes back
/// required.
#[tokio::test]
async fn a_policy_is_taken_off_the_branch_or_deleted() {
    let wanted = AzureBranchPolicies {
        require_linked_work_items: true,
        ..AzureBranchPolicies::of("main".into())
    };
    assert_eq!(
        writes_of(wanted).await,
        [
            ("DELETE 1".to_string(), None),
            (
                "PUT 3".to_string(),
                Some(
                    json!({ "id": 3, "isEnabled": true, "isBlocking": true, "type": { "id": LINKED_WORK_ITEMS },
                    "settings": { "scope": [on_branch("main")] } })
                ),
            ),
            (
                "PUT 2".to_string(),
                Some(
                    json!({ "id": 2, "isEnabled": true, "isBlocking": true, "type": { "id": MERGE_STRATEGY },
                    "settings": { "allowSquash": true, "scope": [on_branch("release")] } })
                ),
            ),
        ]
    );
}

#[tokio::test]
async fn the_policy_that_is_on_is_the_one_saved() {
    let host = Host::start().await;
    let main = || json!([on_branch("main")]);
    has_policies(
        &host,
        json!([
            off(policy(1, COMMENT_RESOLUTION, main(), json!({}))),
            policy(2, COMMENT_RESOLUTION, main(), json!({})),
        ]),
    )
    .await;
    host.delete(&configuration(2)).status(204).mount().await;
    let rules = CodeBranchRules::AzureDevOps {
        policies: AzureBranchPolicies::of("main".into()),
    };
    host.azure()
        .save_branch_rules(&repository(), &rules)
        .await
        .unwrap();
    assert_eq!(host.requests(&configuration(2)).await.len(), 1);
}

#[tokio::test]
async fn rules_that_cannot_be_are_not_sent() {
    let host = Host::start().await;
    let azure = host.azure();
    let of = || AzureBranchPolicies::of("main".into());
    let reviewers = |minimum_reviewers| AzureBranchPolicies {
        require_minimum_reviewers: true,
        minimum_reviewers,
        ..of()
    };
    for policies in [
        reviewers(0),
        reviewers(11),
        AzureBranchPolicies::of(" ".into()),
        AzureBranchPolicies {
            limit_merge_types: true,
            allow_no_fast_forward: false,
            allow_squash: false,
            allow_rebase: false,
            allow_rebase_merge: false,
            ..of()
        },
    ] {
        let rules = CodeBranchRules::AzureDevOps { policies };
        assert!(matches!(
            azure.save_branch_rules(&repository(), &rules).await,
            Err(CodeHostError::InvalidArgument { .. })
        ));
    }
    assert!(host.all_requests().await.is_empty());
    for minimum in [1, 10] {
        assert_eq!(check_rules(&reviewers(minimum)), Ok(()));
    }
}

#[tokio::test]
async fn removing_the_rules_takes_every_policy_off_the_branch() {
    let host = Host::start().await;
    has_policies(&host, main_policies()).await;
    for id in [1, 3, 4, 5] {
        host.delete(&configuration(id)).status(204).mount().await;
    }
    host.put(&configuration(2)).body("{}").await;
    host.azure()
        .remove_branch_rules(&repository(), "main")
        .await
        .unwrap();
    let calls = host.calls().await;
    assert_eq!(calls.len(), 6);
    assert!(!calls.iter().any(|call| call.ends_with("/6")));
}
