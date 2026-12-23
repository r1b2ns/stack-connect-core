//! Which hosts there are and what each can do.

/// A code host. Append only: the order is part of the exported contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeHostKind {
    /// github.com or a GitHub Enterprise Server.
    GitHub,
    /// gitlab.com or a self-managed GitLab.
    GitLab,
    /// Azure DevOps Services.
    AzureDevOps,
}

impl CodeHostKind {
    /// The prefix of a repository id (`github:owner/name`), and what the host
    /// log names the host by. Must never change: hosts store the ids.
    pub(crate) fn slug(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::AzureDevOps => "azureDevOps",
        }
    }

    /// Every capability this host has.
    pub(crate) fn capabilities(self) -> Vec<CodeHostCapability> {
        CodeHostCapability::ALL
            .into_iter()
            .filter(|capability| capability.hosts().contains(&self))
            .collect()
    }
}

/// Something only some code hosts can do. What every host does (repositories,
/// branches, tags, commits, files, CI runs, pull requests, issues, the inbox,
/// tag creation, forks, settings, webhooks) is not listed.
///
/// A call a host cannot serve fails with
/// [`CodeHostError::Unsupported`](super::error::CodeHostError::Unsupported);
/// this answers the same question before a screen is drawn. Append only: the
/// order is part of the exported contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeHostCapability {
    /// Stars, forks count, license, website and language of a repository.
    RepositoryExtras,
    /// Read and change the viewer's stars.
    Starring,
    /// Read and change what the viewer watches.
    Watching,
    /// Search every repository of the host.
    RepositorySearch,
    Contributors,
    /// Read releases.
    Releases,
    /// Create releases and generate their notes.
    ReleaseCreation,
    /// Read a release by its id (a notification names no tag).
    ReleaseLookupById,
    /// The feed of what happened in the viewer's repositories.
    ActivityFeed,
    /// Mark inbox items read.
    InboxReadState,
    /// Mute an inbox thread.
    InboxMuting,
    /// Issues that belong to another issue.
    SubIssues,
    /// Merge without waiting for the branch rules.
    MergeBypass,
    /// The verdicts between approved and rejected: approve with suggestions
    /// and wait for the author.
    ExtendedReviewVerdicts,
    /// Approve or reject the deployments a run waits for, by environment.
    DeploymentReviews,
    /// Approve a blocked deployment, or start a manual job.
    DeploymentApprovals,
    /// Answer a pipeline's approval check.
    PipelineApprovals,
    /// Webhooks of a whole project instead of one repository.
    ProjectWebhooks,
}

impl CodeHostCapability {
    pub(crate) const ALL: [Self; 18] = [
        Self::RepositoryExtras,
        Self::Starring,
        Self::Watching,
        Self::RepositorySearch,
        Self::Contributors,
        Self::Releases,
        Self::ReleaseCreation,
        Self::ReleaseLookupById,
        Self::ActivityFeed,
        Self::InboxReadState,
        Self::InboxMuting,
        Self::SubIssues,
        Self::MergeBypass,
        Self::ExtendedReviewVerdicts,
        Self::DeploymentReviews,
        Self::DeploymentApprovals,
        Self::PipelineApprovals,
        Self::ProjectWebhooks,
    ];

    /// The hosts that have it.
    fn hosts(self) -> &'static [CodeHostKind] {
        use CodeHostKind::{AzureDevOps, GitHub, GitLab};
        match self {
            Self::RepositoryExtras
            | Self::Starring
            | Self::Watching
            | Self::RepositorySearch
            | Self::Contributors
            | Self::Releases
            | Self::ReleaseCreation
            | Self::ActivityFeed
            | Self::InboxReadState => &[GitHub, GitLab],
            Self::ReleaseLookupById | Self::InboxMuting | Self::DeploymentReviews => &[GitHub],
            Self::SubIssues | Self::MergeBypass => &[GitHub, AzureDevOps],
            Self::DeploymentApprovals => &[GitLab],
            Self::ExtendedReviewVerdicts | Self::PipelineApprovals | Self::ProjectWebhooks => {
                &[AzureDevOps]
            }
        }
    }
}

/// What `host` can do beyond what every host does, without connecting.
#[uniffi::export]
pub fn code_host_capabilities(host: CodeHostKind) -> Vec<CodeHostCapability> {
    host.capabilities()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn azure_has_no_stars_releases_or_feed() {
        let azure = code_host_capabilities(CodeHostKind::AzureDevOps);
        for missing in [
            CodeHostCapability::Starring,
            CodeHostCapability::Releases,
            CodeHostCapability::ActivityFeed,
            CodeHostCapability::InboxReadState,
        ] {
            assert!(!azure.contains(&missing), "{missing:?}");
        }
        assert!(azure.contains(&CodeHostCapability::MergeBypass));
        assert!(azure.contains(&CodeHostCapability::PipelineApprovals));
    }

    #[test]
    fn gitlab_never_bypasses_a_merge() {
        let gitlab = code_host_capabilities(CodeHostKind::GitLab);
        assert!(!gitlab.contains(&CodeHostCapability::MergeBypass));
        assert!(gitlab.contains(&CodeHostCapability::DeploymentApprovals));
    }

    #[test]
    fn every_capability_is_listed_once_and_belongs_to_some_host() {
        for (index, capability) in CodeHostCapability::ALL.into_iter().enumerate() {
            assert_eq!(capability as usize, index, "{capability:?}");
            assert!(!capability.hosts().is_empty(), "{capability:?}");
        }
    }
}
