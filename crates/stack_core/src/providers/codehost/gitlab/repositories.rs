//! Projects: the account's, one by path, what its page shows, search, stars,
//! watching, contributors and forks.

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{next_cursor, page_number, GitLab, FULL_PAGE};
use crate::providers::codehost::areas::repositories::RepositoriesApi;
use crate::providers::codehost::concurrency::join_all;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{segment, MAX_PAGES};
use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::model::repository::{
    code_repository_namespace, CodeContributor, CodeDiscoveredRepository,
    CodeDiscoveredRepositoryPage, CodeForkDestination, CodeForkDestinationKind, CodeForkReadiness,
    CodeForkRequest, CodeHostRepository, CodeHostWriteAccess, CodeRepositoryExtras,
    CodeRepositorySearchSort, CodeRepositoryVisibility,
};
use crate::providers::codehost::model::{non_blank, web_url, CodeHostUser};

/// Pages of 100 of the starred list.
const LIST_PAGES: usize = 3;
/// Search results and contributors.
const PAGE_SIZE: &str = "30";
/// Known projects whose notification level is read, one call each.
const WATCHED_LOOKUPS: usize = 30;

/// GitLab's role levels.
pub(super) const DEVELOPER: i64 = 30;
pub(super) const MAINTAINER: i64 = 40;
pub(super) const OWNER: i64 = 50;

#[async_trait::async_trait]
impl RepositoriesApi for GitLab {
    /// The check of a new account: anything but the API's own answer means
    /// that there is no GitLab at this address.
    async fn current_user(&self) -> Result<CodeHostUser> {
        let result: Result<UserWire> = self.http.get_json(self.http.url("/user", &[])?).await;
        let user = result.map_err(|error| match error {
            CodeHostError::NotFound
            | CodeHostError::InvalidResponse { .. }
            // A page of something else that sends elsewhere to sign in.
            | CodeHostError::Server { status: 300..=399 } => CodeHostError::InstanceNotFound,
            CodeHostError::Network { .. } if self.is_self_managed => {
                CodeHostError::InstanceNotFound
            }
            other => other,
        })?;
        Ok(CodeHostUser {
            login: user.username,
            display_name: user.name,
            id: user.id.map(|id| id.to_string()),
        })
    }

    async fn repositories(&self) -> Result<Vec<CodeHostRepository>> {
        let url = self.http.url(
            "/projects",
            &[
                ("membership", "true"),
                ("archived", "false"),
                ("order_by", "last_activity_at"),
                ("sort", "desc"),
                ("per_page", FULL_PAGE),
            ],
        )?;
        let projects: Vec<ProjectWire> = self.http.get_all(url, MAX_PAGES).await?;
        Ok(projects.into_iter().map(Into::into).collect())
    }

    async fn repository(&self, full_path: &str) -> Result<CodeHostRepository> {
        let full_path = full_path.trim_matches('/');
        // A project is always in a namespace.
        if !full_path.contains('/') {
            return Err(CodeHostError::NotFound);
        }
        let path = format!("/projects/{}", segment(full_path));
        let project: ProjectWire = self.http.get_json(self.http.url(&path, &[])?).await?;
        Ok(project.into())
    }

    /// The token's scopes, then the role in the project: below Developer only
    /// reads. Unknown when the token cannot be read (an older server, another
    /// kind of token).
    async fn write_access(&self, repository: &CodeHostRepository) -> CodeHostWriteAccess {
        let Some(scopes) = self.token_scopes().await else {
            return CodeHostWriteAccess::Unknown;
        };
        if !scopes_allow_writes(&scopes) {
            return CodeHostWriteAccess::ReadOnly;
        }
        match self.access_level(repository).await {
            Some(level) if level < DEVELOPER => CodeHostWriteAccess::ReadOnly,
            _ => CodeHostWriteAccess::CanWrite,
        }
    }

    /// GitLab does not say here whether the viewer starred the project: the
    /// starred list does.
    async fn extras(&self, repository: &CodeHostRepository) -> Result<CodeRepositoryExtras> {
        let url = self.project_url(repository, "", &[("license", "true")])?;
        let (stats, level) = tokio::join!(
            self.http.get_json::<StatsWire>(url),
            self.notification_level(repository),
        );
        Ok(CodeRepositoryExtras {
            is_watching: level.map(|level| level == WATCH_LEVEL),
            ..stats?.into()
        })
    }

