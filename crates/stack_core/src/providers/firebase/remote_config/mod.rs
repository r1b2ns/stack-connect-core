//! Firebase Remote Config: the published template with its ETag, publishing
//! on top of it, and the versions published before.
//!
//! [`model`] is what the host edits and [`codec`] its JSON; [`edit`] changes
//! one condition in place; [`snapshot`], [`differ`] and [`contents`] read and
//! compare versions, [`json_text`], [`line_diff`] and [`text_change`] their
//! values.

mod codec;
pub(crate) mod contents;
pub(crate) mod diff;
pub(crate) mod differ;
mod edit;
pub(crate) mod json_text;
pub(crate) mod line_diff;
pub(crate) mod model;
pub(crate) mod snapshot;
pub(crate) mod text_change;
pub(crate) mod version;

use std::collections::VecDeque;
use std::sync::Arc;

use reqwest::header::{HeaderMap, ACCEPT_ENCODING, ETAG, IF_MATCH};
use reqwest::Method;
use serde::Deserialize;
use tokio::sync::Mutex;

use crate::audit::AuditBinding;
use crate::providers::google::client::{next_token, GoogleClient, GoogleRequest};
use crate::providers::google::error::{GoogleApiError, GoogleRefusalReason};
use crate::providers::google::service::GoogleService;

use json_text::JsonText;
use model::{RemoteConfigConditionInfo, RemoteConfigRevision, RemoteConfigTemplateInfo};
use snapshot::{parse_template, remote_config_snapshot, RemoteConfigSnapshotInfo};
use version::{RemoteConfigVersionInfo, VersionDto};

const API_VERSION: &str = "v1";
const RESOURCE: &str = "remoteConfig";
const VERSIONS_PAGE_SIZE: &str = "25";
/// How many versions stay in memory.
const SNAPSHOT_CACHE_LIMIT: usize = 20;
/// "Whatever is published now": it would overwrite someone else's change.
const ANY_ETAG: &str = "*";

/// One page of the version list, newest first.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RemoteConfigVersionPage {
    pub versions: Vec<RemoteConfigVersionInfo>,
    /// `None` on the last page.
    pub next_page_token: Option<String>,
}

/// Reads and publishes the Remote Config template of a project. Reached via
/// [`crate::FirebaseProvider::remote_config`].
///
/// Every publish goes on top of the ETag of the template it started from. A
/// template changed meanwhile makes Google refuse it (`Refused` /
/// `Conflict`): read it again, apply the edit on top and publish once more.
///
/// Keep the handle while a history is open: published versions never change,
/// so the last 20 read stay in its memory (never on disk).
#[derive(uniffi::Object)]
pub struct RemoteConfigTemplates {
    client: Arc<GoogleClient>,
    audit: AuditBinding,
    /// The most recently used last.
    snapshots: Mutex<VecDeque<CachedSnapshot>>,
}

struct CachedSnapshot {
    project_id: String,
    snapshot: RemoteConfigSnapshotInfo,
}

/// The template as read, before decoding.
struct Published {
    json: JsonText,
    etag: Option<String>,
}

impl Published {
    fn into_revision(self) -> Result<RemoteConfigRevision, GoogleApiError> {
        Ok(RemoteConfigRevision {
            template: codec::decode_template(&self.json)?,
            etag: self.etag,
        })
    }
}

