//! Repository settings and branch rules. What every host has is on
//! [`CodeRepositorySettings`]; what one host has hangs off
//! [`CodeHostSettings`].

use super::repository::CodeRepositoryVisibility;

/// Whether the person can change the settings with this token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeSettingsAccess {
    /// They can, or the host cannot tell before a write.
    CanEdit,
    ReadOnlyToken,
    /// Their role does not allow it.
    NotAdmin,
}

/// A permission some settings need besides the access above, when the host
/// tells up front (Azure DevOps).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeSettingsPermission {
    Rename,
    EditPolicies,
    /// Disable or enable the repository.
    Disable,
}

/// A setting that is on or off, saved by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeSettingFlag {
    /// GitHub.
    Template,
    /// GitHub.
    Issues,
    /// GitHub.
    Projects,
    /// GitHub.
    Wiki,
    /// GitHub. It may ignore the change: see
    /// [`CodeHostError::NotApplied`](crate::providers::codehost::error::CodeHostError::NotApplied).
    Discussions,
    /// GitHub.
    AutoMerge,
    /// GitHub.
    DeleteBranchOnMerge,
    /// GitHub.
    SuggestUpdateBranch,
    /// GitHub.
    Forking,
    /// GitHub.
    WebCommitSignoff,
    /// GitHub.
    DependabotAlerts,
    /// GitHub.
    SecretScanning,
    /// GitHub.
    PushProtection,
    /// GitLab.
    PipelineMustSucceed,
    /// GitLab.
    SkippedPipelineSucceeds,
    /// GitLab.
    AllThreadsResolved,
    /// GitLab.
    RemoveSourceBranch,
    /// GitLab.
    AutocloseIssues,
    /// Azure DevOps.
    CaseEnforcement,
}

/// A flag this repository has, and its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct CodeSettingFlagValue {
    pub flag: CodeSettingFlag,
    pub is_on: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeRepositorySettings {
    pub name: String,
    /// `None` where the host has none (Azure DevOps).
    pub description: Option<String>,
    /// GitHub: the website.
    pub homepage: Option<String>,
    /// `None` where the host has none (Azure DevOps).
    pub topics: Option<Vec<String>>,
    pub default_branch: Option<String>,
    /// `None` where it is the project's (Azure DevOps).
    pub visibility: Option<CodeRepositoryVisibility>,
    /// Archived, or disabled on Azure DevOps.
    pub is_archived: bool,
    /// As the host names it (`Admin`, `Maintainer`).
    pub role_name: Option<String>,
    pub access: CodeSettingsAccess,
    /// What the person cannot change though `access` allows editing (Azure
    /// DevOps).
    pub denied_permissions: Vec<CodeSettingsPermission>,
    pub can_archive: bool,
    /// A flag that is missing is not this repository's: do not show it.
    pub flags: Vec<CodeSettingFlagValue>,
    pub host_settings: CodeHostSettings,
}

/// What only one host has. Append only.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum CodeHostSettings {
    GitHub { settings: GitHubSettings },
    GitLab { settings: GitLabSettings },
    AzureDevOps { settings: AzureSettings },
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GitHubSettings {
    pub merge: GitHubMergeSettings,
    /// Owned by an organization: "Allow forking" applies.
    pub is_organization_owned: bool,
    /// `None` when it could not be read.
    pub active_rulesets: Option<u32>,
    /// `None` when the branch has none, or it could not be read.
    pub default_branch_protection: Option<GitHubBranchProtection>,
    /// A private repository on the free plan has no branch protection: a
    /// limit of the plan, not a permission.
    pub protection_needs_paid_plan: bool,
}

/// The merge methods a repository allows and the wording of their commits.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GitHubMergeSettings {
    pub allow_merge_commit: bool,
    pub allow_squash_merge: bool,
    pub allow_rebase_merge: bool,
    pub squash_title: GitHubSquashTitle,
    pub squash_message: GitHubSquashMessage,
    pub merge_title: GitHubMergeTitle,
    pub merge_message: GitHubMergeMessage,
}

impl Default for GitHubMergeSettings {
    fn default() -> Self {
        Self {
            allow_merge_commit: true,
            allow_squash_merge: true,
            allow_rebase_merge: true,
            squash_title: GitHubSquashTitle::CommitOrPullRequestTitle,
            squash_message: GitHubSquashMessage::CommitMessages,
            merge_title: GitHubMergeTitle::MergeMessage,
            merge_message: GitHubMergeMessage::PullRequestTitle,
        }
    }
}

