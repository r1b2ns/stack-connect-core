//! Repository settings. Azure Repos has few of its own: most rules are
//! policies, each on one or more branches.
//!
//! The repository takes Code with Read, write & manage. A refusal of the
//! person, not of the token, is [`CodeHostError::NotAdmin`]; which permissions
//! they have is asked up front, and one that cannot be told locks nothing.

use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::policies::{policy_type, PolicyTypeWire};
use super::repositories::RepositoryWire;
use super::{branch_ref, short_branch, AzureDevOps, BRANCH_REF};
use crate::logging::{self, target};
use crate::providers::codehost::areas::settings::SettingsApi;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::Refusals;
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::settings::{
    AzureBranchPolicies, AzureBranchPolicyCount, AzureBuildPolicy, AzureSettings, CodeBranchRules,
    CodeHostSettings, CodeRepositorySettings, CodeSettingChange, CodeSettingFlag,
    CodeSettingFlagValue, CodeSettingsAccess, CodeSettingsPermission, MAX_AZURE_REVIEWERS,
};

const POLICY_PAGES: usize = 5;
/// The security namespace of Git repositories, the same everywhere.
const GIT_NAMESPACE: &str = "2e9eb7ed-3c0a-47d4-87c1-0ffdd275fd87";
/// Each permission, and its bit in that namespace.
const PERMISSIONS: [(CodeSettingsPermission, u32); 3] = [
    (CodeSettingsPermission::Rename, 1_024),
    (CodeSettingsPermission::EditPolicies, 2_048),
    // "Delete or disable repository".
    (CodeSettingsPermission::Disable, 512),
];

#[async_trait::async_trait]
impl SettingsApi for AzureDevOps {
    async fn settings(&self, repository: &CodeHostRepository) -> Result<CodeRepositorySettings> {
        let url = self.repository_url(repository, "", &[])?;
        let found: RepositoryWire = self.get_json(url).await?;
        let (policies, denied) =
            tokio::join!(self.policies(repository), self.denied_permissions(&found),);
        let policies = policies
            .map_err(|error| {
                logging::debug(target::CODE_HOST, || {
                    format!("azureDevOps: the policies of a repository were not read: {error}")
                });
            })
            .ok();
        let has_none = denied.len() == PERMISSIONS.len();
        let of_repository = |kind: &str| {
            policies
                .iter()
                .flatten()
                .find(|policy| policy.is(kind) && policy.is_enabled && policy.is_repository_wide())
        };
        let enforces_case = of_repository(policy_type::REPOSITORY_SETTINGS)
            .is_some_and(|policy| policy.flag("enforceConsistentCase"));
        Ok(CodeRepositorySettings {
            name: found.name,
            description: None,
            homepage: None,
            topics: None,
            default_branch: found
                .default_branch
                .map(|name| short_branch(&name).to_string()),
            visibility: None,
            is_archived: found.is_disabled.unwrap_or(false),
            role_name: None,
            access: if has_none {
                CodeSettingsAccess::NotAdmin
            } else {
                CodeSettingsAccess::CanEdit
            },
            denied_permissions: denied,
            can_archive: true,
            flags: vec![CodeSettingFlagValue {
                flag: CodeSettingFlag::CaseEnforcement,
                is_on: enforces_case,
            }],
            host_settings: CodeHostSettings::AzureDevOps {
                settings: AzureSettings {
                    maximum_file_size_bytes: of_repository(policy_type::FILE_SIZE)
                        .and_then(|policy| policy.settings.get("maximumGitBlobSizeInBytes"))
                        .and_then(Value::as_i64),
                    branch_policies: policies.as_deref().map(policy_counts),
                },
            },
        })
    }

    async fn apply_setting(
        &self,
        repository: &CodeHostRepository,
        change: &CodeSettingChange,
    ) -> Result<()> {
        let body = match change {
            CodeSettingChange::Name { value } => json!({ "name": value }),
            CodeSettingChange::DefaultBranch { value } => {
                json!({ "defaultBranch": branch_ref(value) })
            }
            CodeSettingChange::Archived { value } => json!({ "isDisabled": value }),
            CodeSettingChange::Flag {
                flag: CodeSettingFlag::CaseEnforcement,
                is_on,
            } => return self.enforce_case(repository, *is_on).await,
            _ => {
                return Err(CodeHostError::invalid_argument(
                    "Azure DevOps has no such setting",
                ))
            }
        };
        let url = self.repository_url(repository, "", &[])?;
        self.write_setting(Method::PATCH, url, Some(&body)).await
    }

