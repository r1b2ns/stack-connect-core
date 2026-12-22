//! The authorized transport of the Firebase and Pub/Sub providers.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, CONTENT_ENCODING, CONTENT_TYPE};
use reqwest::{Method, StatusCode, Url};
use serde::de::DeserializeOwned;

use super::error::{refusal, GoogleApiError};
use super::service::GoogleService;
use crate::audit;
use crate::auth::apple_session::transport::inflate_by_encoding;
use crate::auth::google_auth::GoogleAuth;
use crate::auth::host_token::HostTokenAuthenticator;
use crate::auth::oauth_jwt::{ServiceAccountAuthenticator, ServiceAccountKey, GOOGLE_TOKEN_URL};
use crate::error::StackError;
use crate::http_debug::{send_decoding, GoogleRedactingLogger, HttpReply};
use crate::logging::redact::redact_google_body;
use crate::logging::{self, target};
use crate::ports::{AccessTokenProvider, CredentialStore, DebugLogger};

/// Bound on establishing a connection to Google.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Bound on a whole request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Hard cap on the pages of one listing, so a server that never stops
/// paginating cannot loop forever.
const MAX_PAGES: usize = 200;
/// Largest decompressed body accepted. A Remote Config template is at most a
/// couple of MB.
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const CONTENT_TYPE_JSON: &str = "application/json; charset=utf-8";

/// Credential keys the service-account paths read from the host's store.
const SECRET_CLIENT_EMAIL: &str = "clientEmail";
const SECRET_PRIVATE_KEY_ID: &str = "privateKeyId";
const SECRET_PRIVATE_KEY: &str = "privateKey";
const SECRET_TOKEN_URI: &str = "tokenUri";

/// One request to a Google API, before authorization.
#[derive(Debug, Clone)]
pub(crate) struct GoogleRequest {
    service: GoogleService,
    method: Method,
    url: Url,
    headers: Vec<(HeaderName, String)>,
    body: Option<String>,
}

impl GoogleRequest {
    /// Adds a query parameter (percent-encoded, `+` included).
    pub(crate) fn query(mut self, name: &str, value: &str) -> Self {
        self.url.query_pairs_mut().append_pair(name, value);
        self
    }

    /// [`Self::query`], when there is a value.
    pub(crate) fn query_opt(self, name: &str, value: Option<&str>) -> Self {
        match value {
            Some(value) => self.query(name, value),
            None => self,
        }
    }

    pub(crate) fn header(mut self, name: HeaderName, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    /// Sets a JSON body, already encoded.
    pub(crate) fn json(mut self, body: impl ToString) -> Self {
        self.body = Some(body.to_string());
        self
    }
}

/// Sends authorized requests to Google's APIs for one account. Shared by
/// every handle of a provider, and so is its token cache.
pub(crate) struct GoogleClient {
    http: reqwest::Client,
    auth: GoogleAuth,
    debug_logger: Option<Arc<dyn DebugLogger>>,
    /// Replaces every service's own host (tests).
    base_url: Option<String>,
}

impl GoogleClient {
    /// A client that signs for the service account `store` holds for
    /// `account_id` (`clientEmail`, `privateKey`, and optionally
    /// `privateKeyId` and `tokenUri`), asking for `scopes`.
    ///
    /// # Errors
    /// [`StackError::InvalidCredentials`] when a field is missing or the key
    /// is not a usable RSA key; [`StackError::Network`] when the HTTP client
    /// cannot be built.
    pub(crate) fn with_service_account(
        account_id: &str,
        store: &dyn CredentialStore,
        scopes: &'static str,
        debug_logger: Option<Arc<dyn DebugLogger>>,
    ) -> Result<Self, StackError> {
        let secret = |key: &str| {
            store
                .secret(account_id.to_string(), key.to_string())
                .filter(|value| !value.trim().is_empty())
        };
        let required = |key: &str| {
            secret(key).ok_or_else(|| StackError::invalid_credentials(format!("missing {key}")))
        };
        let client_email = required(SECRET_CLIENT_EMAIL)?;
        let private_key = required(SECRET_PRIVATE_KEY)?;
        let key = ServiceAccountKey::parse_with_optional_key_id(
            &client_email,
            secret(SECRET_PRIVATE_KEY_ID).as_deref(),
            &private_key,
        )?;
        let http = http_client()?;
        let token_url = token_url(secret(SECRET_TOKEN_URI).as_deref())?;
        let auth =
            ServiceAccountAuthenticator::with_token_url(key, scopes, http.clone(), token_url);
        Ok(Self::new(auth.into(), http).with_debug_logger(debug_logger))
    }

