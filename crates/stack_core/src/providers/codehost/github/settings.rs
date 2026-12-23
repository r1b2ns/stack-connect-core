//! Repository settings and classic branch protection.
//!
//! Writes take "Administration: Read and write" on a fine-grained token,
//! `repo` (or `public_repo`) on a classic one, and the admin role.

use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{json, Value};

use super::repositories::{scopes_allow_writes, visibility};
use super::{GitHub, FULL_PAGE};
use crate::providers::codehost::areas::settings::SettingsApi;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{host_message, segment, Answer, Refusals};
use crate::providers::codehost::model::count;
use crate::providers::codehost::model::repository::{CodeHostRepository, CodeRepositoryVisibility};
use crate::providers::codehost::model::settings::{
    git_hub_merge_settings_normalized, CodeBranchRules, CodeHostSettings, CodeRepositorySettings,
    CodeSettingChange, CodeSettingFlag, CodeSettingFlagValue, CodeSettingsAccess,
    GitHubBranchProtection, GitHubMergeMessage, GitHubMergeSettings, GitHubMergeTitle,
    GitHubPushRestrictions, GitHubSettings, GitHubSquashMessage, GitHubSquashTitle,
};

/// The most approvals GitHub takes.
const MAX_APPROVALS: u32 = 6;

#[async_trait::async_trait]
impl SettingsApi for GitHub {
    async fn settings(&self, repository: &CodeHostRepository) -> Result<CodeRepositorySettings> {
        let answer = self
            .http
            .get(self.repository_url(repository, "", &[])?)
            .await?;
        let wire: SettingsWire = answer.json()?;
        let is_admin = wire.has(|permissions| permissions.admin);
        let mut settings = wire.settings(answer.header("x-oauth-scopes"));
        // The rest is only readable by an admin, and none of it costs the
        // screen: a limit of the plan only marks the protection section.
        if !is_admin {
            return Ok(settings);
        }
        let protected_branch = settings
            .default_branch
            .clone()
            .filter(|_| !settings.is_archived);
        let protection = async {
            match &protected_branch {
                Some(branch) => self.protection(repository, branch).await,
                None => Ok(None),
            }
        };
        let (alerts, rulesets, protection) = tokio::join!(
            self.has_dependabot_alerts(repository),
            self.active_rulesets(repository),
            protection,
        );
        if let Ok(is_on) = alerts {
            settings.flags.push(CodeSettingFlagValue {
                flag: CodeSettingFlag::DependabotAlerts,
                is_on,
            });
        }
        if let CodeHostSettings::GitHub { settings: github } = &mut settings.host_settings {
            github.protection_needs_paid_plan =
                matches!(rulesets, Err(CodeHostError::PlanRequired))
                    || matches!(protection, Err(CodeHostError::PlanRequired));
            github.active_rulesets = rulesets.ok();
            github.default_branch_protection = protection.ok().flatten();
        }
        Ok(settings)
    }

