//! Firebase projects (Firebase Management API) and the Google Analytics
//! property a project is linked to.

use std::sync::Arc;

use reqwest::Method;
use serde::Deserialize;

use crate::audit::AuditBinding;
use crate::providers::google::client::GoogleClient;
use crate::providers::google::error::{GoogleApiError, GoogleRefusalReason};
use crate::providers::google::service::GoogleService;

/// The documented maximum.
const PAGE_SIZE: &str = "100";
/// `validate` only needs to know the call is authorized.
const VALIDATE_PAGE_SIZE: &str = "1";
const API_VERSION: &str = "v1beta1";
/// Prefix of a property's resource name (`properties/1234`).
const PROPERTY_PREFIX: &str = "properties/";

/// A Firebase project.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FirebaseProjectInfo {
    /// The globally unique project id, e.g. `aurora-notes-demo`.
    pub project_id: String,
    /// The Google Cloud project number, when Google sends it.
    pub project_number: Option<String>,
    /// The name shown in the console; the project id when it has none.
    pub display_name: String,
    pub state: FirebaseProjectState,
    /// Default resources, each absent until the project uses it.
    pub hosting_site: Option<String>,
    pub realtime_database_instance: Option<String>,
    pub storage_bucket: Option<String>,
    pub location_id: Option<String>,
}

/// Lifecycle state of a Firebase project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FirebaseProjectState {
    Active,
    Deleted,
    /// Google sent no state, or one the core does not know.
    Unknown,
}

/// The Google Analytics property a Firebase project is linked to.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AnalyticsPropertyInfo {
    /// The numeric property id, as `GoogleAnalyticsReports` takes it.
    pub property_id: String,
    pub display_name: Option<String>,
}

/// Lists and reads Firebase projects. Reached via
/// [`crate::FirebaseProvider::projects`].
#[derive(uniffi::Object)]
pub struct FirebaseProjects {
    client: Arc<GoogleClient>,
    audit: AuditBinding,
}

