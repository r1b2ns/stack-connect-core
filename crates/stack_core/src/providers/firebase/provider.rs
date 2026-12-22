//! The connected Firebase account.

use std::sync::Arc;

use super::analytics::GoogleAnalyticsReports;
use super::app_distribution::AppDistributionReleases;
use super::apps::FirebaseApps;
use super::messaging::CloudMessaging;
use super::projects::{self, FirebaseProjects};
use super::remote_config::RemoteConfigTemplates;
use crate::audit::{AuditBinding, AuditTarget};
use crate::providers::google::client::GoogleClient;
use crate::providers::google::error::GoogleApiError;

/// A connected Firebase account, built by [`crate::connect_firebase`] or
/// [`crate::connect_firebase_with_access_token`]. Its handles share one HTTP
/// client and one token cache, so keep the provider rather than reconnecting
/// per call.
///
/// Separate from [`crate::Provider`]: Firebase has none of the store
/// capabilities, and a new [`crate::ServiceKind`] would break hosts that
/// switch over it exhaustively.
#[derive(uniffi::Object)]
pub struct FirebaseProvider {
    client: Arc<GoogleClient>,
    audit: AuditBinding,
}

impl FirebaseProvider {
    pub(crate) fn new(client: GoogleClient, audit: Option<AuditTarget>) -> Arc<Self> {
        Arc::new(Self {
            client: Arc::new(client),
            audit: AuditBinding::new(audit),
        })
    }

    /// What every handle is built from.
    fn parts(&self) -> (Arc<GoogleClient>, AuditBinding) {
        (
            Arc::clone(&self.client),
            AuditBinding::new(self.audit.target().cloned()),
        )
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl FirebaseProvider {
    /// Checks that the credentials work and can list projects, with one small
    /// request.
    ///
    /// # Errors
    /// [`GoogleApiError::Core`] for a rejected key or an ended Google
    /// sign-in, [`GoogleApiError::Refused`] when Google refuses the listing.
    pub async fn validate(&self) -> Result<(), GoogleApiError> {
        self.audit
            .run("firebase.validate", projects::validate(&self.client))
            .await
    }

    /// Projects and their linked Google Analytics property.
    pub fn projects(&self) -> Arc<FirebaseProjects> {
        let (client, audit) = self.parts();
        FirebaseProjects::new(client, audit)
    }

    /// The iOS, Android and web apps of a project.
    pub fn apps(&self) -> Arc<FirebaseApps> {
        let (client, audit) = self.parts();
        FirebaseApps::new(client, audit)
    }

    /// The Remote Config template of a project and its history. Each call
    /// makes a handle with an empty memory of versions: keep the one a
    /// history screen uses.
    pub fn remote_config(&self) -> Arc<RemoteConfigTemplates> {
        let (client, audit) = self.parts();
        RemoteConfigTemplates::new(client, audit)
    }

    /// The Google Analytics reports of a project.
    pub fn analytics(&self) -> Arc<GoogleAnalyticsReports> {
        let (client, audit) = self.parts();
        GoogleAnalyticsReports::new(client, audit)
    }

    /// Cloud Messaging: sending and delivery data.
    pub fn messaging(&self) -> Arc<CloudMessaging> {
        let (client, audit) = self.parts();
        CloudMessaging::new(client, audit)
    }

    /// The App Distribution releases of an app.
    pub fn app_distribution(&self) -> Arc<AppDistributionReleases> {
        let (client, audit) = self.parts();
        AppDistributionReleases::new(client, audit)
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::audit::testing::RecordingSink;
    use crate::audit::{NetworkAuditCredentialKind, NetworkAuditProvider};
    use crate::error::StackError;
    use crate::providers::google::test_support::{
        host_client, mount_token, service_account_client, HOST_TOKEN, SERVICE_TOKEN,
    };

    #[tokio::test]
    async fn validate_asks_for_one_project() {
        let server = MockServer::start().await;
        mount_token(&server, 1).await;
        Mock::given(path("/v1beta1/projects"))
            .and(query_param("pageSize", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .expect(2)
            .mount(&server)
            .await;
        let provider = FirebaseProvider::new(service_account_client(&server), None);
        provider.validate().await.unwrap();
        // The token is cached between calls and handles.
        provider.validate().await.unwrap();
    }

    #[tokio::test]
    async fn a_rejected_key_is_an_auth_error() {
        let server = MockServer::start().await;
        Mock::given(path("/token"))
            .respond_with(
                ResponseTemplate::new(400).set_body_string(r#"{"error":"invalid_grant"}"#),
            )
            .mount(&server)
            .await;
        let provider = FirebaseProvider::new(service_account_client(&server), None);
        assert!(matches!(
            provider.validate().await,
            Err(GoogleApiError::Core {
                error: StackError::Auth { .. }
            })
        ));
    }

    #[tokio::test]
    async fn handles_audit_into_the_accounts_sink_without_credentials() {
        let server = MockServer::start().await;
        Mock::given(path("/v1beta1/projects"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .mount(&server)
            .await;
        let sink = RecordingSink::new(true);
        let target = sink
            .target(Some("acct-1"), NetworkAuditProvider::Firebase)
            .redacting_credentials();
        let provider = FirebaseProvider::new(host_client(&server.uri()), Some(target));
        provider.projects().fetch_projects().await.unwrap();

        let entries = sink.entries();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.operation, "firebase_projects.fetch_projects");
        assert_eq!(entry.provider, NetworkAuditProvider::Firebase);
        assert_eq!(entry.account_id.as_deref(), Some("acct-1"));
        assert_eq!(
            entry.credential_kind,
            NetworkAuditCredentialKind::GoogleAccessToken
        );
        assert_eq!(entry.response_body.as_deref(), Some("{}"));
        let all = format!("{entry:?}");
        assert!(!all.contains(HOST_TOKEN) && !all.contains(SERVICE_TOKEN));
        assert!(entry
            .request_headers
            .iter()
            .any(|h| h.name == "authorization" && h.value == "Bearer [redacted]"));
    }
}