impl RemoteConfigTemplates {
    pub(crate) fn new(client: Arc<GoogleClient>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self {
            client,
            audit,
            snapshots: Mutex::new(VecDeque::new()),
        })
    }

    fn request(
        &self,
        method: Method,
        project_id: &str,
        resource: &str,
    ) -> Result<GoogleRequest, GoogleApiError> {
        self.client.request(
            GoogleService::RemoteConfig,
            method,
            &[API_VERSION, "projects", project_id, resource],
        )
    }

    /// The template request. The API only answers with an ETag when gzip is
    /// accepted.
    fn template_request(&self, project_id: &str) -> Result<GoogleRequest, GoogleApiError> {
        Ok(self
            .request(Method::GET, project_id, RESOURCE)?
            .header(ACCEPT_ENCODING, "gzip"))
    }

    async fn read(&self, project_id: &str) -> Result<Published, GoogleApiError> {
        let reply = self
            .client
            .send(&self.template_request(project_id)?)
            .await?;
        Ok(Published {
            json: parse_template(&reply.body)?,
            etag: etag(&reply.headers),
        })
    }

    /// Publishes (or only validates) `template` on top of `etag`.
    async fn put(
        &self,
        project_id: &str,
        template: &JsonText,
        etag: Option<&str>,
        validate_only: bool,
    ) -> Result<Published, GoogleApiError> {
        let etag = etag
            .map(str::trim)
            .filter(|etag| !etag.is_empty() && *etag != ANY_ETAG)
            .ok_or(GoogleApiError::MissingEtag)?;
        let mut request = self
            .request(Method::PUT, project_id, RESOURCE)?
            .header(ACCEPT_ENCODING, "gzip")
            .header(IF_MATCH, etag)
            .json(template.compact());
        if validate_only {
            request = request.query("validate_only", "true");
        }
        let reply = self.client.send(&request).await?;
        Ok(Published {
            json: parse_template(&reply.body)?,
            etag: self::etag(&reply.headers),
        })
    }

    /// Reads the published template, applies `edit` to its JSON and publishes
    /// it on top of the ETag just read.
    async fn edit(
        &self,
        project_id: &str,
        edit: impl FnOnce(JsonText) -> Result<JsonText, GoogleApiError>,
    ) -> Result<RemoteConfigRevision, GoogleApiError> {
        let latest = self.read(project_id).await?;
        if latest.etag.is_none() {
            return Err(GoogleApiError::MissingEtag);
        }
        let edited = edit(edit::publishable(latest.json))?;
        self.put(project_id, &edited, latest.etag.as_deref(), false)
            .await?
            .into_revision()
    }

    /// The version from memory, now the most recently used.
    async fn cached(&self, project_id: &str, number: &str) -> Option<RemoteConfigSnapshotInfo> {
        let mut snapshots = self.snapshots.lock().await;
        let index = snapshots
            .iter()
            .position(|c| c.project_id == project_id && c.snapshot.version.number == number)?;
        let cached = snapshots.remove(index)?;
        let snapshot = cached.snapshot.clone();
        snapshots.push_back(cached);
        Some(snapshot)
    }

    async fn remember(&self, project_id: &str, snapshot: &RemoteConfigSnapshotInfo) {
        let mut snapshots = self.snapshots.lock().await;
        // Two reads of the same version may have run at once.
        snapshots.retain(|c| {
            c.project_id != project_id || c.snapshot.version.number != snapshot.version.number
        });
        snapshots.push_back(CachedSnapshot {
            project_id: project_id.to_string(),
            snapshot: snapshot.clone(),
        });
        if snapshots.len() > SNAPSHOT_CACHE_LIMIT {
            snapshots.pop_front();
        }
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl RemoteConfigTemplates {
    /// The published template and its ETag. A project that never published
    /// one has an empty template.
    ///
    /// # Errors
    /// `Refused` when Google refuses; `Core` / `Decode` for a template the
    /// core cannot read.
    pub async fn fetch_template(
        &self,
        project_id: String,
    ) -> Result<RemoteConfigRevision, GoogleApiError> {
        self.audit
            .run("remote_config.fetch_template", async {
                self.read(&project_id).await?.into_revision()
            })
            .await
    }

    /// Publishes `template` on top of `etag`, the one of the revision it was
    /// edited from, and returns it as stored, with its new version and ETag.
    ///
    /// Every group of `template.groups` is kept even without parameters. A
    /// value for a condition the template does not have is not sent, and the
    /// version never is.
    ///
    /// # Errors
    /// - [`GoogleApiError::MissingEtag`] without a request when there is no
    ///   ETag, or for `*`: it would overwrite whatever changed meanwhile.
    /// - [`GoogleApiError::DuplicateName`] / `InvalidArgument` without a
    ///   request for a name used twice.
    /// - `Refused` / `Conflict` when the template changed since it was read,
    ///   `InvalidRequest` when Remote Config rejects the content.
    pub async fn publish(
        &self,
        project_id: String,
        template: RemoteConfigTemplateInfo,
        etag: Option<String>,
    ) -> Result<RemoteConfigRevision, GoogleApiError> {
        self.audit
            .run("remote_config.publish", async {
                let template = codec::encode_template(&template)?;
                self.put(&project_id, &template, etag.as_deref(), false)
                    .await?
                    .into_revision()
            })
            .await
    }

    /// Asks Remote Config whether it would accept [`Self::publish`], without
    /// publishing anything.
    ///
    /// # Errors
    /// As [`Self::publish`].
    pub async fn validate(
        &self,
        project_id: String,
        template: RemoteConfigTemplateInfo,
        etag: Option<String>,
    ) -> Result<(), GoogleApiError> {
        self.audit
            .run("remote_config.validate", async {
                let template = codec::encode_template(&template)?;
                self.put(&project_id, &template, etag.as_deref(), true)
                    .await
                    .map(|_| ())
            })
            .await
    }

    /// Adds `condition` to the published template, last (the lowest
    /// priority), and publishes it. Everything else is sent back exactly as
    /// read.
    ///
    /// # Errors
    /// [`GoogleApiError::DuplicateName`] when the name is taken and
    /// [`GoogleApiError::MissingEtag`], both with nothing published; `Refused`
    /// / `Conflict` when the template changed between the two requests.
    pub async fn append_condition(
        &self,
        project_id: String,
        condition: RemoteConfigConditionInfo,
    ) -> Result<RemoteConfigRevision, GoogleApiError> {
        self.audit
            .run(
                "remote_config.append_condition",
                self.edit(&project_id, |template| {
                    edit::append_condition(template, &condition)
                }),
            )
            .await
    }

    /// Replaces the condition named `original_name` in the published
    /// template, at the same priority, and publishes it. A new name follows
    /// into the values of every parameter.
    ///
    /// # Errors
    /// [`GoogleApiError::ConditionNotFound`] when it was deleted meanwhile;
    /// otherwise as [`Self::append_condition`].
    pub async fn replace_condition(
        &self,
        project_id: String,
        original_name: String,
        condition: RemoteConfigConditionInfo,
    ) -> Result<RemoteConfigRevision, GoogleApiError> {
        self.audit
            .run(
                "remote_config.replace_condition",
                self.edit(&project_id, |template| {
                    edit::replace_condition(template, &original_name, &condition)
                }),
            )
            .await
    }

    /// One page of the published versions, newest first. Google keeps 300,
    /// for 90 days.
    ///
    /// # Errors
    /// `Refused` when Google refuses.
    pub async fn fetch_versions(
        &self,
        project_id: String,
        page_token: Option<String>,
    ) -> Result<RemoteConfigVersionPage, GoogleApiError> {
        self.audit
            .run("remote_config.fetch_versions", async {
                let request = self
                    .request(Method::GET, &project_id, "remoteConfig:listVersions")?
                    .query("pageSize", VERSIONS_PAGE_SIZE)
                    .query_opt("pageToken", page_token.as_deref());
                let page: VersionsPageDto = self.client.fetch(&request).await?;
                Ok(RemoteConfigVersionPage {
                    versions: page
                        .versions
                        .into_iter()
                        .filter_map(VersionDto::into_info)
                        .collect(),
                    next_page_token: next_token(page.next_page_token),
                })
            })
            .await
    }

    /// The content of `version`, from memory when this handle read it before.
    ///
    /// # Errors
    /// [`GoogleApiError::VersionExpired`] when Google no longer keeps it;
    /// `Core` / `Decode` for a template the core cannot read (the message
    /// never quotes it).
    pub async fn fetch_snapshot(
        &self,
        project_id: String,
        version: RemoteConfigVersionInfo,
    ) -> Result<RemoteConfigSnapshotInfo, GoogleApiError> {
        self.audit
            .run("remote_config.fetch_snapshot", async {
                if let Some(snapshot) = self.cached(&project_id, &version.number).await {
                    return Ok(snapshot);
                }
                let request = self
                    .template_request(&project_id)?
                    .query("versionNumber", &version.number);
                let reply = self.client.send(&request).await.map_err(|error| {
                    if error.refusal_reason() == Some(GoogleRefusalReason::NotFound) {
                        GoogleApiError::VersionExpired {
                            version: version.number.clone(),
                        }
                    } else {
                        error
                    }
                })?;
                let snapshot = remote_config_snapshot(version, &reply.body)?;
                self.remember(&project_id, &snapshot).await;
                Ok(snapshot)
            })
            .await
    }
}

/// The `ETag` header; `None` when absent or empty.
fn etag(headers: &HeaderMap) -> Option<String> {
    headers
        .get(ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|etag| !etag.is_empty())
        .map(str::to_string)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VersionsPageDto {
    #[serde(default)]
    versions: Vec<VersionDto>,
    next_page_token: Option<String>,
}

#[cfg(test)]
mod tests {
    //! The iOS app's `RemoteConfigHistoryServiceTests` and the service part of
    //! `RemoteConfigCreateConditionTests`, over HTTP.

    use std::io::Write;

    use serde_json::{json, Value};
    use wiremock::matchers::{header, method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::version::testing::version;
    use super::*;
    use crate::error::StackError;
    use crate::providers::google::test_support::{host_client, shared, PROJECT};

    const TEMPLATE_PATH: &str = "/v1/projects/aurora-notes-demo/remoteConfig";
    const VERSIONS_PATH: &str = "/v1/projects/aurora-notes-demo/remoteConfig:listVersions";

    fn remote_config(server: &MockServer) -> Arc<RemoteConfigTemplates> {
        RemoteConfigTemplates::new(shared(host_client(&server.uri())), AuditBinding::default())
    }

    fn published() -> Value {
        json!({
            "conditions": [{"name": "Beta", "expression": "percent <= 10", "future": 1}],
            "parameters": {"banner": {"defaultValue": {"value": "on"},
                                      "conditionalValues": {"Beta": {"value": "off"}}}},
            "parameterGroups": {"Shop": {"description": "Buy", "parameters": {
                "fee": {"conditionalValues": {"Beta": {"rolloutValue": {"rolloutId": "r", "percent": 5}}}}}}},
            "version": {"versionNumber": "7"},
            "futureTopLevel": [1]
        })
    }

    async fn mount_template(server: &MockServer, etag: Option<&str>) {
        let mut answer = ResponseTemplate::new(200).set_body_json(published());
        if let Some(etag) = etag {
            answer = answer.insert_header("ETag", etag);
        }
        Mock::given(method("GET"))
            .and(path(TEMPLATE_PATH))
            .and(header("accept-encoding", "gzip"))
            .respond_with(answer)
            .mount(server)
            .await;
    }

    /// Accepts a publish on top of `etag-7`, and nothing else.
    async fn mount_publish(server: &MockServer, times: u64) {
        Mock::given(method("PUT"))
            .and(path(TEMPLATE_PATH))
            .and(header("if-match", "etag-7"))
            .and(query_param_is_missing("validate_only"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "etag-8")
                    .set_body_json(json!({"version": {"versionNumber": "8"}})),
            )
            .expect(times)
            .mount(server)
            .await;
    }

    fn condition(name: &str) -> RemoteConfigConditionInfo {
        RemoteConfigConditionInfo {
            name: name.into(),
            expression: Some("true".into()),
            tag_color: None,
            description: None,
            extra_json: None,
        }
    }

    async fn sent(server: &MockServer) -> Vec<Value> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.method.as_str() == "PUT")
            .map(|request| serde_json::from_slice(&request.body).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn the_template_comes_with_its_etag_through_gzip() {
        let server = MockServer::start().await;
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(published().to_string().as_bytes()).unwrap();
        Mock::given(path(TEMPLATE_PATH))
            .and(header("accept-encoding", "gzip"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-encoding", "gzip")
                    .insert_header("ETag", "etag-7")
                    .set_body_bytes(gzip.finish().unwrap()),
            )
            .mount(&server)
            .await;
        let revision = remote_config(&server)
            .fetch_template(PROJECT.into())
            .await
            .unwrap();
        assert_eq!(revision.etag.as_deref(), Some("etag-7"));
        assert_eq!(revision.template.parameters.len(), 2);
        assert_eq!(revision.template.version.unwrap().number, "7");
    }

    #[tokio::test]
    async fn publishing_sends_the_edited_template_on_top_of_its_etag() {
        let server = MockServer::start().await;
        mount_template(&server, Some("etag-7")).await;
        mount_publish(&server, 1).await;
        let remote_config = remote_config(&server);
        let mut revision = remote_config.fetch_template(PROJECT.into()).await.unwrap();
        revision.template.conditions[0].description = Some("Testers".into());

        let stored = remote_config
            .publish(PROJECT.into(), revision.template, revision.etag)
            .await
            .unwrap();

        assert_eq!(stored.etag.as_deref(), Some("etag-8"));
        assert_eq!(stored.template.version.unwrap().number, "8");
        let mut expected = published();
        expected["conditions"][0]["description"] = "Testers".into();
        expected.as_object_mut().unwrap().remove("version");
        assert_eq!(sent(&server).await, [expected]);
    }

    #[tokio::test]
    async fn nothing_is_published_without_an_etag() {
        let server = MockServer::start().await;
        mount_template(&server, None).await;
        mount_publish(&server, 0).await;
        let remote_config = remote_config(&server);
        let revision = remote_config.fetch_template(PROJECT.into()).await.unwrap();
        assert_eq!(revision.etag, None);
        for etag in [
            None,
            Some(String::new()),
            Some(" ".into()),
            Some("*".into()),
        ] {
            assert!(
                matches!(
                    remote_config
                        .publish(PROJECT.into(), revision.template.clone(), etag.clone())
                        .await,
                    Err(GoogleApiError::MissingEtag)
                ),
                "{etag:?}"
            );
        }
        assert!(matches!(
            remote_config
                .validate(PROJECT.into(), revision.template.clone(), None)
                .await,
            Err(GoogleApiError::MissingEtag)
        ));
        assert!(matches!(
            remote_config
                .append_condition(PROJECT.into(), condition("New"))
                .await,
            Err(GoogleApiError::MissingEtag)
        ));
        assert!(matches!(
            remote_config
                .replace_condition(PROJECT.into(), "Beta".into(), condition("New"))
                .await,
            Err(GoogleApiError::MissingEtag)
        ));
        assert!(sent(&server).await.is_empty());
    }

    #[tokio::test]
    async fn a_template_changed_meanwhile_is_a_conflict() {
        for status in [409, 412] {
            let server = MockServer::start().await;
            mount_template(&server, Some("etag-7")).await;
            Mock::given(method("PUT"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&server)
                .await;
            let error = remote_config(&server)
                .append_condition(PROJECT.into(), condition("New"))
                .await
                .err()
                .unwrap();
            assert_eq!(error.refusal_reason(), Some(GoogleRefusalReason::Conflict));
        }
    }

    #[tokio::test]
    async fn validating_publishes_nothing() {
        let server = MockServer::start().await;
        mount_publish(&server, 0).await;
        Mock::given(method("PUT"))
            .and(query_param("validate_only", "true"))
            .and(header("if-match", "etag-7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let template = codec::decode_template(&parse_template("{}").unwrap()).unwrap();
        remote_config(&server)
            .validate(PROJECT.into(), template, Some("etag-7".into()))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_condition_is_appended_to_the_latest_template() {
        let server = MockServer::start().await;
        mount_template(&server, Some("etag-7")).await;
        mount_publish(&server, 1).await;
        let stored = remote_config(&server)
            .append_condition(PROJECT.into(), condition("New"))
            .await
            .unwrap();
        assert_eq!(stored.etag.as_deref(), Some("etag-8"));
        let mut expected = published();
        expected.as_object_mut().unwrap().remove("version");
        expected["conditions"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "New", "expression": "true"}));
        assert_eq!(sent(&server).await, [expected]);
    }

    #[tokio::test]
    async fn a_taken_or_missing_name_publishes_nothing() {
        let server = MockServer::start().await;
        mount_template(&server, Some("etag-7")).await;
        mount_publish(&server, 0).await;
        let remote_config = remote_config(&server);
        assert!(matches!(
            remote_config
                .append_condition(PROJECT.into(), condition("Beta"))
                .await,
            Err(GoogleApiError::DuplicateName { .. })
        ));
        assert!(matches!(
            remote_config
                .replace_condition(PROJECT.into(), "Gone".into(), condition("X"))
                .await,
            Err(GoogleApiError::ConditionNotFound { .. })
        ));
    }

    #[tokio::test]
    async fn a_renamed_condition_is_renamed_everywhere() {
        let server = MockServer::start().await;
        mount_template(&server, Some("etag-7")).await;
        mount_publish(&server, 1).await;
        remote_config(&server)
            .replace_condition(PROJECT.into(), "Beta".into(), condition("Testers"))
            .await
            .unwrap();
        let body = &sent(&server).await[0];
        assert_eq!(
            body["conditions"],
            json!([{"name": "Testers", "expression": "true"}])
        );
        assert_eq!(
            body["parameters"]["banner"]["conditionalValues"],
            json!({"Testers": {"value": "off"}})
        );
        assert_eq!(
            body["parameterGroups"]["Shop"]["parameters"]["fee"]["conditionalValues"],
            json!({"Testers": {"rolloutValue": {"rolloutId": "r", "percent": 5}}})
        );
        assert_eq!(body["futureTopLevel"], json!([1]));
    }

    #[tokio::test]
    async fn versions_are_paged() {
        let server = MockServer::start().await;
        Mock::given(path(VERSIONS_PATH))
            .and(query_param("pageSize", "25"))
            .and(query_param_is_missing("pageToken"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "versions": [{"versionNumber": "9"}, {"updateOrigin": "CONSOLE"}, {"versionNumber": "8"}],
                "nextPageToken": "next"
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path(VERSIONS_PATH))
            .and(query_param("pageToken", "next"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"nextPageToken": ""})))
            .expect(1)
            .mount(&server)
            .await;
        let remote_config = remote_config(&server);
        let first = remote_config
            .fetch_versions(PROJECT.into(), None)
            .await
            .unwrap();
        assert_eq!(first.versions, [version("9"), version("8")]);
        assert_eq!(first.next_page_token.as_deref(), Some("next"));
        let last = remote_config
            .fetch_versions(PROJECT.into(), first.next_page_token)
            .await
            .unwrap();
        assert!(last.versions.is_empty() && last.next_page_token.is_none());
    }

    #[tokio::test]
    async fn a_version_is_read_once_and_the_least_used_is_forgotten() {
        let server = MockServer::start().await;
        Mock::given(path(TEMPLATE_PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("ETag", "never-kept")
                    .set_body_json(published()),
            )
            .mount(&server)
            .await;
        let remote_config = remote_config(&server);
        let fetch = |project: &str, number: usize| {
            remote_config.fetch_snapshot(project.into(), version(&number.to_string()))
        };
        let requests = || async { server.received_requests().await.unwrap().len() };

        for number in 1..=SNAPSHOT_CACHE_LIMIT {
            fetch(PROJECT, number).await.unwrap();
        }
        let first = fetch(PROJECT, 1).await.unwrap();
        assert_eq!(first.version.number, "1");
        assert_eq!(first.template.parameters.len(), 2);
        assert_eq!(requests().await, SNAPSHOT_CACHE_LIMIT);
        // One more forgets 2, the least recently used, and not 1.
        fetch(PROJECT, 99).await.unwrap();
        fetch(PROJECT, 1).await.unwrap();
        assert_eq!(requests().await, SNAPSHOT_CACHE_LIMIT + 1);
        fetch(PROJECT, 2).await.unwrap();
        assert_eq!(requests().await, SNAPSHOT_CACHE_LIMIT + 2);
    }

    #[tokio::test]
    async fn another_projects_version_is_another_version() {
        let server = MockServer::start().await;
        for (project, count) in [(PROJECT, 1), ("boreal-demo", 2)] {
            let parameters: serde_json::Map<String, Value> =
                (0..count).map(|i| (format!("p{i}"), json!({}))).collect();
            Mock::given(path(format!("/v1/projects/{project}/remoteConfig")))
                .and(query_param("versionNumber", "3"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"parameters": parameters})),
                )
                .expect(1)
                .mount(&server)
                .await;
        }
        let remote_config = remote_config(&server);
        for _ in 0..2 {
            for (project, count) in [(PROJECT, 1), ("boreal-demo", 2)] {
                let snapshot = remote_config
                    .fetch_snapshot(project.into(), version("3"))
                    .await
                    .unwrap();
                assert_eq!(snapshot.template.parameters.len(), count);
            }
        }
    }

    #[tokio::test]
    async fn an_expired_or_unreadable_version_is_not_remembered() {
        let server = MockServer::start().await;
        Mock::given(path(TEMPLATE_PATH))
            .and(query_param("versionNumber", "3"))
            .respond_with(ResponseTemplate::new(404))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(path(TEMPLATE_PATH))
            .and(query_param("versionNumber", "4"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"conditions": "s3cret"}"#))
            .mount(&server)
            .await;
        let remote_config = remote_config(&server);
        for _ in 0..2 {
            assert!(matches!(
                remote_config.fetch_snapshot(PROJECT.into(), version("3")).await,
                Err(GoogleApiError::VersionExpired { version }) if version == "3"
            ));
        }
        let error = remote_config
            .fetch_snapshot(PROJECT.into(), version("4"))
            .await
            .err()
            .unwrap();
        assert!(!error.to_string().contains("s3cret"));
        assert!(matches!(
            error,
            GoogleApiError::Core {
                error: StackError::Decode { .. }
            }
        ));
    }
}
