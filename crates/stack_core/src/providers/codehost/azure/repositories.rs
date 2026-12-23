//! The organization, its repositories and their forks.
//!
//! A fork takes Code with Read, write & manage.

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{short_branch, AzureDevOps};
use crate::providers::codehost::areas::repositories::RepositoriesApi;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::segment;
use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::logic::natural_order;
use crate::providers::codehost::logic::organization::organization_in;
use crate::providers::codehost::model::repository::{
    CodeForkDestination, CodeForkDestinationKind, CodeForkReadiness, CodeForkRequest,
    CodeHostRepository, CodeHostWriteAccess, CodeRepositoryVisibility,
};
use crate::providers::codehost::model::{non_blank, web_url, CodeHostUser};

/// The projects a fork can go to.
const FORK_PROJECTS: &str = "200";

#[async_trait::async_trait]
impl RepositoriesApi for AzureDevOps {
    /// The organization stands for the person: a token with the scopes of the
    /// app cannot read a profile. Its first project tells whether the token
    /// works, and what the host says of the connection, best effort, who it
    /// belongs to.
    async fn current_user(&self) -> Result<CodeHostUser> {
        match self.get(self.first_project_url()?).await {
            Err(CodeHostError::NotFound) => return Err(CodeHostError::OrganizationNotFound),
            other => other?.json::<Value>()?,
        };
        let connection = self.connection().await.unwrap_or_default();
        Ok(CodeHostUser {
            login: connection
                .organization()
                .filter(|name| name.eq_ignore_ascii_case(&self.organization))
                .unwrap_or_else(|| self.organization.clone()),
            display_name: None,
            id: connection.user_id(),
        })
    }

    /// Of every project, the most recently active project first; the disabled
    /// ones are left out.
    async fn repositories(&self) -> Result<Vec<CodeHostRepository>> {
        let listed: Vec<RepositoryWire> = self
            .get_list(self.url("/_apis/git/repositories", &[])?)
            .await?;
        let mut repositories: Vec<CodeHostRepository> = listed
            .into_iter()
            .filter(|repository| repository.is_disabled != Some(true))
            .map(|repository| repository.into_repository(&self.organization))
            .collect();
        repositories.sort_by_key(|repository| std::cmp::Reverse(repository.last_activity_at_ms));
        Ok(repositories)
    }

    async fn repository(&self, full_path: &str) -> Result<CodeHostRepository> {
        let parts: Vec<&str> = full_path.trim_matches('/').split('/').collect();
        let [_, project, name] = parts[..] else {
            return Err(CodeHostError::NotFound);
        };
        let path = format!(
            "/{}/_apis/git/repositories/{}",
            segment(project),
            segment(name)
        );
        let found: RepositoryWire = self.get_json(self.url(&path, &[])?).await?;
        Ok(found.into_repository(&self.organization))
    }

    /// No call tells what a token may do.
    async fn write_access(&self, _repository: &CodeHostRepository) -> CodeHostWriteAccess {
        CodeHostWriteAccess::Unknown
    }

    /// The projects of the organization: a fork stays in it. The repository's
    /// own comes first.
    async fn fork_destinations(
        &self,
        repository: &CodeHostRepository,
    ) -> Result<Vec<CodeForkDestination>> {
        let url = self.url("/_apis/projects", &[("$top", FORK_PROJECTS)])?;
        let projects: Vec<ProjectWire> = self.get_list(url).await?;
        let source = super::project_name(repository).unwrap_or_default();
        let mut destinations: Vec<CodeForkDestination> = projects
            .into_iter()
            .filter_map(|project| {
                let name = project.name?;
                Some(CodeForkDestination {
                    id: project.id?,
                    kind: CodeForkDestinationKind::Project,
                    is_disabled: false,
                    is_source: name.to_lowercase() == source.to_lowercase(),
                    name,
                })
            })
            .collect();
        destinations.sort_by(|a, b| {
            b.is_source
                .cmp(&a.is_source)
                .then_with(|| natural_order::compare(&a.name, &b.name))
        });
        Ok(destinations)
    }

    /// Always with every branch.
    async fn fork(
        &self,
        repository: &CodeHostRepository,
        request: &CodeForkRequest,
    ) -> Result<CodeHostRepository> {
        let destination = non_blank(request.namespace.as_deref())
            .ok_or_else(|| CodeHostError::invalid_argument("a fork needs a project to go to"))?;
        let parent = self.repository_ids(repository).await?;
        let body = json!({
            "name": non_blank(request.name.as_deref()).unwrap_or_else(|| repository.name.clone()),
            "project": { "id": destination },
            "parentRepository": {
                "id": parent.repository_id,
                "project": { "id": parent.project_id },
            },
        });
        let path = format!("/{}/_apis/git/repositories", segment(&destination));
        let created: RepositoryWire = self
            .write(Method::POST, self.url(&path, &[])?, Some(&body))
            .await?
            .json()?;
        Ok(created.into_repository(&self.organization))
    }

