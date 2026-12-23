//! Repositories: the account's, one by path, what its page shows, search,
//! stars, watching, contributors and forks.

use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{next_cursor, page_number, GitHub, FULL_PAGE};
use crate::providers::codehost::areas::repositories::RepositoriesApi;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{Refusals, MAX_PAGES};
use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::model::repository::{
    code_repository_namespace, CodeContributor, CodeDiscoveredRepository,
    CodeDiscoveredRepositoryPage, CodeForkDestination, CodeForkDestinationKind, CodeForkReadiness,
    CodeForkRequest, CodeHostRepository, CodeHostWriteAccess, CodeRepositoryExtras,
    CodeRepositorySearchSort, CodeRepositoryVisibility,
};
use crate::providers::codehost::model::{non_blank, web_url, CodeHostUser};

/// Pages of 100 of the starred and the watched lists.
const LIST_PAGES: usize = 3;
/// Search results and contributors.
const PAGE_SIZE: &str = "30";

#[async_trait::async_trait]
impl RepositoriesApi for GitHub {
    async fn current_user(&self) -> Result<CodeHostUser> {
        let user: UserWire = self.http.get_json(self.http.url("/user", &[])?).await?;
        Ok(CodeHostUser {
            login: user.login,
            display_name: user.name,
            id: None,
        })
    }

    async fn repositories(&self) -> Result<Vec<CodeHostRepository>> {
        let url = self.http.url(
            "/user/repos",
            &[
                ("per_page", FULL_PAGE),
                ("sort", "pushed"),
                ("affiliation", "owner,collaborator,organization_member"),
            ],
        )?;
        let repositories: Vec<RepositoryWire> = self.http.get_all(url, MAX_PAGES).await?;
        Ok(repositories
            .into_iter()
            .filter(|repository| repository.archived != Some(true))
            .map(CodeHostRepository::from)
            .collect())
    }

    async fn repository(&self, full_path: &str) -> Result<CodeHostRepository> {
        let is_owner_and_name = full_path
            .trim_matches('/')
            .split('/')
            .filter(|segment| !segment.trim().is_empty())
            .count()
            == 2;
        if !is_owner_and_name {
            return Err(CodeHostError::NotFound);
        }
        Ok(self.repository_wire(full_path).await?.into())
    }

    /// A classic token answers with its scopes: `repo` writes, `public_repo`
    /// too on a public repository, any other list only reads. A fine-grained
    /// token says nothing: the call decides. Someone without push access only
    /// reads, whatever the token.
    async fn write_access(&self, repository: &CodeHostRepository) -> CodeHostWriteAccess {
        let answer = match self.repository_url(repository, "", &[]) {
            Ok(url) => self.http.get(url).await,
            Err(error) => Err(error),
        };
        let Ok(answer) = answer else {
            return CodeHostWriteAccess::Unknown;
        };
        write_access(
            answer.header("x-oauth-scopes"),
            answer
                .json::<PermissionsWire>()
                .ok()
                .and_then(|wire| wire.permissions)
                .as_ref(),
            repository.visibility == CodeRepositoryVisibility::Public,
        )
    }

    async fn extras(&self, repository: &CodeHostRepository) -> Result<CodeRepositoryExtras> {
        let full_path = super::segments(&repository.full_path);
        let starred_url = self.http.url(&format!("/user/starred/{full_path}"), &[])?;
        let subscription_url = self.repository_url(repository, "/subscription", &[])?;
        let url = self.repository_url(repository, "", &[])?;
        let (stats, is_starred, is_watching) = tokio::join!(
            self.http.get_json::<StatsWire>(url),
            self.is_starred(starred_url),
            self.is_watching(subscription_url),
        );
        Ok(CodeRepositoryExtras {
            is_starred,
            is_watching,
            ..stats?.into()
        })
    }

    async fn starred(&self) -> Result<Vec<CodeDiscoveredRepository>> {
        self.listed("/user/starred").await
    }