impl FirebaseProjects {
    pub(crate) fn new(client: Arc<GoogleClient>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { client, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl FirebaseProjects {
    /// Every project the account can see (all pages), sorted by name.
    ///
    /// # Errors
    /// [`GoogleApiError`]: `Refused` when Google refuses, `Core` otherwise.
    pub async fn fetch_projects(&self) -> Result<Vec<FirebaseProjectInfo>, GoogleApiError> {
        self.audit
            .run("firebase_projects.fetch_projects", async {
                let request = self
                    .client
                    .request(
                        GoogleService::FirebaseManagement,
                        Method::GET,
                        &[API_VERSION, "projects"],
                    )?
                    .query("pageSize", PAGE_SIZE);
                let mut projects: Vec<FirebaseProjectInfo> = self
                    .client
                    .fetch_all(request, |page: ProjectsPage| {
                        (page.results, page.next_page_token)
                    })
                    .await?
                    .into_iter()
                    .filter_map(ProjectDto::into_info)
                    .collect();
                projects.sort_by_cached_key(|project| {
                    (
                        project.display_name.to_lowercase(),
                        project.project_id.clone(),
                    )
                });
                Ok(projects)
            })
            .await
    }

    /// One project.
    ///
    /// # Errors
    /// As [`Self::fetch_projects`]; `NotFound` for an unknown project.
    pub async fn fetch_project(
        &self,
        project_id: String,
    ) -> Result<FirebaseProjectInfo, GoogleApiError> {
        self.audit
            .run("firebase_projects.fetch_project", async {
                let request = self.client.request(
                    GoogleService::FirebaseManagement,
                    Method::GET,
                    &[API_VERSION, "projects", &project_id],
                )?;
                self.client
                    .fetch::<ProjectDto>(&request)
                    .await?
                    .into_info()
                    .ok_or_else(|| GoogleApiError::decode("the project has no id"))
            })
            .await
    }

    /// The Google Analytics property the project is linked to, or `None` when
    /// it has none.
    ///
    /// # Errors
    /// As [`Self::fetch_projects`].
    pub async fn fetch_analytics_property(
        &self,
        project_id: String,
    ) -> Result<Option<AnalyticsPropertyInfo>, GoogleApiError> {
        self.audit
            .run(
                "firebase_projects.fetch_analytics_property",
                analytics_property(&self.client, &project_id),
            )
            .await
    }
}

/// `GET projects/{id}/analyticsDetails`. A 404 means Analytics was never
/// enabled for the project.
pub(super) async fn analytics_property(
    client: &GoogleClient,
    project_id: &str,
) -> Result<Option<AnalyticsPropertyInfo>, GoogleApiError> {
    let request = client.request(
        GoogleService::FirebaseManagement,
        Method::GET,
        &[API_VERSION, "projects", project_id, "analyticsDetails"],
    )?;
    let details: AnalyticsDetailsDto = match client.fetch(&request).await {
        Ok(details) => details,
        Err(err) if err.refusal_reason() == Some(GoogleRefusalReason::NotFound) => return Ok(None),
        Err(err) => return Err(err),
    };
    Ok(details.analytics_property.and_then(|property| {
        let id = property.id?;
        let id = id.strip_prefix(PROPERTY_PREFIX).unwrap_or(&id).trim();
        (!id.is_empty()).then(|| AnalyticsPropertyInfo {
            property_id: id.to_string(),
            display_name: property.display_name,
        })
    }))
}

/// Cheap credential check: one project of the first page.
pub(super) async fn validate(client: &GoogleClient) -> Result<(), GoogleApiError> {
    let request = client
        .request(
            GoogleService::FirebaseManagement,
            Method::GET,
            &[API_VERSION, "projects"],
        )?
        .query("pageSize", VALIDATE_PAGE_SIZE);
    client.fetch::<ProjectsPage>(&request).await.map(|_| ())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectsPage {
    #[serde(default)]
    results: Vec<ProjectDto>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectDto {
    project_id: Option<String>,
    project_number: Option<String>,
    display_name: Option<String>,
    state: Option<String>,
    #[serde(default)]
    resources: ResourcesDto,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ResourcesDto {
    hosting_site: Option<String>,
    realtime_database_instance: Option<String>,
    storage_bucket: Option<String>,
    location_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnalyticsDetailsDto {
    analytics_property: Option<AnalyticsPropertyDto>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnalyticsPropertyDto {
    id: Option<String>,
    display_name: Option<String>,
}

impl ProjectDto {
    /// `None` without a project id: nothing can be asked about it.
    fn into_info(self) -> Option<FirebaseProjectInfo> {
        let project_id = self.project_id.filter(|id| !id.is_empty())?;
        Some(FirebaseProjectInfo {
            display_name: self
                .display_name
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| project_id.clone()),
            project_id,
            project_number: self.project_number,
            state: match self.state.as_deref() {
                Some("ACTIVE") => FirebaseProjectState::Active,
                Some("DELETED") => FirebaseProjectState::Deleted,
                _ => FirebaseProjectState::Unknown,
            },
            hosting_site: self.resources.hosting_site,
            realtime_database_instance: self.resources.realtime_database_instance,
            storage_bucket: self.resources.storage_bucket,
            location_id: self.resources.location_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::providers::google::test_support::{host_client, shared, PROJECT};

    fn projects(server: &MockServer) -> Arc<FirebaseProjects> {
        FirebaseProjects::new(shared(host_client(&server.uri())), AuditBinding::default())
    }

    #[tokio::test]
    async fn every_page_is_listed_by_name() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1beta1/projects"))
            .and(query_param("pageSize", "100"))
            .and(query_param_is_missing("pageToken"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": [
                    {"projectId": "zeta-demo", "displayName": "zeta", "state": "DELETED"},
                    {"projectId": "", "displayName": "No id"}
                ],
                "nextPageToken": "p2"
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/v1beta1/projects"))
            .and(query_param("pageToken", "p2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": [
                    {"projectId": PROJECT, "projectNumber": "123456789012",
                     "displayName": "Aurora Notes", "state": "ACTIVE",
                     "resources": {"hostingSite": PROJECT, "storageBucket": "aurora.example.com",
                                   "locationId": "us-central"}},
                    {"projectId": "beta-demo", "displayName": " ", "state": "NEW_STATE"}
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let listed = projects(&server).fetch_projects().await.unwrap();

        let names: Vec<&str> = listed.iter().map(|p| p.display_name.as_str()).collect();
        assert_eq!(names, ["Aurora Notes", "beta-demo", "zeta"]);
        assert_eq!(listed[0].state, FirebaseProjectState::Active);
        assert_eq!(listed[0].project_number.as_deref(), Some("123456789012"));
        assert_eq!(listed[0].hosting_site.as_deref(), Some(PROJECT));
        assert_eq!(listed[0].realtime_database_instance, None);
        assert_eq!(listed[1].state, FirebaseProjectState::Unknown);
        assert_eq!(listed[2].state, FirebaseProjectState::Deleted);
    }

    #[tokio::test]
    async fn an_account_without_projects_has_an_empty_list() {
        let server = MockServer::start().await;
        Mock::given(path("/v1beta1/projects"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .mount(&server)
            .await;
        assert_eq!(projects(&server).fetch_projects().await.unwrap(), []);
    }

    #[tokio::test]
    async fn the_analytics_property_is_its_bare_id_or_none() {
        let server = MockServer::start().await;
        let details = |id: &str| format!("/v1beta1/projects/{id}/analyticsDetails");
        Mock::given(path(details("linked")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "analyticsProperty": {"id": "properties/4321", "displayName": "Aurora"}
            })))
            .mount(&server)
            .await;
        Mock::given(path(details("unlinked")))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .mount(&server)
            .await;
        Mock::given(path(details("never")))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(path(details("denied")))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let projects = projects(&server);
        let property = |id: &str| projects.fetch_analytics_property(id.to_string());
        assert_eq!(
            property("linked").await.unwrap(),
            Some(AnalyticsPropertyInfo {
                property_id: "4321".into(),
                display_name: Some("Aurora".into())
            })
        );
        assert_eq!(property("unlinked").await.unwrap(), None);
        assert_eq!(property("never").await.unwrap(), None);
        assert_eq!(
            property("denied").await.err().unwrap().refusal_reason(),
            Some(GoogleRefusalReason::PermissionDenied)
        );
    }

    #[tokio::test]
    async fn one_project_is_read_by_id() {
        let server = MockServer::start().await;
        Mock::given(path(format!("/v1beta1/projects/{PROJECT}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"projectId": PROJECT})))
            .mount(&server)
            .await;
        let project = projects(&server)
            .fetch_project(PROJECT.into())
            .await
            .unwrap();
        assert_eq!(project.display_name, PROJECT);
    }
}
