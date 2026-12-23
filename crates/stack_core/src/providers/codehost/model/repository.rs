//! Repositories, who stars and forks them, and searching for them.

use crate::providers::codehost::kind::CodeHostKind;

/// A source repository.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeHostRepository {
    pub host: CodeHostKind,
    /// The host's own identifier: GitHub's numeric id, GitLab's project id,
    /// Azure DevOps' repository GUID.
    pub external_id: String,
    /// `owner/name` (GitHub), `group/subgroup/name` (GitLab) or
    /// `organization/project/repository` (Azure DevOps).
    pub full_path: String,
    pub name: String,
    /// Without `refs/heads/`; `None` for an empty repository.
    pub default_branch: Option<String>,
    pub web_url: Option<String>,
    pub visibility: CodeRepositoryVisibility,
    pub last_activity_at_ms: Option<i64>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeRepositoryVisibility {
    Public,
    Private,
    /// GitLab and GitHub Enterprise: visible to every signed-in user.
    Internal,
}

/// The id of a repository, stable across accounts of the same host:
/// `github:owner/name`, `gitlab:group/name`, `azureDevOps:org/project/repo`.
#[uniffi::export]
pub fn code_repository_id(host: CodeHostKind, full_path: String) -> String {
    format!("{}:{full_path}", host.slug())
}

/// Whether two repository ids name the same repository. Azure DevOps names
/// ignore case; the other hosts' come from their APIs and are compared as they
/// are.
#[uniffi::export]
pub fn code_repository_ids_match(first: String, second: String) -> bool {
    let is_azure = |id: &str| id.starts_with("azureDevOps:");
    first == second
        || (is_azure(&first) && is_azure(&second) && first.to_lowercase() == second.to_lowercase())
}

/// Everything before the name of `full_path`: `owner`, `group/subgroup`,
/// `organization/project`.
#[uniffi::export]
pub fn code_repository_namespace(full_path: String) -> String {
    full_path
        .trim_matches('/')
        .rsplit_once('/')
        .map(|(namespace, _)| namespace.to_string())
        .unwrap_or_default()
}

/// What a repository's header adds. A value the host does not give is `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeRepositoryExtras {
    pub stars: Option<u32>,
    pub forks: Option<u32>,
    /// GitHub only.
    pub watchers: Option<u32>,
    /// The license's short name (`MIT`, `Apache-2.0`).
    pub license: Option<String>,
    /// The project's own website, never the host's page.
    pub website: Option<String>,
    /// GitHub only.
    pub language: Option<String>,
    pub open_issues: Option<u32>,
    /// `None` when the host cannot tell.
    pub is_starred: Option<bool>,
    /// `None` when the host cannot tell.
    pub is_watching: Option<bool>,
    /// The full path of the repository this one is a fork of.
    pub forked_from: Option<String>,
    /// That parent, when the host described it alongside.
    pub parent: Option<CodeHostRepository>,
}

/// A repository found outside the account's own list, with what its listing
/// says of it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeDiscoveredRepository {
    pub repository: CodeHostRepository,
    pub extras: CodeRepositoryExtras,
}

/// One page of a search.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeDiscoveredRepositoryPage {
    pub items: Vec<CodeDiscoveredRepository>,
    /// Asks for the next page; `None` on the last one. Opaque.
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeRepositorySearchSort {
    BestMatch,
    MostStars,
    RecentlyUpdated,
}

/// Someone who committed to a repository.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeContributor {
    /// A login (GitHub) or the commit author's name (GitLab).
    pub login: String,
    pub display_name: Option<String>,
    pub contributions: u32,
    pub avatar_url: Option<String>,
    pub web_url: Option<String>,
}

/// Where a fork can go.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeForkDestination {
    /// An organization's login (GitHub), a namespace's full path (GitLab) or a
    /// project's id (Azure DevOps).
    pub id: String,
    pub name: String,
    pub kind: CodeForkDestinationKind,
    /// The repository cannot be forked here: GitHub refuses a fork into the
    /// account that owns it.
    pub is_disabled: bool,
    /// The repository lives here: a fork needs another name.
    pub is_source: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeForkDestinationKind {
    /// The viewer's account (GitHub) or namespace (GitLab): forked into with
    /// no namespace.
    Personal,
    Organization,
    Group,
    /// An Azure DevOps project.
    Project,
}

/// A fork to create.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeForkRequest {
    /// [`CodeForkDestination::id`]; `None` for the viewer's own account.
    pub namespace: Option<String>,
    /// The repository's own name when `None`.
    pub name: Option<String>,
    /// GitHub, GitLab.
    pub default_branch_only: bool,
}

/// Where a fork is: hosts create it in the background.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum CodeForkReadiness {
    /// The fork as the host now describes it.
    Ready {
        repository: CodeHostRepository,
    },
    Creating,
    /// The host gave up.
    Failed,
}

/// Whether the token may write to a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeHostWriteAccess {
    /// The host cannot tell before a write: the write decides.
    Unknown,
    ReadOnly,
    CanWrite,
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A private GitHub repository at `full_path`, on `main`.
    pub(crate) fn repository(full_path: &str) -> CodeHostRepository {
        CodeHostRepository {
            host: CodeHostKind::GitHub,
            external_id: "1".into(),
            full_path: full_path.into(),
            name: full_path.rsplit('/').next().unwrap_or_default().into(),
            default_branch: Some("main".into()),
            web_url: Some(format!("https://example.com/{full_path}")),
            visibility: CodeRepositoryVisibility::Private,
            last_activity_at_ms: None,
            summary: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_namespaces_follow_the_path() {
        assert_eq!(
            code_repository_id(CodeHostKind::GitHub, "octo/hello".into()),
            "github:octo/hello"
        );
        assert_eq!(
            code_repository_namespace("group/sub/app".into()),
            "group/sub"
        );
        assert_eq!(code_repository_namespace("app".into()), "");
    }

    #[test]
    fn only_azure_ids_ignore_case() {
        let same = |a: &str, b: &str| code_repository_ids_match(a.into(), b.into());
        assert!(same(
            "azureDevOps:NORTHWIND/App/x",
            "azureDevOps:northwind/app/x"
        ));
        assert!(!same("github:Octo/hello", "github:octo/hello"));
        assert!(same("github:octo/hello", "github:octo/hello"));
    }
}