    async fn branch_rules(
        &self,
        repository: &CodeHostRepository,
        branch: &str,
    ) -> Result<Option<CodeBranchRules>> {
        let policies = self.branch_policies(repository, branch).await?;
        Ok((!policies.is_empty()).then(|| rules_of(branch, &policies)))
    }

    /// Only what changes is written: a policy the rules do not name, and one
    /// that is off, stay as they are.
    async fn save_branch_rules(
        &self,
        repository: &CodeHostRepository,
        rules: &CodeBranchRules,
    ) -> Result<CodeBranchRules> {
        let CodeBranchRules::AzureDevOps { policies: wanted } = rules else {
            return Err(CodeHostError::invalid_argument(
                "the rules are of another host",
            ));
        };
        check_rules(wanted)?;
        let branch = &wanted.branch;
        let current = self.branch_policies(repository, branch).await?;
        let mut writes = Vec::new();
        for (kind, settings) in wanted_policies(wanted) {
            // The one that is on, when an old one was left off.
            let mut of_kind = current.iter().filter(|policy| policy.is(kind));
            let existing = of_kind
                .clone()
                .find(|policy| policy.is_enabled)
                .or_else(|| of_kind.next());
            match (settings, existing) {
                (Some(settings), Some(policy)) => writes.extend(policy.turned_on(&settings)),
                (Some(settings), None) => {
                    let scope = scope_of(repository, Some(branch));
                    writes.push(Policy::new(kind, scope, settings).write());
                }
                (None, Some(policy)) if policy.is_enabled => {
                    writes.push(policy.without_branch(branch));
                }
                (None, _) => {}
            }
        }
        for build in &wanted.builds {
            let changed = current.iter().find(|policy| {
                policy.id == Some(build.id)
                    && policy.is(policy_type::BUILD)
                    && (policy.is_enabled, policy.is_blocking)
                        != (build.is_enabled, build.is_blocking)
            });
            writes.extend(changed.map(|policy| {
                Policy {
                    is_enabled: build.is_enabled,
                    is_blocking: build.is_blocking,
                    ..policy.clone()
                }
                .write()
            }));
        }
        for write in writes {
            self.write_policy(repository, write).await?;
        }
        let saved = self.branch_policies(repository, branch).await?;
        Ok(rules_of(branch, &saved))
    }

    async fn remove_branch_rules(
        &self,
        repository: &CodeHostRepository,
        branch: &str,
    ) -> Result<()> {
        for policy in self.branch_policies(repository, branch).await? {
            self.write_policy(repository, policy.without_branch(branch))
                .await?;
        }
        Ok(())
    }
}

impl AzureDevOps {
    /// Every policy on the repository or on one of its branches.
    async fn policies(&self, repository: &CodeHostRepository) -> Result<Vec<Policy>> {
        let query = [("repositoryId", repository.external_id.as_str())];
        let url = self.project_url(repository, "/git/policy/configurations", &query)?;
        let listed: Vec<PolicyWire> = match self.get_pages(url, POLICY_PAGES).await {
            // An older route, of the whole project.
            Err(CodeHostError::NotFound) => {
                let url = self.project_url(repository, "/policy/configurations", &[])?;
                self.get_pages(url, POLICY_PAGES).await?
            }
            other => other?,
        };
        Ok(listed
            .into_iter()
            .filter_map(|policy| policy.into_policy(&repository.external_id))
            .collect())
    }

    async fn branch_policies(
        &self,
        repository: &CodeHostRepository,
        branch: &str,
    ) -> Result<Vec<Policy>> {
        let mut policies = self.policies(repository).await?;
        policies.retain(|policy| policy.branches().any(|name| name == branch));
        Ok(policies)
    }