    /// A client authorized by the access token `provider` returns for
    /// `account_id`.
    ///
    /// # Errors
    /// [`StackError::InvalidCredentials`] for a blank `account_id`;
    /// [`StackError::Network`] when the HTTP client cannot be built.
    pub(crate) fn with_access_token(
        account_id: &str,
        provider: Arc<dyn AccessTokenProvider>,
        debug_logger: Option<Arc<dyn DebugLogger>>,
    ) -> Result<Self, StackError> {
        if account_id.trim().is_empty() {
            return Err(StackError::invalid_credentials("account id is empty"));
        }
        let auth = HostTokenAuthenticator::new(account_id, provider);
        Ok(Self::new(auth.into(), http_client()?).with_debug_logger(debug_logger))
    }

    pub(crate) fn new(auth: GoogleAuth, http: reqwest::Client) -> Self {
        Self {
            http,
            auth,
            debug_logger: None,
            base_url: None,
        }
    }

    /// Sends every service's requests to `base_url`.
    #[cfg(test)]
    pub(crate) fn with_base_url(mut self, base_url: String) -> Self {
        self.base_url = Some(base_url);
        self
    }

    /// Traces every request, the token exchange included, with credentials
    /// redacted.
    pub(crate) fn with_debug_logger(mut self, logger: Option<Arc<dyn DebugLogger>>) -> Self {
        let logger =
            logger.map(|inner| Arc::new(GoogleRedactingLogger::new(inner)) as Arc<dyn DebugLogger>);
        self.auth = self.auth.with_debug_logger(logger.clone());
        self.debug_logger = logger;
        self
    }

    /// A request to `service` at `/{segments…}`. Each segment is
    /// percent-encoded on its own, so an id cannot change the path.
    ///
    /// # Errors
    /// [`GoogleApiError::InvalidArgument`] for a blank, `.` or `..` segment.
    pub(crate) fn request(
        &self,
        service: GoogleService,
        method: Method,
        segments: &[&str],
    ) -> Result<GoogleRequest, GoogleApiError> {
        if let Some(bad) = segments
            .iter()
            .find(|s| matches!(s.trim(), "" | "." | ".."))
        {
            return Err(GoogleApiError::invalid_argument(format!(
                "unusable resource id {bad:?}"
            )));
        }
        let base = self.base_url.as_deref().unwrap_or(service.base_url());
        let mut url = Url::parse(base)
            .map_err(|e| StackError::network(format!("invalid Google API URL: {e}")))?;
        url.path_segments_mut()
            .map_err(|()| StackError::network("invalid Google API URL: not a base URL"))?
            .pop_if_empty()
            .extend(segments);
        Ok(GoogleRequest {
            service,
            method,
            url,
            headers: Vec::new(),
            body: None,
        })
    }

    /// Sends `request` and returns the 2xx answer.
    ///
    /// On a 401 with a service account, the cached token is dropped and the
    /// request sent once more with a new one. A host-supplied token is the
    /// host's to refresh, so its 401 is reported straight away.
    ///
    /// # Errors
    /// [`GoogleApiError::Core`] when no token could be had or the transport
    /// failed, [`GoogleApiError::Refused`] for a non-2xx answer.
    pub(crate) async fn send(&self, request: &GoogleRequest) -> Result<HttpReply, GoogleApiError> {
        // Boxed: callers run several of these at once, and the transport's
        // future is large enough to matter on a small worker stack.
        let mut reply = Box::pin(self.send_authorized(request)).await?;
        if reply.status == StatusCode::UNAUTHORIZED && self.auth.retries_unauthorized() {
            logging::info(target::AUTH, || {
                format!(
                    "Google answered HTTP 401 on {}; retrying once with a new access token",
                    reply.request.resource()
                )
            });
            self.auth.invalidate().await;
            reply = Box::pin(audit::scope::attempt(2, self.send_authorized(request))).await?;
        }
        if reply.status.is_success() {
            return Ok(reply);
        }
        let mut refusal = refusal(
            reply.status.as_u16(),
            &reply.body,
            reply.retry_after_secs,
            request.service,
            reply.request.resource(),
        );
        // Google quotes what it rejects, a push endpoint included.
        refusal.message = redact_google_body(&refusal.message);
        logging::warn(request.service.log_target(), || {
            format!("{}: {}", refusal.request, refusal.reason)
        });
        Err(GoogleApiError::Refused { refusal })
    }