    async fn fork_readiness(&self, fork: &CodeHostRepository) -> Result<CodeForkReadiness> {
        let path = format!("/_apis/git/repositories/{}", segment(&fork.external_id));
        match self.get_json::<RepositoryWire>(self.url(&path, &[])?).await {
            Ok(repository) => Ok(CodeForkReadiness::Ready {
                repository: repository.into_repository(&self.organization),
            }),
            Err(CodeHostError::NotFound) => Ok(CodeForkReadiness::Creating),
            Err(error) => Err(error),
        }
    }
}

/// The ids a repository and its project are named by outside of their paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RepositoryIds {
    pub(super) project_id: String,
    pub(super) repository_id: String,
    pub(super) default_branch: Option<String>,
}

impl AzureDevOps {
    /// The cheapest call that needs a token the organization takes.
    pub(super) fn first_project_url(&self) -> Result<reqwest::Url> {
        self.url("/_apis/projects", &[("$top", "1")])
    }

    /// The ids of the repository, asked of the host.
    pub(super) async fn repository_ids(
        &self,
        repository: &CodeHostRepository,
    ) -> Result<RepositoryIds> {
        let url = self.repository_url(repository, "", &[])?;
        let found: RepositoryWire = self.get_json(url).await?;
        let project_id = found
            .project
            .and_then(|project| project.id)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| CodeHostError::invalid_response("the repository has no project"))?;
        Ok(RepositoryIds {
            project_id,
            repository_id: found.id,
            default_branch: found
                .default_branch
                .map(|name| short_branch(&name).to_string()),
        })
    }

    /// Whose token this is, and how the organization is spelled. This call has
    /// no version of its own.
    pub(super) async fn connection(&self) -> Result<ConnectionWire> {
        self.get_json(self.http.url("/_apis/connectionData", &[])?)
            .await
    }

    /// The identity id reviews are keyed by: `viewer`'s, else asked of the
    /// host. `None` when it cannot be read.
    pub(super) async fn viewer_id(&self, viewer: Option<&CodeHostUser>) -> Option<String> {
        if let Some(id) = viewer.and_then(|viewer| non_blank(viewer.id.as_deref())) {
            return Some(id);
        }
        self.connection().await.ok()?.user_id()
    }
}

// MARK: - Wire types

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProjectWire {
    pub(super) id: Option<String>,
    name: Option<String>,
    visibility: Option<String>,
    last_update_time: Option<String>,
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RepositoryWire {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) project: Option<ProjectWire>,
    pub(super) default_branch: Option<String>,
    web_url: Option<String>,
    /// What stands for archived.
    pub(super) is_disabled: Option<bool>,
}

impl RepositoryWire {
    /// Azure DevOps dates, describes and shares a project, not a repository.
    fn into_repository(self, organization: &str) -> CodeHostRepository {
        let project = self.project;
        let field = |of: fn(&ProjectWire) -> Option<&String>| project.as_ref().and_then(of);
        let project_name = field(|project| project.name.as_ref())
            .cloned()
            .unwrap_or_default();
        CodeHostRepository {
            host: CodeHostKind::AzureDevOps,
            external_id: self.id,
            full_path: format!("{organization}/{project_name}/{}", self.name),
            name: self.name,
            default_branch: self
                .default_branch
                .map(|name| short_branch(&name).to_string()),
            web_url: web_url(self.web_url.as_deref()),
            visibility: match field(|project| project.visibility.as_ref()).map(String::as_str) {
                Some("public") => CodeRepositoryVisibility::Public,
                _ => CodeRepositoryVisibility::Private,
            },
            last_activity_at_ms: date::parse_ms(
                field(|project| project.last_update_time.as_ref()).map(String::as_str),
            ),
            summary: field(|project| project.description.as_ref()).cloned(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConnectionWire {
    authenticated_user: Option<ConnectedUserWire>,
    location_service_data: Option<LocationWire>,
}

#[derive(Deserialize)]
struct ConnectedUserWire {
    id: Option<String>,
    /// Of any shape: only the account is looked for.
    properties: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocationWire {
    default_access_mapping_moniker: Option<String>,
    #[serde(default)]
    access_mappings: Vec<AccessMappingWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccessMappingWire {
    moniker: Option<String>,
    /// `https://dev.azure.com/NorthWind/`.
    access_point: Option<String>,
}

impl ConnectionWire {
    pub(super) fn user_id(&self) -> Option<String> {
        non_blank(self.authenticated_user.as_ref()?.id.as_deref())
    }

    /// The name the person signs in with, an e-mail mostly.
    pub(super) fn account(&self) -> Option<String> {
        let properties = self.authenticated_user.as_ref()?.properties.as_ref()?;
        non_blank(properties.pointer("/Account/$value")?.as_str())
    }

    /// The organization as Azure DevOps spells it: of the default address,
    /// else of any.
    fn organization(&self) -> Option<String> {
        let location = self.location_service_data.as_ref()?;
        let default = location.default_access_mapping_moniker.as_ref();
        let is_default =
            |mapping: &&AccessMappingWire| default.is_some() && mapping.moniker.as_ref() == default;
        let mappings = &location.access_mappings;
        mappings
            .iter()
            .filter(is_default)
            .chain(mappings)
            .filter_map(|mapping| mapping.access_point.as_deref())
            // A bare name is no address.
            .filter(|address| address.contains("://"))
            .find_map(organization_in)
    }
}

#[cfg(test)]
#[path = "repositories_tests.rs"]
mod tests;