    async fn set_starred(&self, repository: &CodeHostRepository, is_starred: bool) -> Result<()> {
        let method = if is_starred {
            Method::PUT
        } else {
            Method::DELETE
        };
        let full_path = super::segments(&repository.full_path);
        let url = self.http.url(&format!("/user/starred/{full_path}"), &[])?;
        self.http
            .write(method, url, None, Refusals::default())
            .await?;
        Ok(())
    }

    async fn watched(
        &self,
        _known: &[CodeHostRepository],
    ) -> Result<Vec<CodeDiscoveredRepository>> {
        self.listed("/user/subscriptions").await
    }

    /// Not watching is GitHub's default: participating and mentions.
    async fn set_watching(&self, repository: &CodeHostRepository, is_watching: bool) -> Result<()> {
        let url = self.repository_url(repository, "/subscription", &[])?;
        let body = json!({ "subscribed": true, "ignored": false });
        let (method, body) = if is_watching {
            (Method::PUT, Some(&body))
        } else {
            (Method::DELETE, None)
        };
        self.http
            .write(method, url, body, Refusals::default())
            .await?;
        Ok(())
    }

    async fn search(
        &self,
        query: &str,
        sort: CodeRepositorySearchSort,
        cursor: Option<&str>,
    ) -> Result<CodeDiscoveredRepositoryPage> {
        let page = page_number(cursor);
        let page_text = page.to_string();
        let mut parameters = vec![("q", query), ("per_page", PAGE_SIZE), ("page", &page_text)];
        match sort {
            CodeRepositorySearchSort::BestMatch => {}
            CodeRepositorySearchSort::MostStars => {
                parameters.extend([("sort", "stars"), ("order", "desc")]);
            }
            CodeRepositorySearchSort::RecentlyUpdated => {
                parameters.extend([("sort", "updated"), ("order", "desc")]);
            }
        }
        let url = self.http.url("/search/repositories", &parameters)?;
        let answer = self.http.get(url).await?;
        let results: SearchWire = answer.json()?;
        Ok(CodeDiscoveredRepositoryPage {
            items: results.items.into_iter().map(Into::into).collect(),
            next_cursor: next_cursor(&answer, page),
        })
    }

    async fn contributors(&self, repository: &CodeHostRepository) -> Result<Vec<CodeContributor>> {
        let url = self.repository_url(repository, "/contributors", &[("per_page", PAGE_SIZE)])?;
        let answer = self.http.get(url).await?;
        // 204 for an empty repository.
        if answer.body.is_empty() {
            return Ok(Vec::new());
        }
        let contributors: Vec<ContributorWire> = answer.json()?;
        Ok(contributors
            .into_iter()
            .filter_map(|contributor| {
                Some(CodeContributor {
                    login: contributor.login?,
                    display_name: None,
                    contributions: contributor.contributions.unwrap_or(0),
                    avatar_url: web_url(contributor.avatar_url.as_deref()),
                    web_url: web_url(contributor.html_url.as_deref()),
                })
            })
            .collect())
    }

    /// The user, then their organizations. GitHub refuses a fork into the
    /// account that owns the repository.
    async fn fork_destinations(
        &self,
        repository: &CodeHostRepository,
    ) -> Result<Vec<CodeForkDestination>> {
        let url = self.http.url("/user/orgs", &[("per_page", FULL_PAGE)])?;
        let (user, organizations) = tokio::join!(
            self.current_user(),
            self.http.get_json::<Vec<OrganizationWire>>(url)
        );
        let owner = code_repository_namespace(repository.full_path.clone()).to_lowercase();
        let destination = |login: String, kind| CodeForkDestination {
            is_disabled: login.to_lowercase() == owner,
            id: login.clone(),
            name: login,
            kind,
            is_source: false,
        };
        let mut destinations = vec![destination(user?.login, CodeForkDestinationKind::Personal)];
        destinations.extend(organizations?.into_iter().map(|organization| {
            destination(organization.login, CodeForkDestinationKind::Organization)
        }));
        Ok(destinations)
    }

