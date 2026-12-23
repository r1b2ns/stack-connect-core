//! Project settings and protected branches.
//!
//! A change takes the `api` scope and the Maintainer role; archiving takes
//! the Owner role.

use reqwest::{Method, Url};
use serde::de::IgnoredAny;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::repositories::{scopes_allow_writes, visibility, Permissions, MAINTAINER, OWNER};
use super::{GitLab, FULL_PAGE};
use crate::logging::{self, target};
use crate::providers::codehost::areas::settings::SettingsApi;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{host_message, segment, Answer, Refusals, MAX_PAGES};
use crate::providers::codehost::model::count;
use crate::providers::codehost::model::repository::{CodeHostRepository, CodeRepositoryVisibility};
use crate::providers::codehost::model::settings::{
    CodeBranchRules, CodeHostSettings, CodeRepositorySettings, CodeSettingChange, CodeSettingFlag,
    CodeSettingFlagValue, CodeSettingsAccess, GitLabAccessLevel, GitLabBranchAccess, GitLabFeature,
    GitLabFeatureAccess, GitLabMergeMethod, GitLabProtectedBranch, GitLabSettings,
    GitLabSquashOption,
};

/// The flags GitLab has and the field of each.
const FLAGS: [(CodeSettingFlag, &str); 5] = [
    (
        CodeSettingFlag::PipelineMustSucceed,
        "only_allow_merge_if_pipeline_succeeds",
    ),
    (
        CodeSettingFlag::SkippedPipelineSucceeds,
        "allow_merge_on_skipped_pipeline",
    ),
    (
        CodeSettingFlag::AllThreadsResolved,
        "only_allow_merge_if_all_discussions_are_resolved",
    ),
    (
        CodeSettingFlag::RemoveSourceBranch,
        "remove_source_branch_after_merge",
    ),
    (
        CodeSettingFlag::AutocloseIssues,
        "autoclose_referenced_issues",
    ),
];

#[async_trait::async_trait]
impl SettingsApi for GitLab {
    async fn settings(&self, repository: &CodeHostRepository) -> Result<CodeRepositorySettings> {
        let url = self.project_url(repository, "", &[])?;
        let project: ProjectWire = self.http.get_json(url).await?;
        // None of the rest costs the screen.
        let (scopes, branches, approval_rules) = tokio::join!(
            self.token_scopes(),
            self.protected_branches(repository),
            self.approval_rules(repository),
        );
        let level = project.level();
        let access = if scopes.is_some_and(|scopes| !scopes_allow_writes(&scopes)) {
            CodeSettingsAccess::ReadOnlyToken
        } else if level.is_some_and(|level| level < MAINTAINER) {
            CodeSettingsAccess::NotAdmin
        } else {
            // Without a level (an administrator who is not a member) the
            // write decides.
            CodeSettingsAccess::CanEdit
        };
        // Below Maintainer the refusal is about the role, not the plan.
        let is_refused = matches!(
            approval_rules,
            Err(CodeHostError::NotFound | CodeHostError::MissingScope)
        );
        let approvals_need_paid_plan = is_refused && level.is_none_or(|level| level >= MAINTAINER);
        Ok(project.into_settings(
            access,
            GitLabRules {
                protected_branches: branches.ok(),
                approval_rules: approval_rules.ok(),
                approvals_need_paid_plan,
            },
        ))
    }

    async fn apply_setting(
        &self,
        repository: &CodeHostRepository,
        change: &CodeSettingChange,
    ) -> Result<()> {
        if let CodeSettingChange::Archived { value } = change {
            let path = if *value { "/archive" } else { "/unarchive" };
            let url = self.project_url(repository, path, &[])?;
            self.settings_call(Method::POST, url, None).await?;
            return Ok(());
        }
        let (field, value) = put_field(change)?;
        let mut body = Map::new();
        body.insert(field.clone(), value.clone());
        let url = self.project_url(repository, "", &[])?;
        let answer = self
            .settings_call(Method::PUT, url, Some(&body.into()))
            .await?;
        // A group or the instance may keep the old value of these; the texts
        // come back tidied up.
        let is_text = matches!(
            change,
            CodeSettingChange::Name { .. }
                | CodeSettingChange::Description { .. }
                | CodeSettingChange::Topics { .. }
        );
        if let Ok(project) = answer.json::<Map<String, Value>>() {
            let now = project.get(&field).filter(|now| !now.is_null());
            if !is_text && now.is_some_and(|now| *now != value) {
                return Err(CodeHostError::NotApplied);
            }
        }
        Ok(())
    }