    /// The permissions the person is known not to have.
    async fn denied_permissions(&self, repository: &RepositoryWire) -> Vec<CodeSettingsPermission> {
        let project = repository
            .project
            .as_ref()
            .and_then(|project| project.id.as_deref());
        let Some(project) = project else {
            return Vec::new();
        };
        let token = format!("repoV2/{project}/{}", repository.id);
        let is_denied = |bit: u32| {
            let token = &token;
            async move {
                let path = format!("/_apis/permissions/{GIT_NAMESPACE}/{bit}");
                let query = [
                    ("tokens", token.as_str()),
                    ("alwaysAllowAdministrators", "true"),
                ];
                let answer: Result<Vec<bool>> = match self.url(&path, &query) {
                    Ok(url) => self.get_list(url).await,
                    Err(error) => Err(error),
                };
                answer.is_ok_and(|allowed| allowed.first() == Some(&false))
            }
        };
        let (rename, edit_policies, disable) = tokio::join!(
            is_denied(PERMISSIONS[0].1),
            is_denied(PERMISSIONS[1].1),
            is_denied(PERMISSIONS[2].1),
        );
        PERMISSIONS
            .iter()
            .zip([rename, edit_policies, disable])
            .filter(|(_, is_denied)| *is_denied)
            .map(|((permission, _), _)| *permission)
            .collect()
    }

    /// One policy of the whole repository.
    async fn enforce_case(&self, repository: &CodeHostRepository, is_on: bool) -> Result<()> {
        let kind = policy_type::REPOSITORY_SETTINGS;
        let settings = Map::from_iter([("enforceConsistentCase".to_string(), is_on.into())]);
        let policies = self.policies(repository).await?;
        let existing = policies
            .iter()
            .find(|policy| policy.is(kind) && policy.is_repository_wide());
        let write = match existing {
            Some(policy) => policy.turned_on(&settings),
            // It is off without one.
            None => is_on.then(|| Policy::new(kind, scope_of(repository, None), settings).write()),
        };
        match write {
            Some(write) => self.write_policy(repository, write).await,
            None => Ok(()),
        }
    }

    async fn write_policy(
        &self,
        repository: &CodeHostRepository,
        write: PolicyWrite,
    ) -> Result<()> {
        let path = match write.id {
            Some(id) => format!("/policy/configurations/{id}"),
            None => "/policy/configurations".to_string(),
        };
        let url = self.project_url(repository, &path, &[])?;
        self.write_setting(write.method, url, write.body.as_ref())
            .await
    }

    async fn write_setting(&self, method: Method, url: Url, body: Option<&Value>) -> Result<()> {
        let answer = self.http.send_unchecked(method, url, body).await?;
        if answer.status.as_u16() == 403 {
            return Err(CodeHostError::NotAdmin);
        }
        self.check_write(answer, Refusals::default())?;
        Ok(())
    }
}

/// A policy, its settings kept whole: a save sends back what it does not know.
#[derive(Debug, Clone, PartialEq)]
struct Policy {
    /// `None` for a new one.
    id: Option<i64>,
    kind: String,
    is_enabled: bool,
    is_blocking: bool,
    settings: Map<String, Value>,
    /// The repository `is_of` scopes are looked for in.
    repository_id: String,
}

/// A write of a policy.
#[derive(Debug, PartialEq)]
struct PolicyWrite {
    method: Method,
    id: Option<i64>,
    body: Option<Value>,
}

impl Policy {
    /// A new one, required.
    fn new(kind: &str, scope: Value, settings: Map<String, Value>) -> Self {
        let mut settings = settings;
        settings.insert("scope".to_string(), json!([scope]));
        Self {
            id: None,
            kind: kind.to_string(),
            is_enabled: true,
            is_blocking: true,
            settings,
            repository_id: String::new(),
        }
    }

    fn is(&self, kind: &str) -> bool {
        self.kind == kind
    }