    /// [`Self::send`], decoding the body. An empty body reads as `{}`.
    ///
    /// # Errors
    /// As [`Self::send`], plus [`StackError::Decode`]. The message says where
    /// decoding failed and never quotes the body.
    pub(crate) async fn fetch<T: DeserializeOwned>(
        &self,
        request: &GoogleRequest,
    ) -> Result<T, GoogleApiError> {
        let reply = self.send(request).await?;
        decode(&reply.body, &reply.request.resource())
    }

    /// Reads every page of a listing: `request` builds the request of a page
    /// token, `split` takes a page apart into its items and the next token (a
    /// blank one ends the listing).
    ///
    /// # Errors
    /// As [`Self::fetch`]; [`StackError::Decode`] when the server repeats a
    /// page token or never stops paginating.
    pub(crate) async fn fetch_all<P: DeserializeOwned, T>(
        &self,
        request: GoogleRequest,
        split: impl Fn(P) -> (Vec<T>, Option<String>),
    ) -> Result<Vec<T>, GoogleApiError> {
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let page = request.clone().query_opt("pageToken", token.as_deref());
            let (page_items, next) = split(self.fetch(&page).await?);
            items.extend(page_items);
            match next_token(next) {
                None => return Ok(items),
                Some(next) if !seen.insert(next.clone()) => {
                    return Err(GoogleApiError::decode("Google repeated a page token"));
                }
                next => token = next,
            }
        }
        Err(GoogleApiError::decode(format!(
            "the listing exceeded {MAX_PAGES} pages"
        )))
    }

    async fn send_authorized(&self, request: &GoogleRequest) -> Result<HttpReply, StackError> {
        let token = self.auth.bearer_token().await?;
        let mut builder = self
            .http
            .request(request.method.clone(), request.url.clone())
            .bearer_auth(token);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = &request.body {
            builder = builder
                .header(CONTENT_TYPE, CONTENT_TYPE_JSON)
                .body(body.clone());
        }
        send_decoding(builder, self.debug_logger.as_deref(), inflate).await
    }
}