    async fn apply_setting(
        &self,
        repository: &CodeHostRepository,
        change: &CodeSettingChange,
    ) -> Result<()> {
        match change {
            CodeSettingChange::Topics { values } => {
                let url = self.repository_url(repository, "/topics", &[])?;
                self.settings_call(Method::PUT, url, Some(&json!({ "names": values })))
                    .await?;
            }
            CodeSettingChange::Flag {
                flag: CodeSettingFlag::DependabotAlerts,
                is_on,
            } => {
                let method = if *is_on { Method::PUT } else { Method::DELETE };
                let url = self.repository_url(repository, "/vulnerability-alerts", &[])?;
                self.settings_call(method, url, None).await?;
            }
            _ => {
                let fields = patch_fields(change)?;
                let url = self.repository_url(repository, "", &[])?;
                let answer = self
                    .settings_call(Method::PATCH, url, Some(&fields))
                    .await?;
                // GitHub ignores a field it does not take.
                if let Ok(wire) = answer.json::<SettingsWire>() {
                    if !wire.has_applied(change) {
                        return Err(CodeHostError::NotApplied);
                    }
                }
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
        Ok(protection.map(|protection| CodeBranchRules::GitHub { protection }))
    }

    async fn save_branch_rules(
        &self,
        repository: &CodeHostRepository,
        rules: &CodeBranchRules,
    ) -> Result<CodeBranchRules> {
        let CodeBranchRules::GitHub { protection } = rules else {
            return Err(CodeHostError::invalid_argument(
                "these rules are of another host",
            ));
        };
        let url = self.protection_url(repository, &protection.branch)?;
        let answer = self
            .settings_call(Method::PUT, url, Some(&protection_body(protection)))
            .await?;
        // Saved: an answer that does not read is not a failure.
        Ok(match answer.json::<ProtectionWire>() {
            Ok(wire) => CodeBranchRules::GitHub {
                protection: wire.protection(&protection.branch),
            },
            Err(_) => rules.clone(),
        })
    }

    async fn remove_branch_rules(
        &self,
        repository: &CodeHostRepository,
        branch: &str,
    ) -> Result<()> {
        let url = self.protection_url(repository, branch)?;
        self.settings_call(Method::DELETE, url, None).await?;
        Ok(())
    }
}

impl GitHub {
    /// Sends a settings call; see [`settings_refusal`] for what a 403 means.
    async fn settings_call(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
    ) -> Result<Answer> {
        let answer = self.http.send_unchecked(method, url, body).await?;
        let message = host_message(&answer.body);
        self.http
            .check_write(answer, Refusals::default())
            .map_err(|error| match error {
                CodeHostError::MissingScope => settings_refusal(message),
                other => other,
            })
    }

    /// [`Self::settings_call`] as a read: `None` for a 404, which is how GitHub
    /// says that something is off.
    async fn settings_read(&self, url: Url) -> Result<Option<Answer>> {
        match self.settings_call(Method::GET, url, None).await {
            Ok(answer) => Ok(Some(answer)),
            Err(CodeHostError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn has_dependabot_alerts(&self, repository: &CodeHostRepository) -> Result<bool> {
        let url = self.repository_url(repository, "/vulnerability-alerts", &[])?;
        Ok(self.settings_read(url).await?.is_some())
    }

    async fn active_rulesets(&self, repository: &CodeHostRepository) -> Result<u32> {
        let url = self.repository_url(repository, "/rulesets", &[("per_page", FULL_PAGE)])?;
        let Some(answer) = self.settings_read(url).await? else {
            return Ok(0);
        };
        let rulesets: Vec<EnforcementWire> = answer.json()?;
        Ok(count(
            rulesets
                .iter()
                .filter(|ruleset| ruleset.enforcement.as_deref() == Some("active"))
                .count(),
        ))
    }

    async fn protection(
        &self,
        repository: &CodeHostRepository,
        branch: &str,
    ) -> Result<Option<GitHubBranchProtection>> {
        let url = self.protection_url(repository, branch)?;
        let Some(answer) = self.settings_read(url).await? else {
            return Ok(None);
        };
        let wire: ProtectionWire = answer.json()?;
        Ok(Some(wire.protection(branch)))
    }

    fn protection_url(&self, repository: &CodeHostRepository, branch: &str) -> Result<Url> {
        let path = format!("/branches/{}/protection", segment(branch));
        self.repository_url(repository, &path, &[])
    }
}

/// What a 403 means here: a limit of the plan, an archived repository, or the
/// token.
fn settings_refusal(message: Option<String>) -> CodeHostError {
    let text = message.as_deref().unwrap_or_default().to_lowercase();
    if text.contains("upgrade to") || text.contains("make this repository public") {
        CodeHostError::PlanRequired
    } else if text.contains("archived") {
        CodeHostError::Rejected {
            host_message: message,
        }
    } else {
        CodeHostError::MissingScope
    }
}

/// The fields of `PATCH /repos/{owner}/{name}` that make `change`.
fn patch_fields(change: &CodeSettingChange) -> Result<Value> {
    Ok(match change {
        CodeSettingChange::Name { value } => json!({ "name": value }),
        CodeSettingChange::Description { value } => json!({ "description": value }),
        CodeSettingChange::Homepage { value } => json!({ "homepage": value }),
        CodeSettingChange::DefaultBranch { value } => json!({ "default_branch": value }),
        CodeSettingChange::Visibility { value } => json!({
            "visibility": match value {
                CodeRepositoryVisibility::Public => "public",
                CodeRepositoryVisibility::Private => "private",
                CodeRepositoryVisibility::Internal => "internal",
            }
        }),
        CodeSettingChange::Archived { value } => json!({ "archived": value }),
        CodeSettingChange::GitHubMerge { settings } => {
            let merge = git_hub_merge_settings_normalized(settings.clone());
            json!({
                "allow_merge_commit": merge.allow_merge_commit,
                "allow_squash_merge": merge.allow_squash_merge,
                "allow_rebase_merge": merge.allow_rebase_merge,
                "squash_merge_commit_title": merge.squash_title.wire(),
                "squash_merge_commit_message": merge.squash_message.wire(),
                "merge_commit_title": merge.merge_title.wire(),
                "merge_commit_message": merge.merge_message.wire(),
            })
        }
        CodeSettingChange::Flag { flag, is_on } => flag_fields(*flag, *is_on)?,
        CodeSettingChange::Topics { .. } => {
            return Err(CodeHostError::invalid_argument("topics are not a field"))
        }
        CodeSettingChange::GitLabAccess { .. }
        | CodeSettingChange::GitLabMergeMethod { .. }
        | CodeSettingChange::GitLabSquash { .. } => {
            return Err(CodeHostError::invalid_argument(
                "this setting is of another host",
            ))
        }
    })
}

fn flag_fields(flag: CodeSettingFlag, is_on: bool) -> Result<Value> {
    let security = |feature: &str| {
        let status = if is_on { "enabled" } else { "disabled" };
        json!({ "security_and_analysis": { feature: { "status": status } } })
    };
    let field = match flag {
        CodeSettingFlag::SecretScanning => return Ok(security("secret_scanning")),
        CodeSettingFlag::PushProtection => return Ok(security("secret_scanning_push_protection")),
        CodeSettingFlag::Template => "is_template",
        CodeSettingFlag::Issues => "has_issues",
        CodeSettingFlag::Projects => "has_projects",
        CodeSettingFlag::Wiki => "has_wiki",
        CodeSettingFlag::Discussions => "has_discussions",
        CodeSettingFlag::AutoMerge => "allow_auto_merge",
        CodeSettingFlag::DeleteBranchOnMerge => "delete_branch_on_merge",
        CodeSettingFlag::SuggestUpdateBranch => "allow_update_branch",
        CodeSettingFlag::Forking => "allow_forking",
        CodeSettingFlag::WebCommitSignoff => "web_commit_signoff_required",
        CodeSettingFlag::DependabotAlerts
        | CodeSettingFlag::PipelineMustSucceed
        | CodeSettingFlag::SkippedPipelineSucceeds
        | CodeSettingFlag::AllThreadsResolved
        | CodeSettingFlag::RemoveSourceBranch
        | CodeSettingFlag::AutocloseIssues
        | CodeSettingFlag::CaseEnforcement => {
            return Err(CodeHostError::invalid_argument(
                "not a setting of a GitHub repository",
            ))
        }
    };
    Ok(json!({ field: is_on }))
}

/// The body of `PUT /protection`: GitHub wants every key, null for what is
/// off.
fn protection_body(protection: &GitHubBranchProtection) -> Value {
    let checks = protection.require_status_checks.then(|| {
        json!({
            "strict": protection.require_up_to_date,
            "contexts": protection.status_checks,
        })
    });
    let reviews = protection.require_pull_request.then(|| {
        json!({
            "dismiss_stale_reviews": protection.dismiss_stale_reviews,
            "require_code_owner_reviews": protection.require_code_owner_reviews,
            "required_approving_review_count": protection.required_approvals.min(MAX_APPROVALS),
        })
    });
    let restrictions = protection.restrictions.as_ref().map(|restrictions| {
        json!({
            "users": restrictions.users,
            "teams": restrictions.teams,
            "apps": restrictions.apps,
        })
    });
    json!({
        "enforce_admins": protection.enforce_admins,
        "required_linear_history": protection.require_linear_history,
        "allow_force_pushes": protection.allow_force_pushes,
        "allow_deletions": protection.allow_deletions,
        "required_conversation_resolution": protection.require_conversation_resolution,
        "required_status_checks": checks,
        "required_pull_request_reviews": reviews,
        "restrictions": restrictions,
    })
}

// MARK: - Wire types

/// A repository as its settings read it. An admin gets every field.
#[derive(Deserialize)]
struct SettingsWire {
    name: String,
    description: Option<String>,
    homepage: Option<String>,
    topics: Option<Vec<String>>,
    default_branch: Option<String>,
    visibility: Option<String>,
    #[serde(rename = "private")]
    is_private: Option<bool>,
    archived: Option<bool>,
    is_template: Option<bool>,
    has_issues: Option<bool>,
    has_projects: Option<bool>,
    has_wiki: Option<bool>,
    has_discussions: Option<bool>,
    allow_merge_commit: Option<bool>,
    allow_squash_merge: Option<bool>,
    allow_rebase_merge: Option<bool>,
    allow_auto_merge: Option<bool>,
    delete_branch_on_merge: Option<bool>,
    allow_update_branch: Option<bool>,
    allow_forking: Option<bool>,
    web_commit_signoff_required: Option<bool>,
    squash_merge_commit_title: Option<String>,
    squash_merge_commit_message: Option<String>,
    merge_commit_title: Option<String>,
    merge_commit_message: Option<String>,
    owner: Option<OwnerWire>,
    permissions: Option<RoleWire>,
    security_and_analysis: Option<SecurityWire>,
}

#[derive(Deserialize)]
struct OwnerWire {
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct RoleWire {
    admin: Option<bool>,
    maintain: Option<bool>,
    push: Option<bool>,
    triage: Option<bool>,
}

#[derive(Deserialize)]
struct SecurityWire {
    secret_scanning: Option<FeatureWire>,
    secret_scanning_push_protection: Option<FeatureWire>,
}

#[derive(Deserialize)]
struct FeatureWire {
    status: Option<String>,
}

#[derive(Deserialize)]
struct EnforcementWire {
    enforcement: Option<String>,
}

impl SettingsWire {
    fn has(&self, role: fn(&RoleWire) -> Option<bool>) -> bool {
        self.permissions.as_ref().and_then(role) == Some(true)
    }

    fn visibility(&self) -> CodeRepositoryVisibility {
        visibility(self.visibility.as_deref(), self.is_private)
    }

    fn is_organization(&self) -> bool {
        self.owner.as_ref().and_then(|owner| owner.kind.as_deref()) == Some("Organization")
    }

    /// The switches GitHub sent: one it did not is one the screen leaves out.
    fn flags(&self) -> Vec<CodeSettingFlagValue> {
        // Only an organization decides whether its private repositories fork.
        let can_choose_forking =
            self.is_organization() && self.visibility() != CodeRepositoryVisibility::Public;
        let feature = |feature: fn(&SecurityWire) -> Option<&FeatureWire>| {
            let feature = feature(self.security_and_analysis.as_ref()?)?;
            Some(feature.status.as_deref() == Some("enabled"))
        };
        [
            (CodeSettingFlag::Template, self.is_template),
            (CodeSettingFlag::Issues, self.has_issues),
            (CodeSettingFlag::Projects, self.has_projects),
            (CodeSettingFlag::Wiki, self.has_wiki),
            (CodeSettingFlag::Discussions, self.has_discussions),
            (CodeSettingFlag::AutoMerge, self.allow_auto_merge),
            (
                CodeSettingFlag::DeleteBranchOnMerge,
                self.delete_branch_on_merge,
            ),
            (
                CodeSettingFlag::SuggestUpdateBranch,
                self.allow_update_branch,
            ),
            (
                CodeSettingFlag::Forking,
                self.allow_forking.filter(|_| can_choose_forking),
            ),
            (
                CodeSettingFlag::WebCommitSignoff,
                self.web_commit_signoff_required,
            ),
            (
                CodeSettingFlag::SecretScanning,
                feature(|security| security.secret_scanning.as_ref()),
            ),
            (
                CodeSettingFlag::PushProtection,
                feature(|security| security.secret_scanning_push_protection.as_ref()),
            ),
        ]
        .into_iter()
        .filter_map(|(flag, is_on)| {
            Some(CodeSettingFlagValue {
                flag,
                is_on: is_on?,
            })
        })
        .collect()
    }

    fn merge(&self) -> GitHubMergeSettings {
        let default = GitHubMergeSettings::default();
        GitHubMergeSettings {
            allow_merge_commit: self.allow_merge_commit.unwrap_or(true),
            allow_squash_merge: self.allow_squash_merge.unwrap_or(true),
            allow_rebase_merge: self.allow_rebase_merge.unwrap_or(true),
            squash_title: self
                .squash_merge_commit_title
                .as_deref()
                .and_then(GitHubSquashTitle::from_wire)
                .unwrap_or(default.squash_title),
            squash_message: self
                .squash_merge_commit_message
                .as_deref()
                .and_then(GitHubSquashMessage::from_wire)
                .unwrap_or(default.squash_message),
            merge_title: self
                .merge_commit_title
                .as_deref()
                .and_then(GitHubMergeTitle::from_wire)
                .unwrap_or(default.merge_title),
            merge_message: self
                .merge_commit_message
                .as_deref()
                .and_then(GitHubMergeMessage::from_wire)
                .unwrap_or(default.merge_message),
        }
    }

    /// `scopes`: what a classic token answers with. A fine-grained one says
    /// nothing: the write decides.
    fn settings(&self, scopes: Option<&str>) -> CodeRepositorySettings {
        let is_public = self.visibility() == CodeRepositoryVisibility::Public;
        let is_not_admin = self.permissions.as_ref().and_then(|role| role.admin) == Some(false);
        let access = if is_not_admin {
            CodeSettingsAccess::NotAdmin
        } else if scopes.is_some_and(|scopes| !scopes_allow_writes(scopes, is_public)) {
            CodeSettingsAccess::ReadOnlyToken
        } else {
            CodeSettingsAccess::CanEdit
        };
        CodeRepositorySettings {
            name: self.name.clone(),
            description: Some(self.description.clone().unwrap_or_default()),
            homepage: Some(self.homepage.clone().unwrap_or_default()),
            topics: Some(self.topics.clone().unwrap_or_default()),
            default_branch: self.default_branch.clone(),
            visibility: Some(self.visibility()),
            is_archived: self.archived.unwrap_or(false),
            role_name: self.role_name().map(str::to_string),
            access,
            denied_permissions: Vec::new(),
            can_archive: true,
            flags: self.flags(),
            host_settings: CodeHostSettings::GitHub {
                settings: GitHubSettings {
                    merge: self.merge(),
                    is_organization_owned: self.is_organization(),
                    active_rulesets: None,
                    default_branch_protection: None,
                    protection_needs_paid_plan: false,
                },
            },
        }
    }

    fn role_name(&self) -> Option<&'static str> {
        self.permissions.as_ref()?;
        Some(if self.has(|role| role.admin) {
            "Admin"
        } else if self.has(|role| role.maintain) {
            "Maintain"
        } else if self.has(|role| role.push) {
            "Write"
        } else if self.has(|role| role.triage) {
            "Triage"
        } else {
            "Read"
        })
    }

    /// Whether the answer of a write has the new value. What the answer does
    /// not say counts as applied.
    fn has_applied(&self, change: &CodeSettingChange) -> bool {
        match change {
            CodeSettingChange::Flag { flag, is_on } => self
                .flags()
                .iter()
                .find(|value| value.flag == *flag)
                .is_none_or(|value| value.is_on == *is_on),
            CodeSettingChange::Archived { value } => {
                self.archived.is_none_or(|archived| archived == *value)
            }
            CodeSettingChange::Visibility { value } => {
                self.visibility.is_none() || self.visibility() == *value
            }
            _ => true,
        }
    }
}

#[derive(Deserialize)]
struct ProtectionWire {
    required_status_checks: Option<ChecksWire>,
    enforce_admins: Option<EnabledWire>,
    required_pull_request_reviews: Option<RequiredReviewsWire>,
    restrictions: Option<RestrictionsWire>,
    required_linear_history: Option<EnabledWire>,
    allow_force_pushes: Option<EnabledWire>,
    allow_deletions: Option<EnabledWire>,
    required_conversation_resolution: Option<EnabledWire>,
}

#[derive(Deserialize)]
struct EnabledWire {
    enabled: Option<bool>,
}

#[derive(Deserialize)]
struct ChecksWire {
    strict: Option<bool>,
    contexts: Option<Vec<String>>,
    checks: Option<Vec<CheckWire>>,
}

#[derive(Deserialize)]
struct CheckWire {
    context: String,
}

#[derive(Deserialize)]
struct RequiredReviewsWire {
    dismiss_stale_reviews: Option<bool>,
    require_code_owner_reviews: Option<bool>,
    required_approving_review_count: Option<u32>,
}

#[derive(Deserialize)]
struct RestrictionsWire {
    users: Option<Vec<NamedWire>>,
    teams: Option<Vec<NamedWire>>,
    apps: Option<Vec<NamedWire>>,
}

#[derive(Deserialize)]
struct NamedWire {
    login: Option<String>,
    slug: Option<String>,
}

impl ProtectionWire {
    fn protection(self, branch: &str) -> GitHubBranchProtection {
        let is_on = |switch: Option<EnabledWire>| switch.and_then(|s| s.enabled).unwrap_or(false);
        let reviews = self.required_pull_request_reviews;
        let checks = self.required_status_checks;
        let names = |people: Option<Vec<NamedWire>>, name: fn(NamedWire) -> Option<String>| {
            people
                .unwrap_or_default()
                .into_iter()
                .filter_map(name)
                .collect()
        };
        GitHubBranchProtection {
            branch: branch.to_string(),
            require_pull_request: reviews.is_some(),
            required_approvals: reviews
                .as_ref()
                .and_then(|reviews| reviews.required_approving_review_count)
                .unwrap_or(0)
                .min(MAX_APPROVALS),
            dismiss_stale_reviews: reviews
                .as_ref()
                .and_then(|reviews| reviews.dismiss_stale_reviews)
                .unwrap_or(false),
            require_code_owner_reviews: reviews
                .as_ref()
                .and_then(|reviews| reviews.require_code_owner_reviews)
                .unwrap_or(false),
            require_status_checks: checks.is_some(),
            require_up_to_date: checks
                .as_ref()
                .and_then(|checks| checks.strict)
                .unwrap_or(false),
            status_checks: checks.map(ChecksWire::names).unwrap_or_default(),
            require_conversation_resolution: is_on(self.required_conversation_resolution),
            require_linear_history: is_on(self.required_linear_history),
            allow_force_pushes: is_on(self.allow_force_pushes),
            allow_deletions: is_on(self.allow_deletions),
            enforce_admins: is_on(self.enforce_admins),
            restrictions: self
                .restrictions
                .map(|restrictions| GitHubPushRestrictions {
                    users: names(restrictions.users, |person| person.login),
                    teams: names(restrictions.teams, |team| team.slug),
                    apps: names(restrictions.apps, |app| app.slug),
                }),
        }
    }
}

impl ChecksWire {
    /// `contexts` is the older field.
    fn names(self) -> Vec<String> {
        match self.contexts {
            Some(contexts) if !contexts.is_empty() => contexts,
            _ => self
                .checks
                .unwrap_or_default()
                .into_iter()
                .map(|check| check.context)
                .collect(),
        }
    }
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