    /// Where it applies in this repository.
    fn scopes(&self) -> impl Iterator<Item = &Value> {
        self.settings
            .get("scope")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|scope| {
                scope
                    .get("repositoryId")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.eq_ignore_ascii_case(&self.repository_id))
            })
    }

    /// The branches it names; not those a pattern covers.
    fn branches(&self) -> impl Iterator<Item = &str> {
        self.scopes().filter_map(exact_branch)
    }

    fn is_repository_wide(&self) -> bool {
        self.scopes().any(|scope| {
            let is_missing = |key: &str| scope.get(key).is_none_or(Value::is_null);
            is_missing("refName") && is_missing("matchKind")
        })
    }

    fn flag(&self, key: &str) -> bool {
        self.settings.get(key).and_then(Value::as_bool) == Some(true)
    }

    fn write(&self) -> PolicyWrite {
        let mut body = json!({
            "isEnabled": self.is_enabled,
            "isBlocking": self.is_blocking,
            "type": { "id": self.kind },
            "settings": self.settings,
        });
        if let Some(id) = self.id {
            body["id"] = id.into();
        }
        PolicyWrite {
            method: if self.id.is_some() {
                Method::PUT
            } else {
                Method::POST
            },
            id: self.id,
            body: Some(body),
        }
    }

    /// It on, with `settings` over its own; `None` when it already is. One
    /// that was off becomes required.
    fn turned_on(&self, settings: &Map<String, Value>) -> Option<PolicyWrite> {
        let mut changed = self.clone();
        changed.is_enabled = true;
        changed.is_blocking = self.is_blocking || !self.is_enabled;
        // A flag that is missing is off already.
        let is_news = |(key, value): &(&String, &Value)| {
            **value != Value::Bool(false) || self.settings.contains_key(*key)
        };
        let news = settings.iter().filter(is_news);
        changed
            .settings
            .extend(news.map(|(key, value)| (key.clone(), value.clone())));
        (changed != *self).then(|| changed.write())
    }

    /// It off `branch`: deleted, or without that branch when it is on others
    /// too.
    fn without_branch(&self, branch: &str) -> PolicyWrite {
        let scopes: Vec<&Value> = self
            .settings
            .get("scope")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .collect();
        let here: Vec<&Value> = self
            .scopes()
            .filter(|scope| exact_branch(scope) == Some(branch))
            .collect();
        let others: Vec<&Value> = scopes
            .into_iter()
            .filter(|scope| !here.contains(scope))
            .collect();
        if others.is_empty() {
            return PolicyWrite {
                method: Method::DELETE,
                id: self.id,
                body: None,
            };
        }
        let mut kept = self.clone();
        kept.settings.insert("scope".to_string(), json!(others));
        kept.write()
    }
}

/// The branch a scope names; `None` for a pattern and for a whole repository.
fn exact_branch(scope: &Value) -> Option<&str> {
    let kind = scope.get("matchKind").and_then(Value::as_str);
    let name = scope.get("refName")?.as_str()?;
    kind.is_none_or(|kind| kind.eq_ignore_ascii_case("exact"))
        .then(|| name.strip_prefix(BRANCH_REF).unwrap_or(name))
}

fn scope_of(repository: &CodeHostRepository, branch: Option<&str>) -> Value {
    let mut scope = json!({ "repositoryId": repository.external_id });
    if let Some(branch) = branch {
        scope["refName"] = branch_ref(branch).into();
        scope["matchKind"] = "exact".into();
    }
    scope
}

/// The branches with policies of their own, in order of appearance, and how
/// many of each are on.
fn policy_counts(policies: &[Policy]) -> Vec<AzureBranchPolicyCount> {
    let mut counts: Vec<AzureBranchPolicyCount> = Vec::new();
    for policy in policies {
        for branch in policy.branches() {
            let index = counts
                .iter()
                .position(|count| count.branch == branch)
                .unwrap_or_else(|| {
                    counts.push(AzureBranchPolicyCount {
                        branch: branch.to_string(),
                        count: 0,
                    });
                    counts.len() - 1
                });
            counts[index].count += u32::from(policy.is_enabled);
        }
    }
    counts
}