/// Undoes the gzip a request asked for.
fn inflate(headers: &HeaderMap, raw: Vec<u8>) -> Result<Vec<u8>, StackError> {
    let encoding = headers
        .get(CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match inflate_by_encoding(&encoding, &raw, MAX_BODY_BYTES) {
        Some(inflated) => Ok(inflated),
        None if matches!(encoding.as_str(), "" | "identity") || raw.is_empty() => Ok(raw),
        None => Err(StackError::decode(format!(
            "the answer's {encoding} body could not be decompressed"
        ))),
    }
}

/// Decodes a JSON body; an empty one is `{}` (proto3 omits empty messages).
pub(crate) fn decode<T: DeserializeOwned>(body: &str, what: &str) -> Result<T, GoogleApiError> {
    let body = if body.trim().is_empty() { "{}" } else { body };
    serde_json::from_str(body).map_err(|e| {
        GoogleApiError::decode(format!(
            "{what}: unexpected JSON at line {}, column {}",
            e.line(),
            e.column()
        ))
    })
}

/// Google ends a listing with an absent or an empty token.
pub(crate) fn next_token(token: Option<String>) -> Option<String> {
    token.filter(|token| !token.trim().is_empty())
}

/// The endpoint the assertion goes to: the key file's `token_uri`, or
/// Google's.
///
/// # Errors
/// [`StackError::InvalidCredentials`] when it is not an `https` URL: the
/// signed assertion must not travel in the clear.
fn token_url(uri: Option<&str>) -> Result<String, StackError> {
    let Some(uri) = uri.map(str::trim) else {
        return Ok(GOOGLE_TOKEN_URL.to_string());
    };
    match Url::parse(uri) {
        Ok(url) if url.scheme() == "https" && url.host_str().is_some() => Ok(uri.to_string()),
        _ => Err(StackError::invalid_credentials(
            "the service account's token URI is not an https URL",
        )),
    }
}

fn http_client() -> Result<reqwest::Client, StackError> {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| StackError::network(format!("HTTP client setup failed: {e}")))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde::Deserialize;
    use serde_json::json;
    use wiremock::matchers::{bearer_token, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::super::error::GoogleRefusalReason;
    use super::super::test_support::{
        host_client, mount_token, service_account_client, CapturingLogger, HOST_TOKEN,
        SERVICE_TOKEN,
    };
    use super::*;
    use crate::audit::testing::RecordingSink;
    use crate::audit::{NetworkAuditCredentialKind, NetworkAuditProvider};
    use crate::auth::host_token::testing::ScriptedTokenProvider;
    use crate::logging::testing::capture_logs;

    #[derive(Deserialize)]
    struct Page {
        #[serde(default)]
        items: Vec<u32>,
        #[serde(rename = "nextPageToken")]
        next: Option<String>,
    }

    fn get(client: &GoogleClient, segments: &[&str]) -> GoogleRequest {
        client
            .request(GoogleService::RemoteConfig, Method::GET, segments)
            .unwrap()
    }

    #[test]
    fn segments_are_encoded_and_cannot_move_the_path() {
        let client = host_client("https://api.example.test");
        let url = get(&client, &["v1", "a/b?c#d", "1:2:android:3"]).url;
        assert_eq!(url.path(), "/v1/a%2Fb%3Fc%23d/1:2:android:3");
        for bad in ["", " ", ".", ".."] {
            assert!(matches!(
                client.request(GoogleService::PubSub, Method::GET, &["v1", bad]),
                Err(GoogleApiError::InvalidArgument { .. })
            ));
        }
    }

    #[test]
    fn a_plus_in_a_query_value_is_encoded() {
        let client = host_client("https://api.example.test");
        let request = get(&client, &["v1"]).query("pageToken", "a+b/c=");
        assert_eq!(request.url.query(), Some("pageToken=a%2Bb%2Fc%3D"));
    }

    #[test]
    fn requests_go_to_the_services_own_host_by_default() {
        let auth = HostTokenAuthenticator::new("acct", ScriptedTokenProvider::token("t"));
        let client = GoogleClient::new(auth.into(), reqwest::Client::new());
        let request = client
            .request(GoogleService::PubSub, Method::PUT, &["v1", "t"])
            .unwrap();
        assert_eq!(request.url.as_str(), "https://pubsub.googleapis.com/v1/t");
    }

    #[test]
    fn the_token_uri_must_be_https() {
        assert_eq!(token_url(None).unwrap(), GOOGLE_TOKEN_URL);
        assert_eq!(
            token_url(Some(" https://oauth.example.test/token ")).unwrap(),
            "https://oauth.example.test/token"
        );
        for bad in ["http://oauth.example.test/token", "not a url", "https://"] {
            assert!(
                matches!(
                    token_url(Some(bad)),
                    Err(StackError::InvalidCredentials { .. })
                ),
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn a_service_account_retries_a_401_once_with_a_new_token() {
        let server = MockServer::start().await;
        mount_token(&server, 2).await;
        Mock::given(path("/v1/x"))
            .respond_with(ResponseTemplate::new(401))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(path("/v1/x"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .expect(1)
            .mount(&server)
            .await;
        let client = service_account_client(&server);
        client.send(&get(&client, &["v1", "x"])).await.unwrap();
    }

    #[tokio::test]
    async fn a_second_401_is_reported() {
        let server = MockServer::start().await;
        mount_token(&server, 2).await;
        Mock::given(path("/v1/x"))
            .respond_with(ResponseTemplate::new(401))
            .expect(2)
            .mount(&server)
            .await;
        let client = service_account_client(&server);
        let err = client
            .send(&get(&client, &["v1", "x"]))
            .await
            .err()
            .unwrap();
        assert_eq!(
            err.refusal_reason(),
            Some(GoogleRefusalReason::Unauthorized)
        );
    }

    #[tokio::test]
    async fn a_host_tokens_401_is_not_retried() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/x"))
            .and(bearer_token(HOST_TOKEN))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;
        let client = host_client(&server.uri());
        let err = client
            .send(&get(&client, &["v1", "x"]))
            .await
            .err()
            .unwrap();
        assert_eq!(
            err.refusal_reason(),
            Some(GoogleRefusalReason::Unauthorized)
        );
    }

    #[tokio::test]
    async fn gzip_answers_are_inflated_and_corrupt_ones_refused() {
        let server = MockServer::start().await;
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(br#"{"items":[1]}"#).unwrap();
        for (route, body) in [
            ("/v1/good", gzip.finish().unwrap()),
            ("/v1/bad", vec![0x1f, 0x8b, 1, 2]),
        ] {
            Mock::given(path(route))
                .and(header("accept-encoding", "gzip"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-encoding", "gzip")
                        .set_body_bytes(body),
                )
                .mount(&server)
                .await;
        }
        let client = host_client(&server.uri());
        let gzip_get =
            |id| get(&client, &["v1", id]).header(reqwest::header::ACCEPT_ENCODING, "gzip");
        let page: Page = client.fetch(&gzip_get("good")).await.unwrap();
        assert_eq!(page.items, [1]);
        assert!(matches!(
            client.fetch::<Page>(&gzip_get("bad")).await,
            Err(GoogleApiError::Core {
                error: StackError::Decode { .. }
            })
        ));
    }

    #[tokio::test]
    async fn every_page_is_read_and_a_repeated_token_stops_the_loop() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/loop"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"nextPageToken": "same"})),
            )
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(path("/v1/list"))
            .and(query_param("pageToken", "a+b"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"items": [3], "nextPageToken": ""})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/v1/list"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"items": [1, 2], "nextPageToken": "a+b"})),
            )
            .expect(1)
            .with_priority(10)
            .mount(&server)
            .await;
        let client = host_client(&server.uri());
        let all = |id| {
            let request = get(&client, &["v1", id]);
            client.fetch_all(request, |page: Page| (page.items, page.next))
        };
        assert_eq!(all("list").await.unwrap(), [1, 2, 3]);
        assert!(matches!(
            all("loop").await,
            Err(GoogleApiError::Core {
                error: StackError::Decode { .. }
            })
        ));
    }

    #[test]
    fn a_decoding_error_never_quotes_the_body() {
        let err = decode::<Page>(r#"{"items":["s3cret"]}"#, "GET v1/x")
            .err()
            .unwrap()
            .to_string();
        assert!(!err.contains("s3cret"), "{err}");
        assert!(err.contains("GET v1/x"), "{err}");
    }

    #[tokio::test]
    async fn no_credential_reaches_the_debug_log_the_host_log_or_the_audit() {
        let server = MockServer::start().await;
        mount_token(&server, 1).await;
        let endpoint = "https://push.example.test/hook?token=s3cr3t";
        Mock::given(method("PUT"))
            .and(path("/v1/sub"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": {
                "message": format!("Invalid push endpoint given (endpoint={endpoint}).")
            }})))
            .mount(&server)
            .await;
        let logger = Arc::new(CapturingLogger::default());
        let client = service_account_client(&server).with_debug_logger(Some(logger.clone()));
        let sink = RecordingSink::new(true);
        let target = sink
            .target(Some("acct-1"), NetworkAuditProvider::Other)
            .redacting_credentials();
        let request = client
            .request(GoogleService::PubSub, Method::PUT, &["v1", "sub"])
            .unwrap()
            .json(json!({"pushConfig": {"pushEndpoint": endpoint}}));

        let lines = capture_logs();
        let result =
            audit::scope::operation(Some(&target), "pubsub.test", client.send(&request)).await;

        let error = result.err().unwrap().to_string();
        let entries = sink.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].provider, NetworkAuditProvider::GoogleOauth);
        assert_eq!(
            entries[0].credential_kind,
            NetworkAuditCredentialKind::OauthAssertion
        );
        assert!(entries[0].token_expires_at_ms.is_some());
        assert_eq!(
            entries[1].request_body.as_deref(),
            Some(r#"{"pushConfig":{"pushEndpoint":"[redacted]"}}"#)
        );
        assert_eq!(logger.messages().len(), 4);
        let everything = format!(
            "{error}{:?}{}{entries:?}",
            logger.messages(),
            lines.all_text()
        );
        for secret in ["s3cr3t", SERVICE_TOKEN, "eyJ"] {
            assert!(!everything.contains(secret), "{secret} in {everything}");
        }
        assert!(error.contains("token=[redacted]"), "{error}");
    }
}
