//! Firebase App Distribution: the recent releases of an app.

use std::sync::Arc;

use reqwest::Method;
use serde::Deserialize;

use crate::audit::AuditBinding;
use crate::providers::google::client::GoogleClient;
use crate::providers::google::error::GoogleApiError;
use crate::providers::google::service::GoogleService;

const API_VERSION: &str = "v1";
/// Only the recent ones matter: a release is matched to a recent build.
const PAGE_SIZE: &str = "10";

/// A release handed to testers. Google's signed download address is left
/// out on purpose: it is a credential.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AppDistributionReleaseInfo {
    /// The last segment of its resource name.
    pub id: String,
    /// The version name, e.g. `2.5.0`.
    pub display_version: Option<String>,
    /// The version code or build number.
    pub build_version: Option<String>,
    /// UTC, always with milliseconds: `2026-12-07T10:25:00.123Z`.
    pub create_time: String,
    /// The release in the Firebase console. Always `https`.
    pub console_url: Option<String>,
}

/// Reads App Distribution releases. Reached via
/// [`crate::FirebaseProvider::app_distribution`]. Google accepts only the
/// `cloud-platform` scope here: a Google sign-in must have granted it.
#[derive(uniffi::Object)]
pub struct AppDistributionReleases {
    client: Arc<GoogleClient>,
    audit: AuditBinding,
}

