//! Test-only helpers of the Firebase and Pub/Sub tests: clients whose every
//! service is one wiremock server, and a capturing debug logger.

use std::sync::{Arc, Mutex};

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::client::GoogleClient;
use super::service::FIREBASE_SCOPES;
use crate::auth::host_token::testing::ScriptedTokenProvider;
use crate::auth::host_token::HostTokenAuthenticator;
use crate::auth::oauth_jwt::{ServiceAccountAuthenticator, ServiceAccountKey};
use crate::ports::DebugLogger;

pub(crate) const PKCS8_PEM: &str =
    include_str!("../../../tests/fixtures/test_rsa_private_pkcs8.pem");
/// What the mocked token endpoint answers.
pub(crate) const SERVICE_TOKEN: &str = "ya29.service-account-token";
/// The host's own access token.
pub(crate) const HOST_TOKEN: &str = "ya29.host-user-token";
/// The project every fictional answer belongs to.
pub(crate) const PROJECT: &str = "aurora-notes-demo";

/// A client authorized by a host token; every service answers at `base_url`.
pub(crate) fn host_client(base_url: &str) -> GoogleClient {
    let auth = HostTokenAuthenticator::new(
        "ana.dev@example.com",
        ScriptedTokenProvider::token(HOST_TOKEN),
    );
    GoogleClient::new(auth.into(), reqwest::Client::new()).with_base_url(base_url.to_string())
}

/// A client signed by a service account whose token endpoint is
/// `{server}/token`.
pub(crate) fn service_account_client(server: &MockServer) -> GoogleClient {
    let http = reqwest::Client::new();
    let key = ServiceAccountKey::parse_with_optional_key_id(
        "firebase-bot@aurora-notes-demo.iam.gserviceaccount.com",
        None,
        PKCS8_PEM,
    )
    .unwrap();
    let auth = ServiceAccountAuthenticator::with_token_url(
        key,
        FIREBASE_SCOPES,
        http.clone(),
        format!("{}/token", server.uri()),
    );
    GoogleClient::new(auth.into(), http).with_base_url(server.uri())
}

/// Mounts the token endpoint, expected `times` times.
pub(crate) async fn mount_token(server: &MockServer, times: u64) {
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": SERVICE_TOKEN,
            "expires_in": 3600,
            "token_type": "Bearer"
        })))
        .expect(times)
        .mount(server)
        .await;
}

/// The JSON bodies `server` received at `at`, in order.
pub(crate) async fn bodies_sent_to(server: &MockServer, at: &str) -> Vec<serde_json::Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == at)
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect()
}

/// A [`DebugLogger`] that keeps every line, in order.
#[derive(Default)]
pub(crate) struct CapturingLogger {
    messages: Mutex<Vec<String>>,
}

impl CapturingLogger {
    pub(crate) fn messages(&self) -> Vec<String> {
        self.messages.lock().unwrap().clone()
    }
}

impl DebugLogger for CapturingLogger {
    fn log(&self, message: String) {
        self.messages.lock().unwrap().push(message);
    }
}

/// `client` behind an `Arc`, as the handles hold it.
pub(crate) fn shared(client: GoogleClient) -> Arc<GoogleClient> {
    Arc::new(client)
}