/// `settings` with a combination of titles and messages GitHub accepts.
/// Applied when saving too; a screen uses it to show what will be saved.
#[uniffi::export]
pub fn git_hub_merge_settings_normalized(settings: GitHubMergeSettings) -> GitHubMergeSettings {
    let mut settings = settings;
    if settings.squash_title == GitHubSquashTitle::CommitOrPullRequestTitle {
        settings.squash_message = GitHubSquashMessage::CommitMessages;
    }
    match settings.merge_title {
        GitHubMergeTitle::MergeMessage => {
            settings.merge_message = GitHubMergeMessage::PullRequestTitle;
        }
        GitHubMergeTitle::PullRequestTitle => {
            if settings.merge_message == GitHubMergeMessage::PullRequestTitle {
                settings.merge_message = GitHubMergeMessage::PullRequestBody;
            }
        }
    }
    settings
}

macro_rules! wire_enum {
    ($(#[$doc:meta])* $name:ident {
        $($(#[$variant_doc:meta])* $variant:ident = $wire:literal),+ $(,)?
    }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
        pub enum $name { $($(#[$variant_doc])* $variant),+ }

        impl $name {
            /// The host's word for it.
            pub(crate) fn wire(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }

            pub(crate) fn from_wire(text: &str) -> Option<Self> {
                match text { $($wire => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

wire_enum!(GitHubSquashTitle {
    PullRequestTitle = "PR_TITLE",
    CommitOrPullRequestTitle = "COMMIT_OR_PR_TITLE",
});
wire_enum!(GitHubSquashMessage {
    PullRequestBody = "PR_BODY",
    CommitMessages = "COMMIT_MESSAGES",
    Blank = "BLANK",
});
wire_enum!(GitHubMergeTitle {
    PullRequestTitle = "PR_TITLE",
    MergeMessage = "MERGE_MESSAGE",
});
wire_enum!(GitHubMergeMessage {
    PullRequestBody = "PR_BODY",
    PullRequestTitle = "PR_TITLE",
    Blank = "BLANK",
});

/// Classic branch protection.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GitHubBranchProtection {
    pub branch: String,
    #[uniffi(default = true)]
    pub require_pull_request: bool,
    /// From 0 to 6.
    #[uniffi(default = 1)]
    pub required_approvals: u32,
    #[uniffi(default = false)]
    pub dismiss_stale_reviews: bool,
    #[uniffi(default = false)]
    pub require_code_owner_reviews: bool,
    #[uniffi(default = false)]
    pub require_status_checks: bool,
    #[uniffi(default = [])]
    pub status_checks: Vec<String>,
    /// The branch must be up to date before merging.
    #[uniffi(default = false)]
    pub require_up_to_date: bool,
    #[uniffi(default = false)]
    pub require_conversation_resolution: bool,
    #[uniffi(default = false)]
    pub require_linear_history: bool,
    #[uniffi(default = false)]
    pub allow_force_pushes: bool,
    #[uniffi(default = false)]
    pub allow_deletions: bool,
    #[uniffi(default = false)]
    pub enforce_admins: bool,
    /// Who may push, as read: send it back so a save does not drop it.
    #[uniffi(default = None)]
    pub restrictions: Option<GitHubPushRestrictions>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct GitHubPushRestrictions {
    pub users: Vec<String>,
    pub teams: Vec<String>,
    pub apps: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GitLabSettings {
    /// Who can use each feature, for those the server has.
    pub features: Vec<GitLabFeatureAccess>,
    pub merge_method: GitLabMergeMethod,
    pub squash_option: GitLabSquashOption,
    /// `None` when they could not be read (it takes the Maintainer role).
    pub protected_branches: Option<Vec<GitLabProtectedBranch>>,
    /// How many approval rules there are; `None` when it could not be read.
    pub approval_rules: Option<u32>,
    /// Approval rules are a paid feature this project does not have.
    pub approvals_need_paid_plan: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct GitLabFeatureAccess {
    pub feature: GitLabFeature,
    pub level: GitLabAccessLevel,
}

/// A feature of a project with an access of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum GitLabFeature {
    Issues,
    MergeRequests,
    Wiki,
    /// CI/CD.
    Builds,
    ContainerRegistry,
    PackageRegistry,
}

impl GitLabFeature {
    /// In the order a screen lists them.
    pub(crate) const ALL: [Self; 6] = [
        Self::Issues,
        Self::MergeRequests,
        Self::Wiki,
        Self::Builds,
        Self::ContainerRegistry,
        Self::PackageRegistry,
    ];

    /// GitLab's word for it.
    pub(crate) fn wire(self) -> &'static str {
        match self {
            Self::Issues => "issues",
            Self::MergeRequests => "merge_requests",
            Self::Wiki => "wiki",
            Self::Builds => "builds",
            Self::ContainerRegistry => "container_registry",
            Self::PackageRegistry => "package_registry",
        }
    }
}

wire_enum!(GitLabAccessLevel {
    /// Everyone who can see the project.
    Enabled = "enabled",
    /// Its members only.
    Private = "private",
    Disabled = "disabled",
});
wire_enum!(GitLabMergeMethod {
    Merge = "merge",
    /// Rebased first, then a merge commit.
    RebaseMerge = "rebase_merge",
    FastForward = "ff",
});
wire_enum!(GitLabSquashOption {
    Never = "never",
    /// Allowed, off by default.
    DefaultOff = "default_off",
    /// Encouraged: on by default.
    DefaultOn = "default_on",
    Always = "always",
});

/// The lowest role that may do something to a protected branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum GitLabBranchAccess {
    NoOne,
    Developers,
    Maintainers,
    /// The server's administrators: show it, never offer it.
    Admins,
}

/// A protected branch. The people, groups and deploy keys allowed besides the
/// role are not here; saving keeps them.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GitLabProtectedBranch {
    /// A name or a pattern, where a star stands for any text.
    pub name: String,
    pub push_access: GitLabBranchAccess,
    pub merge_access: GitLabBranchAccess,
    #[uniffi(default = false)]
    pub allow_force_push: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AzureSettings {
    /// The branches with policies of their own; `None` when they could not be
    /// read.
    pub branch_policies: Option<Vec<AzureBranchPolicyCount>>,
    /// The largest file a push may have; `None` without a limit.
    pub maximum_file_size_bytes: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct AzureBranchPolicyCount {
    pub branch: String,
    /// How many are on.
    pub count: u32,
}

/// The most reviewers a policy can ask for.
#[cfg(test)]
pub(crate) const MAX_AZURE_REVIEWERS: u32 = 10;

/// The policies of a branch. Those a person made on the host's page and that
/// are not here (a required reviewer, a status) stay as they are.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AzureBranchPolicies {
    pub branch: String,
    #[uniffi(default = false)]
    pub require_minimum_reviewers: bool,
    /// From 1 to 10.
    #[uniffi(default = 2)]
    pub minimum_reviewers: u32,
    /// Who opened the pull request may approve it.
    #[uniffi(default = false)]
    pub creator_vote_counts: bool,
    /// New commits take the votes back.
    #[uniffi(default = false)]
    pub reset_on_source_push: bool,
    #[uniffi(default = false)]
    pub require_linked_work_items: bool,
    #[uniffi(default = false)]
    pub require_comment_resolution: bool,
    /// Only the merge types below are allowed; at least one has to be.
    #[uniffi(default = false)]
    pub limit_merge_types: bool,
    #[uniffi(default = true)]
    pub allow_no_fast_forward: bool,
    #[uniffi(default = true)]
    pub allow_squash: bool,
    #[uniffi(default = true)]
    pub allow_rebase: bool,
    #[uniffi(default = true)]
    pub allow_rebase_merge: bool,
    /// The builds that validate a pull request, as read. A save turns them on
    /// or off and makes them required or not; one it does not list stays.
    #[uniffi(default = [])]
    pub builds: Vec<AzureBuildPolicy>,
}

#[cfg(test)]
impl AzureBranchPolicies {
    /// Of a branch without any.
    pub(crate) fn of(branch: String) -> Self {
        Self {
            branch,
            require_minimum_reviewers: false,
            minimum_reviewers: 2,
            creator_vote_counts: false,
            reset_on_source_push: false,
            require_linked_work_items: false,
            require_comment_resolution: false,
            limit_merge_types: false,
            allow_no_fast_forward: true,
            allow_squash: true,
            allow_rebase: true,
            allow_rebase_merge: true,
            builds: Vec::new(),
        }
    }
}

/// A build a pull request has to pass. Its pipeline is chosen on the host's
/// page.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AzureBuildPolicy {
    pub id: i64,
    pub display_name: Option<String>,
    pub is_enabled: bool,
    /// Required; else it only informs.
    pub is_blocking: bool,
    /// How long a build that passed counts; 0 for ever.
    pub valid_minutes: Option<u32>,
}

/// The rules of one branch, per host. Append only.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum CodeBranchRules {
    GitHub { protection: GitHubBranchProtection },
    GitLab { branch: GitLabProtectedBranch },
    AzureDevOps { policies: AzureBranchPolicies },
}

/// One change, saved by itself. Append only.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum CodeSettingChange {
    Name {
        value: String,
    },
    Description {
        value: String,
    },
    Homepage {
        value: String,
    },
    /// Replaces the whole list.
    Topics {
        values: Vec<String>,
    },
    DefaultBranch {
        value: String,
    },
    Visibility {
        value: CodeRepositoryVisibility,
    },
    /// Archive, or disable on Azure DevOps.
    Archived {
        value: bool,
    },
    Flag {
        flag: CodeSettingFlag,
        is_on: bool,
    },
    /// The merge methods and their wording, as one save.
    GitHubMerge {
        settings: GitHubMergeSettings,
    },
    GitLabAccess {
        feature: GitLabFeature,
        level: GitLabAccessLevel,
    },
    GitLabMergeMethod {
        method: GitLabMergeMethod,
    },
    GitLabSquash {
        option: GitLabSquashOption,
    },
}

/// `settings` after `change`, without asking the host: what a screen shows
/// while saving. Undo it by keeping the settings from before.
#[uniffi::export]
pub fn code_settings_applying(
    settings: CodeRepositorySettings,
    change: CodeSettingChange,
) -> CodeRepositorySettings {
    let mut settings = settings;
    match change {
        CodeSettingChange::Name { value } => settings.name = value,
        CodeSettingChange::Description { value } => settings.description = Some(value),
        CodeSettingChange::Homepage { value } => settings.homepage = Some(value),
        CodeSettingChange::Topics { values } => settings.topics = Some(values),
        CodeSettingChange::DefaultBranch { value } => settings.default_branch = Some(value),
        CodeSettingChange::Visibility { value } => settings.visibility = Some(value),
        CodeSettingChange::Archived { value } => settings.is_archived = value,
        CodeSettingChange::Flag { flag, is_on } => {
            match settings.flags.iter_mut().find(|value| value.flag == flag) {
                Some(value) => value.is_on = is_on,
                None => settings.flags.push(CodeSettingFlagValue { flag, is_on }),
            }
        }
        CodeSettingChange::GitHubMerge { settings: merge } => {
            if let CodeHostSettings::GitHub { settings: github } = &mut settings.host_settings {
                github.merge = merge;
            }
        }
        CodeSettingChange::GitLabAccess { feature, level } => {
            if let CodeHostSettings::GitLab { settings: gitlab } = &mut settings.host_settings {
                match gitlab.features.iter_mut().find(|it| it.feature == feature) {
                    Some(access) => access.level = level,
                    None => gitlab.features.push(GitLabFeatureAccess { feature, level }),
                }
            }
        }
        CodeSettingChange::GitLabMergeMethod { method } => {
            if let CodeHostSettings::GitLab { settings: gitlab } = &mut settings.host_settings {
                gitlab.merge_method = method;
            }
        }
        CodeSettingChange::GitLabSquash { option } => {
            if let CodeHostSettings::GitLab { settings: gitlab } = &mut settings.host_settings {
                gitlab.squash_option = option;
            }
        }
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> CodeRepositorySettings {
        CodeRepositorySettings {
            name: "aurora-notes".into(),
            description: None,
            homepage: None,
            topics: None,
            default_branch: None,
            visibility: None,
            is_archived: false,
            role_name: None,
            access: CodeSettingsAccess::CanEdit,
            denied_permissions: vec![],
            can_archive: true,
            flags: vec![CodeSettingFlagValue {
                flag: CodeSettingFlag::Wiki,
                is_on: true,
            }],
            host_settings: CodeHostSettings::GitHub {
                settings: GitHubSettings {
                    merge: GitHubMergeSettings::default(),
                    is_organization_owned: false,
                    active_rulesets: None,
                    default_branch_protection: None,
                    protection_needs_paid_plan: false,
                },
            },
        }
    }

    #[test]
    fn a_change_replaces_only_its_value() {
        let changed = code_settings_applying(
            settings(),
            CodeSettingChange::Flag {
                flag: CodeSettingFlag::Wiki,
                is_on: false,
            },
        );
        assert_eq!(changed.flags.len(), 1);
        assert!(!changed.flags[0].is_on);
        let merge = GitHubMergeSettings {
            allow_rebase_merge: false,
            ..GitHubMergeSettings::default()
        };
        let changed = code_settings_applying(
            settings(),
            CodeSettingChange::GitHubMerge {
                settings: merge.clone(),
            },
        );
        let CodeHostSettings::GitHub { settings: github } = changed.host_settings else {
            panic!("the host changed");
        };
        assert_eq!(github.merge, merge);
    }

    #[test]
    fn a_gitlab_change_replaces_only_its_value() {
        let access = |feature, level| GitLabFeatureAccess { feature, level };
        let before = GitLabSettings {
            features: vec![
                access(GitLabFeature::Issues, GitLabAccessLevel::Enabled),
                access(GitLabFeature::Wiki, GitLabAccessLevel::Enabled),
            ],
            merge_method: GitLabMergeMethod::Merge,
            squash_option: GitLabSquashOption::DefaultOff,
            protected_branches: None,
            approval_rules: None,
            approvals_need_paid_plan: false,
        };
        let on = |settings: &GitLabSettings, change| {
            let before = CodeRepositorySettings {
                host_settings: CodeHostSettings::GitLab {
                    settings: settings.clone(),
                },
                ..self::settings()
            };
            match code_settings_applying(before, change).host_settings {
                CodeHostSettings::GitLab { settings } => settings,
                other => panic!("the host changed: {other:?}"),
            }
        };
        let (feature, level) = (GitLabFeature::Wiki, GitLabAccessLevel::Private);
        let after = on(&before, CodeSettingChange::GitLabAccess { feature, level });
        assert_eq!(after.features[0], before.features[0]);
        assert_eq!(after.features[1], access(feature, level));
        let method = GitLabMergeMethod::FastForward;
        let after = on(&after, CodeSettingChange::GitLabMergeMethod { method });
        assert_eq!(after.merge_method, method);
        let option = GitLabSquashOption::Always;
        let after = on(&after, CodeSettingChange::GitLabSquash { option });
        assert_eq!(after.squash_option, option);
        // One of another host changes nothing.
        let unchanged =
            code_settings_applying(settings(), CodeSettingChange::GitLabSquash { option });
        assert_eq!(unchanged, settings());
    }

    #[test]
    fn only_the_wording_github_accepts_is_kept() {
        let normalized = git_hub_merge_settings_normalized(GitHubMergeSettings {
            squash_message: GitHubSquashMessage::Blank,
            merge_message: GitHubMergeMessage::Blank,
            ..GitHubMergeSettings::default()
        });
        assert_eq!(normalized, GitHubMergeSettings::default());
        let normalized = git_hub_merge_settings_normalized(GitHubMergeSettings {
            squash_title: GitHubSquashTitle::PullRequestTitle,
            squash_message: GitHubSquashMessage::Blank,
            merge_title: GitHubMergeTitle::PullRequestTitle,
            merge_message: GitHubMergeMessage::PullRequestTitle,
            ..GitHubMergeSettings::default()
        });
        assert_eq!(normalized.squash_message, GitHubSquashMessage::Blank);
        assert_eq!(
            normalized.merge_message,
            GitHubMergeMessage::PullRequestBody
        );
    }

    #[test]
    fn wire_words_round_trip() {
        assert_eq!(
            GitHubSquashTitle::from_wire(GitHubSquashTitle::PullRequestTitle.wire()),
            Some(GitHubSquashTitle::PullRequestTitle)
        );
        assert_eq!(GitHubMergeMessage::from_wire("NEW"), None);
        assert_eq!(
            GitLabSquashOption::from_wire(GitLabSquashOption::DefaultOn.wire()),
            Some(GitLabSquashOption::DefaultOn)
        );
    }
}