    async fn branch_rules(
        &self,
        repository: &CodeHostRepository,
        branch: &str,
    ) -> Result<Option<CodeBranchRules>> {
        let protection = self.protection(repository, branch).await?;
        Ok(protection.map(|protection| CodeBranchRules::GitLab {
            branch: protection.into_branch(),
        }))
    }

    /// GitLab changes the roles of a protected branch only by the ids of its
    /// entries: it is unprotected and protected again. What the app does not
    /// show (the people, groups and deploy keys allowed besides the role, the
    /// code owners' approval) is kept, and the old rules come back when GitLab
    /// does not take the new ones.
    async fn save_branch_rules(
        &self,
        repository: &CodeHostRepository,
        rules: &CodeBranchRules,
    ) -> Result<CodeBranchRules> {
        let CodeBranchRules::GitLab { branch } = rules else {
            return Err(CodeHostError::invalid_argument(
                "these rules are of another host",
            ));
        };
        let current = self.protection(repository, &branch.name).await?;
        if current.is_some() {
            self.remove_branch_rules(repository, &branch.name).await?;
        }
        let wanted = protect_body(branch, current.as_ref());
        match self.protect(repository, &wanted).await {
            Ok(answer) => Ok(CodeBranchRules::GitLab {
                branch: answer
                    .json::<ProtectedBranchWire>()
                    .map_or_else(|_| branch.clone(), ProtectedBranchWire::into_branch),
            }),
            Err(error) => {
                if let Some(current) = current {
                    let before = protect_body(&current.branch(), Some(&current));
                    if self.protect(repository, &before).await.is_err() {
                        logging::error(target::CODE_HOST, || {
                            "gitlab: a branch lost its protection: neither its new rules nor \
                             the old ones were taken"
                                .to_string()
                        });
                    }
                }
                Err(error)
            }
        }
    }

    async fn remove_branch_rules(
        &self,
        repository: &CodeHostRepository,
        branch: &str,
    ) -> Result<()> {
        let url = self.project_url(repository, &protection_path(branch), &[])?;
        self.settings_call(Method::DELETE, url, None).await?;
        Ok(())
    }
}

impl GitLab {
    async fn protected_branches(
        &self,
        repository: &CodeHostRepository,
    ) -> Result<Vec<GitLabProtectedBranch>> {
        let query = [("per_page", FULL_PAGE)];
        let url = self.project_url(repository, "/protected_branches", &query)?;
        let branches: Vec<ProtectedBranchWire> = self.http.get_all(url, MAX_PAGES).await?;
        Ok(branches
            .into_iter()
            .map(ProtectedBranchWire::into_branch)
            .collect())
    }

    /// How many approval rules there are. A paid feature.
    async fn approval_rules(&self, repository: &CodeHostRepository) -> Result<u32> {
        let query = [("per_page", FULL_PAGE)];
        let url = self.project_url(repository, "/approval_rules", &query)?;
        let rules: Vec<IgnoredAny> = self.http.get_json(url).await?;
        Ok(count(rules.len()))
    }