    async fn starred(&self) -> Result<Vec<CodeDiscoveredRepository>> {
        let url = self.http.url(
            "/projects",
            &[
                ("starred", "true"),
                ("order_by", "last_activity_at"),
                ("sort", "desc"),
                ("per_page", FULL_PAGE),
            ],
        )?;
        let projects: Vec<DiscoveredWire> = self.http.get_all(url, LIST_PAGES).await?;
        Ok(projects
            .into_iter()
            .map(|project| {
                let mut discovered = CodeDiscoveredRepository::from(project);
                discovered.extras.is_starred = Some(true);
                discovered
            })
            .collect())
    }

    async fn set_starred(&self, repository: &CodeHostRepository, is_starred: bool) -> Result<()> {
        let path = if is_starred { "/star" } else { "/unstar" };
        match self.write(Method::POST, repository, path, None).await {
            // It already was.
            Ok(_) | Err(CodeHostError::Server { status: 304 }) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// GitLab has no list of them: the notification level of each known
    /// project, the first 30. One that cannot be read is left out.
    async fn watched(&self, known: &[CodeHostRepository]) -> Result<Vec<CodeDiscoveredRepository>> {
        let lookups = known
            .iter()
            .filter(|repository| repository.host == CodeHostKind::GitLab)
            .take(WATCHED_LOOKUPS)
            .map(|repository| async move {
                let level = self.notification_level(repository).await?;
                (level == WATCH_LEVEL).then(|| CodeDiscoveredRepository {
                    repository: repository.clone(),
                    extras: CodeRepositoryExtras {
                        is_watching: Some(true),
                        ..CodeRepositoryExtras::default()
                    },
                })
            });
        Ok(join_all(lookups).await.into_iter().flatten().collect())
    }

    /// The Watch level, or back to the person's global one.
    async fn set_watching(&self, repository: &CodeHostRepository, is_watching: bool) -> Result<()> {
        let level = if is_watching { WATCH_LEVEL } else { "global" };
        let body = json!({ "level": level });
        self.write(
            Method::PUT,
            repository,
            "/notification_settings",
            Some(&body),
        )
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
        let order = match sort {
            CodeRepositorySearchSort::BestMatch => "similarity",
            CodeRepositorySearchSort::MostStars => "star_count",
            CodeRepositorySearchSort::RecentlyUpdated => "last_activity_at",
        };
        let url = self.http.url(
            "/projects",
            &[
                ("search", query),
                ("order_by", order),
                ("sort", "desc"),
                ("per_page", PAGE_SIZE),
                ("page", &page.to_string()),
            ],
        )?;
        let answer = self.http.get(url).await?;
        let projects: Vec<DiscoveredWire> = answer.json()?;
        Ok(CodeDiscoveredRepositoryPage {
            items: projects.into_iter().map(Into::into).collect(),
            next_cursor: next_cursor(&answer, page),
        })
    }

    /// By the name in the commits: GitLab gives no account, picture or page.
    async fn contributors(&self, repository: &CodeHostRepository) -> Result<Vec<CodeContributor>> {
        let url = self.project_url(
            repository,
            "/repository/contributors",
            &[
                ("order_by", "commits"),
                ("sort", "desc"),
                ("per_page", PAGE_SIZE),
            ],
        )?;
        let contributors: Vec<ContributorWire> = self.http.get_json(url).await?;
        let mut contributors: Vec<CodeContributor> = contributors
            .into_iter()
            .map(|contributor| CodeContributor {
                login: contributor.name,
                display_name: None,
                contributions: contributor.commits.unwrap_or(0),
                avatar_url: None,
                web_url: None,
            })
            .collect();
        contributors.sort_by_key(|contributor| std::cmp::Reverse(contributor.contributions));
        Ok(contributors)
    }

    /// The user's namespace, then the groups where they may create projects,
    /// the first 100.
    async fn fork_destinations(
        &self,
        repository: &CodeHostRepository,
    ) -> Result<Vec<CodeForkDestination>> {
        let url = self.http.url(
            "/groups",
            &[
                ("min_access_level", "30"),
                ("order_by", "path"),
                ("sort", "asc"),
                ("per_page", FULL_PAGE),
            ],
        )?;
        let (user, groups) = tokio::join!(
            self.current_user(),
            self.http.get_json::<Vec<GroupWire>>(url)
        );
        let source = code_repository_namespace(repository.full_path.clone()).to_lowercase();
        let destination = |path: String, kind| CodeForkDestination {
            is_source: path.to_lowercase() == source,
            id: path.clone(),
            name: path,
            kind,
            is_disabled: false,
        };
        let mut destinations = vec![destination(user?.login, CodeForkDestinationKind::Personal)];
        destinations.extend(
            groups?
                .into_iter()
                .map(|group| destination(group.full_path, CodeForkDestinationKind::Group)),
        );
        Ok(destinations)
    }

    async fn fork(
        &self,
        repository: &CodeHostRepository,
        request: &CodeForkRequest,
    ) -> Result<CodeHostRepository> {
        let mut body = json!({});
        if let Some(namespace) = non_blank(request.namespace.as_deref()) {
            body["namespace_path"] = namespace.into();
        }
        if let Some(name) = non_blank(request.name.as_deref()) {
            body["path"] = project_path(&name).into();
            body["name"] = name.into();
        }
        if request.default_branch_only {
            if let Some(branch) = &repository.default_branch {
                body["branches"] = branch.as_str().into();
            }
        }
        let created: ProjectWire = self
            .write(Method::POST, repository, "/fork", Some(&body))
            .await?
            .json()?;
        Ok(created.into())
    }

    /// The project exists at once; its repository is copied in the background.
    async fn fork_readiness(&self, fork: &CodeHostRepository) -> Result<CodeForkReadiness> {
        let project: ForkWire = match self.http.get_json(self.project_url(fork, "", &[])?).await {
            Err(CodeHostError::NotFound) => return Ok(CodeForkReadiness::Creating),
            other => other?,
        };
        Ok(match project.import_status.as_deref() {
            None | Some("finished" | "none") => CodeForkReadiness::Ready {
                repository: project.project.into(),
            },
            Some("failed") => CodeForkReadiness::Failed,
            Some(_) => CodeForkReadiness::Creating,
        })
    }
}

/// The notification level of a watched project.
const WATCH_LEVEL: &str = "watch";

impl GitLab {
    /// `None` when it cannot be read.
    async fn notification_level(&self, repository: &CodeHostRepository) -> Option<String> {
        let url = self
            .project_url(repository, "/notification_settings", &[])
            .ok()?;
        let settings: NotificationWire = self.http.get_json(url).await.ok()?;
        settings.level
    }

    /// The scopes of the token itself; `None` when they cannot be read.
    pub(super) async fn token_scopes(&self) -> Option<Vec<String>> {
        let url = self.http.url("/personal_access_tokens/self", &[]).ok()?;
        let token: TokenWire = self.http.get_json(url).await.ok()?;
        Some(token.scopes.unwrap_or_default())
    }

    /// The viewer's role in the project; `None` when it is not said.
    async fn access_level(&self, repository: &CodeHostRepository) -> Option<i64> {
        let url = self.project_url(repository, "", &[]).ok()?;
        let project: PermissionsWire = self.http.get_json(url).await.ok()?;
        project.permissions?.level()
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

pub(super) fn scopes_allow_writes(scopes: &[String]) -> bool {
    scopes.iter().any(|scope| scope == "api")
}

/// The path of a project called `name`: lowercase, every run of what a path
/// cannot have as one `-` ("Trailhead Android" is `trailhead-android`).
fn project_path(name: &str) -> String {
    let mut path = String::new();
    for character in name.to_lowercase().chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
            path.push(character);
        } else if !path.is_empty() && !path.ends_with('-') {
            path.push('-');
        }
    }
    match path.trim_matches(['-', '.', '_']) {
        "" => "fork".to_string(),
        path => path.to_string(),
    }
}

pub(super) fn visibility(visibility: Option<&str>) -> CodeRepositoryVisibility {
    match visibility {
        Some("public") => CodeRepositoryVisibility::Public,
        Some("internal") => CodeRepositoryVisibility::Internal,
        _ => CodeRepositoryVisibility::Private,
    }
}

// MARK: - Wire types

#[derive(Deserialize)]
struct UserWire {
    username: String,
    name: Option<String>,
    id: Option<i64>,
}

#[derive(Deserialize)]
struct TokenWire {
    scopes: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct NotificationWire {
    level: Option<String>,
}

#[derive(Deserialize)]
struct GroupWire {
    full_path: String,
}

#[derive(Deserialize)]
struct ContributorWire {
    name: String,
    commits: Option<u32>,
}

#[derive(Deserialize)]
struct PermissionsWire {
    permissions: Option<Permissions>,
}

/// The viewer's roles, in the project and in its group.
#[derive(Debug, Deserialize)]
pub(super) struct Permissions {
    project_access: Option<AccessWire>,
    group_access: Option<AccessWire>,
}

#[derive(Debug, Deserialize)]
struct AccessWire {
    access_level: Option<i64>,
}

impl Permissions {
    /// The higher of the two, when either is known.
    pub(super) fn level(&self) -> Option<i64> {
        [&self.project_access, &self.group_access]
            .into_iter()
            .flatten()
            .filter_map(|access| access.access_level)
            .max()
    }
}

#[derive(Debug, Deserialize)]
struct ProjectWire {
    id: i64,
    name: String,
    path_with_namespace: String,
    default_branch: Option<String>,
    web_url: Option<String>,
    visibility: Option<String>,
    last_activity_at: Option<String>,
    description: Option<String>,
}

impl From<ProjectWire> for CodeHostRepository {
    fn from(wire: ProjectWire) -> Self {
        Self {
            host: CodeHostKind::GitLab,
            external_id: wire.id.to_string(),
            full_path: wire.path_with_namespace,
            name: wire.name,
            default_branch: wire.default_branch,
            web_url: web_url(wire.web_url.as_deref()),
            visibility: visibility(wire.visibility.as_deref()),
            last_activity_at_ms: date::parse_ms(wire.last_activity_at.as_deref()),
            summary: wire.description,
        }
    }
}

#[derive(Deserialize)]
struct ForkWire {
    #[serde(flatten)]
    project: ProjectWire,
    import_status: Option<String>,
}

#[derive(Deserialize)]
struct StatsWire {
    star_count: Option<u32>,
    forks_count: Option<u32>,
    open_issues_count: Option<u32>,
    license: Option<LicenseWire>,
    forked_from_project: Option<Value>,
}

#[derive(Deserialize)]
struct LicenseWire {
    key: Option<String>,
    name: Option<String>,
    nickname: Option<String>,
}

impl LicenseWire {
    fn label(self) -> Option<String> {
        self.nickname
            .or(self.name)
            .or_else(|| self.key.map(|key| key.to_uppercase()))
    }
}

impl From<StatsWire> for CodeRepositoryExtras {
    fn from(wire: StatsWire) -> Self {
        Self {
            stars: wire.star_count,
            forks: wire.forks_count,
            license: wire.license.and_then(LicenseWire::label),
            open_issues: wire.open_issues_count,
            forked_from: wire.forked_from_project.as_ref().and_then(|parent| {
                parent
                    .get("path_with_namespace")?
                    .as_str()
                    .map(str::to_string)
            }),
            // Whole when GitLab describes it, else only its path.
            parent: wire
                .forked_from_project
                .and_then(|parent| serde_json::from_value::<ProjectWire>(parent).ok())
                .map(Into::into),
            ..Self::default()
        }
    }
}

/// A project of a list: itself and its counts.
#[derive(Deserialize)]
struct DiscoveredWire {
    #[serde(flatten)]
    project: ProjectWire,
    #[serde(flatten)]
    stats: StatsWire,
}

impl From<DiscoveredWire> for CodeDiscoveredRepository {
    fn from(wire: DiscoveredWire) -> Self {
        Self {
            repository: wire.project.into(),
            extras: wire.stats.into(),
        }
    }
}

#[cfg(test)]
#[path = "repositories_tests.rs"]
mod tests;