impl AppDistributionReleases {
    pub(crate) fn new(client: Arc<GoogleClient>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { client, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl AppDistributionReleases {
    /// The ten latest releases of an app, newest first. The project comes
    /// from the app id (`1:<project number>:<platform>:<hash>`).
    ///
    /// # Errors
    /// [`GoogleApiError::InvalidArgument`] without a request for an id of
    /// another shape; `Refused` / `ScopeInsufficient` when the Google sign-in
    /// lacks `cloud-platform`.
    pub async fn fetch_releases(
        &self,
        firebase_app_id: String,
    ) -> Result<Vec<AppDistributionReleaseInfo>, GoogleApiError> {
        self.audit
            .run("app_distribution.fetch_releases", async {
                let project_number = project_number(&firebase_app_id).ok_or_else(|| {
                    GoogleApiError::invalid_argument("the Firebase app id has no project number")
                })?;
                let request = self
                    .client
                    .request(
                        GoogleService::AppDistribution,
                        Method::GET,
                        &[
                            API_VERSION,
                            "projects",
                            project_number,
                            "apps",
                            &firebase_app_id,
                            "releases",
                        ],
                    )?
                    .query("pageSize", PAGE_SIZE)
                    .query("orderBy", "createTime desc");
                let page: ReleasesDto = self.client.fetch(&request).await?;
                let mut releases: Vec<AppDistributionReleaseInfo> = page
                    .releases
                    .into_iter()
                    .filter_map(ReleaseDto::into_info)
                    .collect();
                // Fixed-width UTC times: text order is time order.
                releases.sort_by(|a, b| b.create_time.cmp(&a.create_time));
                Ok(releases)
            })
            .await
    }
}

/// The second segment of `1:<number>:<platform>:<hash>`.
fn project_number(app_id: &str) -> Option<&str> {
    let segments: Vec<&str> = app_id.split(':').filter(|s| !s.is_empty()).collect();
    let number = segments.get(1).filter(|_| segments.len() >= 4)?;
    number.bytes().all(|b| b.is_ascii_digit()).then_some(number)
}

/// Google's UTC timestamp (0 to 9 fraction digits) with exactly three, or
/// `None` for anything else.
fn milliseconds(time: &str) -> Option<String> {
    let time = time.strip_suffix('Z')?;
    let (seconds, fraction) = time.split_once('.').unwrap_or((time, ""));
    let is_time = seconds.len() == "2026-12-07T10:25:00".len()
        && seconds
            .bytes()
            .zip(b"0000-00-00T00:00:00")
            .all(|(byte, shape)| match shape {
                b'0' => byte.is_ascii_digit(),
                _ => byte == *shape,
            });
    if !is_time || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let kept: String = fraction.chars().take(3).collect();
    Some(format!("{seconds}.{kept:0<3}Z"))
}

#[derive(Deserialize)]
struct ReleasesDto {
    #[serde(default)]
    releases: Vec<ReleaseDto>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseDto {
    name: Option<String>,
    display_version: Option<String>,
    build_version: Option<String>,
    create_time: Option<String>,
    firebase_console_uri: Option<String>,
}

impl ReleaseDto {
    /// `None` without an id or a readable time: it cannot be matched.
    fn into_info(self) -> Option<AppDistributionReleaseInfo> {
        let name = self.name?;
        let id = name.rsplit('/').find(|segment| !segment.is_empty())?;
        Some(AppDistributionReleaseInfo {
            id: id.to_string(),
            display_version: self.display_version,
            build_version: self.build_version,
            create_time: milliseconds(&self.create_time?)?,
            console_url: self
                .firebase_console_uri
                .filter(|url| url.starts_with("https://")),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::audit::testing::RecordingSink;
    use crate::audit::NetworkAuditProvider;
    use crate::providers::google::test_support::{host_client, shared};

    const APP: &str = "1:123456789012:android:0a1b2c3d";
    const RELEASES: &str =
        "/v1/projects/123456789012/apps/1:123456789012:android:0a1b2c3d/releases";

    #[tokio::test]
    async fn releases_are_listed_newest_first_without_their_download_address() {
        let server = MockServer::start().await;
        let release = |id: &str, time: &str| json!({"name": format!("projects/1/apps/a/releases/{id}"), "createTime": time});
        let mut full = release("r2", "2026-12-07T10:25:00.123456Z");
        full["displayVersion"] = "2.5.0".into();
        full["buildVersion"] = "250".into();
        full["firebaseConsoleUri"] = "https://console.firebase.google.com/x".into();
        full["binaryDownloadUri"] = "https://signed.example.com/app.apk?sig=s3cret".into();
        let mut unsafe_link = release("r3", "2026-12-07T10:25:00Z");
        unsafe_link["firebaseConsoleUri"] = "javascript:alert(1)".into();
        Mock::given(path(RELEASES))
            .and(query_param("pageSize", "10"))
            .and(query_param("orderBy", "createTime desc"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"releases": [
                    release("r1", "2026-12-01T10:00:00Z"), unsafe_link, full,
                    release("bad-time", "yesterday"), {"createTime": "2026-12-01T10:00:00Z"}
                ]})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let sink = RecordingSink::new(true);
        let audit = AuditBinding::new(Some(
            sink.target(None, NetworkAuditProvider::Firebase)
                .redacting_credentials(),
        ));

        let releases = AppDistributionReleases::new(shared(host_client(&server.uri())), audit)
            .fetch_releases(APP.into())
            .await
            .unwrap();

        let ids: Vec<&str> = releases.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["r2", "r3", "r1"]);
        assert_eq!(
            releases[0],
            AppDistributionReleaseInfo {
                id: "r2".into(),
                display_version: Some("2.5.0".into()),
                build_version: Some("250".into()),
                create_time: "2026-12-07T10:25:00.123Z".into(),
                console_url: Some("https://console.firebase.google.com/x".into())
            }
        );
        assert_eq!(releases[1].console_url, None);
        let audited = sink.entries()[0].response_body.clone().unwrap();
        assert!(!audited.contains("s3cret"), "{audited}");
        assert!(audited.contains(r#""binaryDownloadUri":"[redacted]""#));
    }

    #[tokio::test]
    async fn an_id_without_a_project_number_sends_nothing() {
        let server = MockServer::start().await;
        let releases = AppDistributionReleases::new(
            shared(host_client(&server.uri())),
            AuditBinding::default(),
        );
        for id in ["", "1:123", "1:abc:ios:0a", "com.example.app", "1::ios:0a"] {
            assert!(
                matches!(
                    releases.fetch_releases(id.into()).await,
                    Err(GoogleApiError::InvalidArgument { .. })
                ),
                "{id}"
            );
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn times_have_exactly_milliseconds() {
        for (time, expected) in [
            ("2026-12-07T10:25:00Z", Some("2026-12-07T10:25:00.000Z")),
            ("2026-12-07T10:25:00.5Z", Some("2026-12-07T10:25:00.500Z")),
            (
                "2026-12-07T10:25:00.123456789Z",
                Some("2026-12-07T10:25:00.123Z"),
            ),
            ("2026-12-07T10:25:00", None),
            ("2026-12-07 10:25:00Z", None),
            ("2026-12-07T10:25:00.xZ", None),
            ("Z", None),
        ] {
            assert_eq!(milliseconds(time).as_deref(), expected, "{time}");
        }
    }
}