    async fn protection(
        &self,
        repository: &CodeHostRepository,
        branch: &str,
    ) -> Result<Option<ProtectedBranchWire>> {
        let url = self.project_url(repository, &protection_path(branch), &[])?;
        match self.settings_call(Method::GET, url, None).await {
            Ok(answer) => answer.json().map(Some),
            Err(CodeHostError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn protect(&self, repository: &CodeHostRepository, body: &Value) -> Result<Answer> {
        let url = self.project_url(repository, "/protected_branches", &[])?;
        self.settings_call(Method::POST, url, Some(body)).await
    }

    /// A call about the settings: a 403 is about the token's scope or the
    /// person's role, and only its text tells which.
    async fn settings_call(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
    ) -> Result<Answer> {
        let answer = self.http.send_unchecked(method, url, body).await?;
        if answer.status.as_u16() == 403 {
            // `error` is where the scope is named, `message` the rest.
            let is_scope = String::from_utf8_lossy(&answer.body).contains("insufficient_scope")
                || host_message(&answer.body).is_some_and(|text| text.contains("scope"));
            return Err(if is_scope {
                CodeHostError::MissingScope
            } else {
                CodeHostError::NotAdmin
            });
        }
        self.http.check_write(answer, Refusals::default())
    }
}

fn protection_path(branch: &str) -> String {
    format!("/protected_branches/{}", segment(branch))
}

/// The field of the project `change` is, and its value.
fn put_field(change: &CodeSettingChange) -> Result<(String, Value)> {
    let (field, value) = match change {
        CodeSettingChange::Name { value } => ("name", json!(value)),
        CodeSettingChange::Description { value } => ("description", json!(value)),
        CodeSettingChange::Topics { values } => ("topics", json!(values)),
        CodeSettingChange::DefaultBranch { value } => ("default_branch", json!(value)),
        CodeSettingChange::Visibility { value } => {
            let word = match value {
                CodeRepositoryVisibility::Public => "public",
                CodeRepositoryVisibility::Private => "private",
                CodeRepositoryVisibility::Internal => "internal",
            };
            ("visibility", json!(word))
        }
        CodeSettingChange::GitLabAccess { feature, level } => {
            return Ok((access_field(*feature), json!(level.wire())));
        }
        CodeSettingChange::GitLabMergeMethod { method } => ("merge_method", json!(method.wire())),
        CodeSettingChange::GitLabSquash { option } => ("squash_option", json!(option.wire())),
        CodeSettingChange::Flag { flag, is_on } => {
            let field = FLAGS
                .iter()
                .find(|(known, _)| known == flag)
                .map(|(_, field)| *field)
                .ok_or_else(another_hosts)?;
            (field, json!(is_on))
        }
        CodeSettingChange::Homepage { .. }
        | CodeSettingChange::Archived { .. }
        | CodeSettingChange::GitHubMerge { .. } => return Err(another_hosts()),
    };
    Ok((field.to_string(), value))
}

fn another_hosts() -> CodeHostError {
    CodeHostError::invalid_argument("this setting is of another host")
}

/// `issues_access_level`.
fn access_field(feature: GitLabFeature) -> String {
    format!("{}_access_level", feature.wire())
}

fn role_name(level: i64) -> &'static str {
    match level {
        50.. => "Owner",
        40..=49 => "Maintainer",
        30..=39 => "Developer",
        20..=29 => "Reporter",
        15..=19 => "Planner",
        _ => "Guest",
    }
}

// MARK: - Wire types

/// What is read besides the project itself.
struct GitLabRules {
    protected_branches: Option<Vec<GitLabProtectedBranch>>,
    approval_rules: Option<u32>,
    approvals_need_paid_plan: bool,
}

#[derive(Deserialize)]
struct ProjectWire {
    name: String,
    description: Option<String>,
    topics: Option<Vec<String>>,
    default_branch: Option<String>,
    visibility: Option<String>,
    archived: Option<bool>,
    merge_method: Option<String>,
    squash_option: Option<String>,
    permissions: Option<Permissions>,
    /// The flags and the access of each feature are among them.
    #[serde(flatten)]
    fields: Map<String, Value>,
}

impl ProjectWire {
    fn level(&self) -> Option<i64> {
        self.permissions.as_ref().and_then(Permissions::level)
    }

    /// The features this server has: an older one lacks some.
    fn features(&self) -> Vec<GitLabFeatureAccess> {
        GitLabFeature::ALL
            .into_iter()
            .filter_map(|feature| {
                let level = self.fields.get(&access_field(feature))?.as_str()?;
                Some(GitLabFeatureAccess {
                    feature,
                    level: GitLabAccessLevel::from_wire(level)?,
                })
            })
            .collect()
    }

    fn into_settings(
        self,
        access: CodeSettingsAccess,
        rules: GitLabRules,
    ) -> CodeRepositorySettings {
        let level = self.level().filter(|level| *level > 0);
        let flags = FLAGS
            .into_iter()
            .filter_map(|(flag, field)| {
                let is_on = self.fields.get(field)?.as_bool()?;
                Some(CodeSettingFlagValue { flag, is_on })
            })
            .collect();
        let settings = GitLabSettings {
            features: self.features(),
            merge_method: self
                .merge_method
                .as_deref()
                .and_then(GitLabMergeMethod::from_wire)
                .unwrap_or(GitLabMergeMethod::Merge),
            squash_option: self
                .squash_option
                .as_deref()
                .and_then(GitLabSquashOption::from_wire)
                .unwrap_or(GitLabSquashOption::DefaultOff),
            protected_branches: rules.protected_branches,
            approval_rules: rules.approval_rules,
            approvals_need_paid_plan: rules.approvals_need_paid_plan,
        };
        CodeRepositorySettings {
            visibility: Some(visibility(self.visibility.as_deref())),
            name: self.name,
            description: Some(self.description.unwrap_or_default()),
            homepage: None,
            topics: Some(self.topics.unwrap_or_default()),
            default_branch: self.default_branch,
            is_archived: self.archived.unwrap_or(false),
            role_name: level.map(|level| role_name(level).to_string()),
            access,
            denied_permissions: Vec::new(),
            can_archive: level.is_some_and(|level| level >= OWNER),
            flags,
            host_settings: CodeHostSettings::GitLab { settings },
        }
    }
}

#[derive(Deserialize)]
struct ProtectedBranchWire {
    name: String,
    push_access_levels: Option<Vec<AccessWire>>,
    merge_access_levels: Option<Vec<AccessWire>>,
    unprotect_access_levels: Option<Vec<AccessWire>>,
    allow_force_push: Option<bool>,
    code_owner_approval_required: Option<bool>,
}

/// Who may do something: a role, or one person, group or deploy key.
#[derive(Deserialize)]
struct AccessWire {
    access_level: Option<i64>,
    user_id: Option<i64>,
    group_id: Option<i64>,
    deploy_key_id: Option<i64>,
}

impl AccessWire {
    /// Someone allowed besides the role, as a save names them.
    fn grant(&self) -> Option<Value> {
        [
            ("user_id", self.user_id),
            ("group_id", self.group_id),
            ("deploy_key_id", self.deploy_key_id),
        ]
        .into_iter()
        .find_map(|(field, id)| Some(json!({ field: id? })))
    }
}

/// The lowest role allowed.
fn lowest_role(entries: Option<&Vec<AccessWire>>) -> Option<i64> {
    entries?
        .iter()
        .filter(|entry| entry.grant().is_none())
        .filter_map(|entry| entry.access_level)
        .min()
}

fn grants(entries: Option<&Vec<AccessWire>>) -> Vec<Value> {
    entries
        .into_iter()
        .flatten()
        .filter_map(AccessWire::grant)
        .collect()
}

/// The role as the app offers it.
fn branch_access(role: Option<i64>) -> GitLabBranchAccess {
    match role {
        None | Some(..=0) => GitLabBranchAccess::NoOne,
        Some(1..=39) => GitLabBranchAccess::Developers,
        Some(40..=59) => GitLabBranchAccess::Maintainers,
        Some(60..) => GitLabBranchAccess::Admins,
    }
}

fn role(access: GitLabBranchAccess) -> i64 {
    match access {
        GitLabBranchAccess::NoOne => 0,
        GitLabBranchAccess::Developers => 30,
        GitLabBranchAccess::Maintainers => MAINTAINER,
        GitLabBranchAccess::Admins => 60,
    }
}

impl ProtectedBranchWire {
    fn branch(&self) -> GitLabProtectedBranch {
        GitLabProtectedBranch {
            name: self.name.clone(),
            push_access: branch_access(lowest_role(self.push_access_levels.as_ref())),
            merge_access: branch_access(lowest_role(self.merge_access_levels.as_ref())),
            allow_force_push: self.allow_force_push.unwrap_or(false),
        }
    }

    fn into_branch(self) -> GitLabProtectedBranch {
        self.branch()
    }
}

/// What protects `branch`, with what `current` has that the app does not show.
fn protect_body(branch: &GitLabProtectedBranch, current: Option<&ProtectedBranchWire>) -> Value {
    let mut body = json!({
        "name": branch.name,
        "push_access_level": role(branch.push_access),
        "merge_access_level": role(branch.merge_access),
        "allow_force_push": branch.allow_force_push,
    });
    let Some(current) = current else { return body };
    for (field, entries) in [
        ("allowed_to_push", &current.push_access_levels),
        ("allowed_to_merge", &current.merge_access_levels),
        ("allowed_to_unprotect", &current.unprotect_access_levels),
    ] {
        let grants = grants(entries.as_ref());
        if !grants.is_empty() {
            body[field] = grants.into();
        }
    }
    // Maintainers may unprotect a branch unless it says otherwise.
    if let Some(role) = lowest_role(current.unprotect_access_levels.as_ref()) {
        if role != MAINTAINER {
            body["unprotect_access_level"] = role.into();
        }
    }
    if current.code_owner_approval_required == Some(true) {
        body["code_owner_approval_required"] = true.into();
    }
    body
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