    async fn fork(
        &self,
        repository: &CodeHostRepository,
        request: &CodeForkRequest,
    ) -> Result<CodeHostRepository> {
        let mut body = json!({ "default_branch_only": request.default_branch_only });
        // GitHub reads a null as a value: what is not chosen stays out.
        if let Some(organization) = non_blank(request.namespace.as_deref()) {
            body["organization"] = organization.into();
        }
        if let Some(name) = non_blank(request.name.as_deref()) {
            body["name"] = name.into();
        }
        let url = self.repository_url(repository, "/forks", &[])?;
        let created: RepositoryWire = self
            .http
            .write(Method::POST, url, Some(&body), Refusals::default())
            .await?
            .json()?;
        Ok(created.into())
    }

    /// GitHub answers 404 until the fork exists.
    async fn fork_readiness(&self, fork: &CodeHostRepository) -> Result<CodeForkReadiness> {
        match self.repository_wire(&fork.full_path).await {
            Ok(repository) => Ok(CodeForkReadiness::Ready {
                repository: repository.into(),
            }),
            Err(CodeHostError::NotFound) => Ok(CodeForkReadiness::Creating),
            Err(error) => Err(error),
        }
    }
}

impl GitHub {
    async fn repository_wire(&self, full_path: &str) -> Result<RepositoryWire> {
        let path = format!("/repos/{}", super::segments(full_path));
        self.http.get_json(self.http.url(&path, &[])?).await
    }

    /// 204 is starred, 404 is not; unknown when it cannot be read.
    async fn is_starred(&self, url: Url) -> Option<bool> {
        match self.http.get(url).await {
            Ok(_) => Some(true),
            Err(CodeHostError::NotFound) => Some(false),
            Err(_) => None,
        }
    }

    /// 404 is not watching; unknown when it cannot be read.
    async fn is_watching(&self, url: Url) -> Option<bool> {
        match self.http.get_json::<SubscriptionWire>(url).await {
            Ok(subscription) => Some(subscription.subscribed.unwrap_or(true)),
            Err(CodeHostError::NotFound) => Some(false),
            Err(_) => None,
        }
    }

    async fn listed(&self, path: &str) -> Result<Vec<CodeDiscoveredRepository>> {
        let url = self.http.url(path, &[("per_page", FULL_PAGE)])?;
        let repositories: Vec<DiscoveredWire> = self.http.get_all(url, LIST_PAGES).await?;
        Ok(repositories.into_iter().map(Into::into).collect())
    }

    /// `viewer`, else the token's user when it can be read.
    pub(super) async fn viewer_or_current(
        &self,
        viewer: Option<&CodeHostUser>,
    ) -> Option<CodeHostUser> {
        match viewer {
            Some(viewer) => Some(viewer.clone()),
            None => self.current_user().await.ok(),
        }
    }
}

fn write_access(
    scopes: Option<&str>,
    permissions: Option<&Permissions>,
    is_public: bool,
) -> CodeHostWriteAccess {
    if permissions.is_some_and(Permissions::only_reads) {
        return CodeHostWriteAccess::ReadOnly;
    }
    match scopes {
        None => CodeHostWriteAccess::Unknown,
        Some(scopes) if scopes_allow_writes(scopes, is_public) => CodeHostWriteAccess::CanWrite,
        Some(_) => CodeHostWriteAccess::ReadOnly,
    }
}

/// Whether the scopes of a classic token (the `X-OAuth-Scopes` header) write
/// to a repository.
pub(super) fn scopes_allow_writes(scopes: &str, is_public: bool) -> bool {
    scopes.split(',').any(|scope| {
        let scope = scope.trim();
        scope.eq_ignore_ascii_case("repo")
            || (is_public && scope.eq_ignore_ascii_case("public_repo"))
    })
}

// MARK: - Wire types

#[derive(Deserialize)]
struct UserWire {
    login: String,
    name: Option<String>,
}