/// The policies that are on or off as `wanted` says: with the settings it
/// gives, or `None` for off.
fn wanted_policies(
    wanted: &AzureBranchPolicies,
) -> [(&'static str, Option<Map<String, Value>>); 4] {
    let settings = |is_on: bool, values: Vec<(&str, Value)>| {
        is_on.then(|| {
            values
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect()
        })
    };
    [
        (
            policy_type::MINIMUM_REVIEWERS,
            settings(
                wanted.require_minimum_reviewers,
                vec![
                    ("minimumApproverCount", wanted.minimum_reviewers.into()),
                    ("creatorVoteCounts", wanted.creator_vote_counts.into()),
                    ("resetOnSourcePush", wanted.reset_on_source_push.into()),
                ],
            ),
        ),
        (
            policy_type::LINKED_WORK_ITEMS,
            settings(wanted.require_linked_work_items, vec![]),
        ),
        (
            policy_type::COMMENT_RESOLUTION,
            settings(wanted.require_comment_resolution, vec![]),
        ),
        (
            policy_type::MERGE_STRATEGY,
            settings(
                wanted.limit_merge_types,
                vec![
                    ("allowNoFastForward", wanted.allow_no_fast_forward.into()),
                    ("allowSquash", wanted.allow_squash.into()),
                    ("allowRebase", wanted.allow_rebase.into()),
                    ("allowRebaseMerge", wanted.allow_rebase_merge.into()),
                ],
            ),
        ),
    ]
}

fn check_rules(rules: &AzureBranchPolicies) -> Result<()> {
    if rules.branch.trim().is_empty() {
        return Err(CodeHostError::invalid_argument("the branch has no name"));
    }
    if rules.require_minimum_reviewers
        && !(1..=MAX_AZURE_REVIEWERS).contains(&rules.minimum_reviewers)
    {
        return Err(CodeHostError::invalid_argument(
            "the number of reviewers goes from 1 to 10",
        ));
    }
    let allows_any = rules.allow_no_fast_forward
        || rules.allow_squash
        || rules.allow_rebase
        || rules.allow_rebase_merge;
    if rules.limit_merge_types && !allows_any {
        return Err(CodeHostError::invalid_argument(
            "at least one merge type has to be allowed",
        ));
    }
    Ok(())
}

/// The rules of `branch`, from the policies on it. One that is off reads as
/// its absence, except a build's.
fn rules_of(branch: &str, policies: &[Policy]) -> CodeBranchRules {
    let on = |kind: &str| {
        policies
            .iter()
            .find(|policy| policy.is(kind) && policy.is_enabled)
    };
    let mut rules = AzureBranchPolicies::of(branch.to_string());
    if let Some(policy) = on(policy_type::MINIMUM_REVIEWERS) {
        rules.require_minimum_reviewers = true;
        rules.minimum_reviewers = policy
            .settings
            .get("minimumApproverCount")
            .and_then(Value::as_u64)
            .and_then(|count| u32::try_from(count).ok())
            .unwrap_or(rules.minimum_reviewers);
        rules.creator_vote_counts = policy.flag("creatorVoteCounts");
        rules.reset_on_source_push = policy.flag("resetOnSourcePush");
    }
    rules.require_linked_work_items = on(policy_type::LINKED_WORK_ITEMS).is_some();
    rules.require_comment_resolution = on(policy_type::COMMENT_RESOLUTION).is_some();
    if let Some(policy) = on(policy_type::MERGE_STRATEGY) {
        rules.limit_merge_types = true;
        rules.allow_no_fast_forward = policy.flag("allowNoFastForward");
        rules.allow_squash = policy.flag("allowSquash");
        rules.allow_rebase = policy.flag("allowRebase");
        rules.allow_rebase_merge = policy.flag("allowRebaseMerge");
    }
    rules.builds = policies
        .iter()
        .filter(|policy| policy.is(policy_type::BUILD))
        .filter_map(|policy| {
            Some(AzureBuildPolicy {
                id: policy.id?,
                display_name: policy
                    .settings
                    .get("displayName")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                is_enabled: policy.is_enabled,
                is_blocking: policy.is_blocking,
                valid_minutes: policy.settings.get("validDuration").and_then(whole_minutes),
            })
        })
        .collect();
    CodeBranchRules::AzureDevOps { policies: rules }
}

/// Azure DevOps writes them with a decimal point.
fn whole_minutes(value: &Value) -> Option<u32> {
    let minutes = value.as_f64()?.round();
    // In range, so the conversion is exact.
    (0.0..=f64::from(u32::MAX))
        .contains(&minutes)
        .then_some(minutes as u32)
}

// MARK: - Wire types

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PolicyWire {
    id: i64,
    #[serde(rename = "type")]
    kind: Option<PolicyTypeWire>,
    is_enabled: Option<bool>,
    is_blocking: Option<bool>,
    is_deleted: Option<bool>,
    settings: Option<Map<String, Value>>,
}

impl PolicyWire {
    /// `None` for one of another repository.
    fn into_policy(self, repository_id: &str) -> Option<Policy> {
        let policy = Policy {
            id: Some(self.id),
            kind: self.kind?.id?.to_lowercase(),
            is_enabled: self.is_enabled.unwrap_or(false),
            is_blocking: self.is_blocking.unwrap_or(false),
            settings: self.settings.unwrap_or_default(),
            repository_id: repository_id.to_string(),
        };
        let is_here = self.is_deleted != Some(true) && policy.scopes().next().is_some();
        is_here.then_some(policy)
    }
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