#[derive(Deserialize)]
struct OrganizationWire {
    login: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RepositoryWire {
    id: i64,
    name: String,
    full_name: String,
    #[serde(rename = "private")]
    is_private: Option<bool>,
    visibility: Option<String>,
    default_branch: Option<String>,
    html_url: Option<String>,
    pushed_at: Option<String>,
    updated_at: Option<String>,
    description: Option<String>,
    archived: Option<bool>,
}

impl From<RepositoryWire> for CodeHostRepository {
    fn from(wire: RepositoryWire) -> Self {
        Self {
            host: CodeHostKind::GitHub,
            external_id: wire.id.to_string(),
            visibility: visibility(wire.visibility.as_deref(), wire.is_private),
            web_url: web_url(wire.html_url.as_deref()),
            last_activity_at_ms: date::parse_ms(wire.pushed_at.as_deref())
                .or_else(|| date::parse_ms(wire.updated_at.as_deref())),
            full_path: wire.full_name,
            name: wire.name,
            default_branch: wire.default_branch,
            summary: wire.description,
        }
    }
}

/// `visibility`, else what an older server says with `private`. Unsaid is
/// private.
pub(super) fn visibility(
    visibility: Option<&str>,
    is_private: Option<bool>,
) -> CodeRepositoryVisibility {
    match visibility {
        Some("public") => CodeRepositoryVisibility::Public,
        Some("internal") => CodeRepositoryVisibility::Internal,
        Some("private") => CodeRepositoryVisibility::Private,
        _ if is_private == Some(false) => CodeRepositoryVisibility::Public,
        _ => CodeRepositoryVisibility::Private,
    }
}

#[derive(Deserialize)]
struct PermissionsWire {
    permissions: Option<Permissions>,
}

#[derive(Debug, Default, Deserialize)]
struct Permissions {
    admin: Option<bool>,
    maintain: Option<bool>,
    push: Option<bool>,
}

impl Permissions {
    fn only_reads(&self) -> bool {
        self.push == Some(false) && self.maintain != Some(true) && self.admin != Some(true)
    }
}

#[derive(Deserialize)]
struct StatsWire {
    stargazers_count: Option<u32>,
    forks_count: Option<u32>,
    subscribers_count: Option<u32>,
    open_issues_count: Option<u32>,
    language: Option<String>,
    homepage: Option<String>,
    license: Option<LicenseWire>,
    parent: Option<Value>,
}

#[derive(Deserialize)]
struct LicenseWire {
    spdx_id: Option<String>,
    name: Option<String>,
}

impl LicenseWire {
    /// `NOASSERTION` is a license GitHub cannot name.
    fn label(self) -> Option<String> {
        self.spdx_id
            .filter(|id| !id.is_empty() && id != "NOASSERTION")
            .or(self.name)
    }
}

impl From<StatsWire> for CodeRepositoryExtras {
    fn from(wire: StatsWire) -> Self {
        Self {
            stars: wire.stargazers_count,
            forks: wire.forks_count,
            watchers: wire.subscribers_count,
            license: wire.license.and_then(LicenseWire::label),
            website: web_url(wire.homepage.as_deref()),
            language: wire.language,
            open_issues: wire.open_issues_count,
            is_starred: None,
            is_watching: None,
            forked_from: wire
                .parent
                .as_ref()
                .and_then(|parent| parent.get("full_name")?.as_str().map(str::to_string)),
            // Whole when GitHub describes it, else only its name.
            parent: wire
                .parent
                .and_then(|parent| serde_json::from_value::<RepositoryWire>(parent).ok())
                .map(Into::into),
        }
    }
}

/// A repository of a list: itself and its counts.
#[derive(Deserialize)]
struct DiscoveredWire {
    #[serde(flatten)]
    repository: RepositoryWire,
    #[serde(flatten)]
    stats: StatsWire,
}

impl From<DiscoveredWire> for CodeDiscoveredRepository {
    fn from(wire: DiscoveredWire) -> Self {
        Self {
            repository: wire.repository.into(),
            extras: wire.stats.into(),
        }
    }
}

#[derive(Deserialize)]
struct SearchWire {
    items: Vec<DiscoveredWire>,
}

#[derive(Deserialize)]
struct SubscriptionWire {
    subscribed: Option<bool>,
}

#[derive(Deserialize)]
struct ContributorWire {
    login: Option<String>,
    contributions: Option<u32>,
    avatar_url: Option<String>,
    html_url: Option<String>,
}

#[cfg(test)]
#[path = "repositories_tests.rs"]
mod tests;
