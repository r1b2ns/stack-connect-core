//! [`GoogleApiError`], what every Firebase and Pub/Sub call fails with, and
//! the reading of Google's AIP-193 error bodies into a [`GoogleRefusal`].

use serde_json::Value;
use thiserror::Error;

use super::service::GoogleService;
use crate::error::StackError;

/// Why a Firebase or Pub/Sub call failed.
///
/// A type of its own rather than new [`StackError`] variants: hosts switch
/// over `StackError` exhaustively, so a new variant there breaks every
/// consumer. What `StackError` already says well (credentials, sign-in,
/// network, decoding) is carried as is in [`Self::Core`].
///
/// Append only: both bindings encode a variant by its position.
#[derive(Debug, Error, uniffi::Error)]
pub enum GoogleApiError {
    /// The call failed outside Google's API: unusable credentials, a rejected
    /// token exchange or an ended Google sign-in ([`StackError::Auth`]), the
    /// network, or an answer the core could not decode.
    #[error("{error}")]
    Core { error: StackError },
    /// Google's API answered with an error status.
    #[error("{refusal}")]
    Refused { refusal: GoogleRefusal },
    /// The core refused to send the request: an argument cannot be valid.
    #[error("invalid argument: {detail}")]
    InvalidArgument { detail: String },
    /// Remote Config sent a template without its `ETag`. Nothing is published
    /// without one: a publish could overwrite someone else's change.
    #[error("the Remote Config template has no ETag; nothing was published")]
    MissingEtag,
    /// The Remote Config version is no longer stored (Google keeps 300
    /// versions, for 90 days).
    #[error("Remote Config version {version} is no longer available")]
    VersionExpired { version: String },
    /// The template already has a condition with this name.
    #[error("a condition named {name:?} already exists; nothing was published")]
    DuplicateName { name: String },
    /// The template has no condition with this name (any more).
    #[error("there is no condition named {name:?}; nothing was published")]
    ConditionNotFound { name: String },
    /// The Firebase project is not linked to a Google Analytics property.
    #[error("the Firebase project has no Google Analytics property")]
    NoAnalyticsProperty,
}

/// A Google API's error answer.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GoogleRefusal {
    /// What the answer means.
    pub reason: GoogleRefusalReason,
    /// The HTTP status.
    pub status: u16,
    /// Google's own explanation (`error.message`), or the raw body when it has
    /// none. In English, meant for a details view.
    pub message: String,
    /// `error.status`, e.g. `PERMISSION_DENIED`.
    pub google_status: Option<String>,
    /// The machine-readable reason, e.g. `SERVICE_DISABLED`.
    pub google_reason: Option<String>,
    /// For [`GoogleRefusalReason::ApiDisabled`]: the Google Cloud console page
    /// that enables the API, when Google sends one. Always `https`.
    pub activation_url: Option<String>,
    /// The OAuth scope the call needs: what to ask the user for on
    /// [`GoogleRefusalReason::ScopeInsufficient`].
    pub required_scope: String,
    /// Method and path of the refused request, without the query, e.g.
    /// `GET v1beta1/projects`.
    pub request: String,
    /// The `Retry-After` header, in seconds.
    pub retry_after_secs: Option<u64>,
}

impl std::fmt::Display for GoogleRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {} (HTTP {} on {})",
            self.reason, self.message, self.status, self.request
        )
    }
}

/// What a [`GoogleRefusal`] means.
///
/// Append only: both bindings encode a variant by its position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum GoogleRefusalReason {
    /// 401: the access token was not accepted. A service account was already
    /// retried once with a new token; a Google sign-in must sign in again.
    Unauthorized,
    /// 403: the Google sign-in did not grant the scope the call needs (see
    /// [`GoogleRefusal::required_scope`]).
    ScopeInsufficient,
    /// 403: the API is not enabled in the Google Cloud project.
    ApiDisabled,
    /// 403: the account may not do this in the project.
    PermissionDenied,
    /// An organization policy of the Google Cloud project forbids it.
    OrganizationPolicy,
    /// 404.
    NotFound,
    /// 409 or 412: it already exists, or it changed since it was read (a
    /// Remote Config publish with an outdated ETag).
    Conflict,
    /// 429, or a 403 that reports an exhausted quota.
    RateLimited,
    /// 400: Google rejected the content of the request.
    InvalidRequest,
    /// 5xx. **A write may still have been applied**: read the state back
    /// before retrying.
    ServerError,
    /// Any other status.
    Other,
}

impl std::fmt::Display for GoogleRefusalReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unauthorized => "authorization not accepted",
            Self::ScopeInsufficient => "missing OAuth scope",
            Self::ApiDisabled => "API not enabled",
            Self::PermissionDenied => "permission denied",
            Self::OrganizationPolicy => "blocked by an organization policy",
            Self::NotFound => "not found",
            Self::Conflict => "conflict",
            Self::RateLimited => "quota or rate limit",
            Self::InvalidRequest => "invalid request",
            Self::ServerError => "server error",
            Self::Other => "request refused",
        })
    }
}

impl From<StackError> for GoogleApiError {
    fn from(error: StackError) -> Self {
        Self::Core { error }
    }
}

impl GoogleApiError {
    pub(crate) fn decode(message: impl Into<String>) -> Self {
        StackError::decode(message).into()
    }

    pub(crate) fn invalid_argument(detail: impl Into<String>) -> Self {
        Self::InvalidArgument {
            detail: detail.into(),
        }
    }

    /// The meaning of Google's answer, when Google answered.
    pub(crate) fn refusal_reason(&self) -> Option<GoogleRefusalReason> {
        match self {
            Self::Refused { refusal } => Some(refusal.reason),
            _ => None,
        }
    }
}

const REASON_SCOPE: &str = "ACCESS_TOKEN_SCOPE_INSUFFICIENT";
/// Legacy (`errors[].reason`) spelling of [`REASON_SCOPE`].
const LEGACY_REASON_SCOPE: &str = "insufficientPermissions";
/// The API is off in the Google Cloud project (`accessNotConfigured` is the
/// legacy spelling).
const REASONS_API_DISABLED: [&str; 3] = ["SERVICE_DISABLED", "API_DISABLED", "accessNotConfigured"];
/// What a disabled-API message says when it carries no structured reason.
const API_DISABLED_WORDING: [&str; 2] = ["has not been used in project", "it is disabled"];
const REASONS_QUOTA: [&str; 4] = [
    "RATE_LIMIT_EXCEEDED",
    "rateLimitExceeded",
    "userRateLimitExceeded",
    "quotaExceeded",
];
const STATUS_RESOURCE_EXHAUSTED: &str = "RESOURCE_EXHAUSTED";
const STATUS_FAILED_PRECONDITION: &str = "FAILED_PRECONDITION";
/// Lowercase. The second is the "Domain restricted sharing" constraint.
const ORGANIZATION_POLICY_WORDING: [&str; 2] = [
    "organization policy",
    "constraints/iam.allowedpolicymemberdomains",
];

/// The parts of an AIP-193 error body the classification reads.
#[derive(Default)]
struct ErrorBody {
    message: Option<String>,
    status: Option<String>,
    /// `details[].reason`, then the legacy `errors[].reason`.
    reasons: Vec<String>,
    activation_url: Option<String>,
}

impl ErrorBody {
    /// Every field is optional and of any type: an unexpected shape loses only
    /// itself.
    fn parse(body: &str) -> Self {
        let Ok(root) = serde_json::from_str::<Value>(body) else {
            return Self::default();
        };
        // A streaming-style endpoint wraps the error in an array.
        let root = root.get(0).unwrap_or(&root);
        let Some(error) = root.get("error") else {
            return Self::default();
        };
        let text = |value: Option<&Value>| {
            value
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let list = |key: &str| {
            error
                .get(key)
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
        };
        let details = list("details");
        Self {
            message: text(error.get("message")),
            status: text(error.get("status")),
            reasons: details
                .iter()
                .chain(list("errors"))
                .filter_map(|item| text(item.get("reason")))
                .collect(),
            activation_url: details
                .iter()
                .filter_map(|detail| text(detail.get("metadata")?.get("activationUrl")))
                .find(|url| url.starts_with("https://")),
        }
    }

    fn has_reason(&self, reasons: &[&str]) -> bool {
        self.reasons.iter().any(|r| reasons.contains(&r.as_str()))
    }

    fn says(&self, words: &[&str]) -> bool {
        self.message.as_deref().is_some_and(|message| {
            let message = message.to_ascii_lowercase();
            words.iter().any(|word| message.contains(word))
        })
    }
}

/// Reads a non-2xx answer. `request` is the method and path, for the message.
pub(super) fn refusal(
    status: u16,
    body: &str,
    retry_after_secs: Option<u64>,
    service: GoogleService,
    request: String,
) -> GoogleRefusal {
    let parsed = ErrorBody::parse(body);
    let reason = classify(status, &parsed, service);
    let google_reason = parsed.reasons.first().cloned();
    GoogleRefusal {
        reason,
        status,
        message: parsed.message.unwrap_or_else(|| body.trim().to_string()),
        google_status: parsed.status,
        google_reason,
        activation_url: parsed
            .activation_url
            .filter(|_| reason == GoogleRefusalReason::ApiDisabled),
        required_scope: service.scope().to_string(),
        request,
        retry_after_secs,
    }
}

fn classify(status: u16, body: &ErrorBody, service: GoogleService) -> GoogleRefusalReason {
    use GoogleRefusalReason as Reason;
    let organization_policy = body.says(&ORGANIZATION_POLICY_WORDING);
    match status {
        401 => Reason::Unauthorized,
        403 if body.has_reason(&[REASON_SCOPE]) => Reason::ScopeInsufficient,
        403 if body.has_reason(&REASONS_API_DISABLED) || body.says(&API_DISABLED_WORDING) => {
            Reason::ApiDisabled
        }
        403 if body.has_reason(&REASONS_QUOTA)
            || body.status.as_deref() == Some(STATUS_RESOURCE_EXHAUSTED) =>
        {
            Reason::RateLimited
        }
        403 if body.has_reason(&[LEGACY_REASON_SCOPE]) => Reason::ScopeInsufficient,
        400 | 403 if organization_policy => Reason::OrganizationPolicy,
        // Pub/Sub's only precondition here is domain-restricted sharing, which
        // refuses Google Play's service account as a publisher.
        400 if service == GoogleService::PubSub
            && body.status.as_deref() == Some(STATUS_FAILED_PRECONDITION) =>
        {
            Reason::OrganizationPolicy
        }
        400 => Reason::InvalidRequest,
        403 => Reason::PermissionDenied,
        404 => Reason::NotFound,
        409 | 412 => Reason::Conflict,
        429 => Reason::RateLimited,
        500..=599 => Reason::ServerError,
        _ => Reason::Other,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn read(status: u16, body: &Value) -> GoogleRefusal {
        refusal(
            status,
            &body.to_string(),
            None,
            GoogleService::RemoteConfig,
            "GET v1/x".into(),
        )
    }

    fn error_info(reason: &str, metadata: Value) -> Value {
        json!({"error": {"code": 403, "message": "No.", "status": "PERMISSION_DENIED",
        "details": [
            {"@type": "type.googleapis.com/google.rpc.Help", "links": []},
            {"@type": "type.googleapis.com/google.rpc.ErrorInfo",
             "reason": reason, "metadata": metadata}
        ]}})
    }

    #[test]
    fn a_missing_scope_names_the_scope_to_ask_for() {
        let refusal = read(
            403,
            &error_info("ACCESS_TOKEN_SCOPE_INSUFFICIENT", json!({})),
        );
        assert_eq!(refusal.reason, GoogleRefusalReason::ScopeInsufficient);
        assert_eq!(
            refusal.required_scope,
            "https://www.googleapis.com/auth/firebase"
        );
        assert_eq!(refusal.google_status.as_deref(), Some("PERMISSION_DENIED"));

        let legacy = read(
            403,
            &json!({"error": {"message": "Insufficient Permission",
                              "errors": [{"reason": "insufficientPermissions"}]}}),
        );
        assert_eq!(legacy.reason, GoogleRefusalReason::ScopeInsufficient);
    }

    #[test]
    fn a_disabled_api_carries_its_https_activation_url() {
        let url = "https://console.developers.google.com/apis/api/x/overview?project=1";
        let disabled = read(
            403,
            &error_info("SERVICE_DISABLED", json!({"activationUrl": url})),
        );
        assert_eq!(disabled.reason, GoogleRefusalReason::ApiDisabled);
        assert_eq!(disabled.activation_url.as_deref(), Some(url));
        assert_eq!(disabled.google_reason.as_deref(), Some("SERVICE_DISABLED"));

        let unsafe_url = read(
            403,
            &error_info(
                "SERVICE_DISABLED",
                json!({"activationUrl": "http://example.com"}),
            ),
        );
        assert_eq!(unsafe_url.activation_url, None);

        let worded = read(
            403,
            &json!({"error": {"message": "X API has not been used in project 1 before"}}),
        );
        assert_eq!(worded.reason, GoogleRefusalReason::ApiDisabled);
    }

    #[test]
    fn statuses_map_to_reasons() {
        use GoogleRefusalReason as Reason;
        for (status, expected) in [
            (400, Reason::InvalidRequest),
            (401, Reason::Unauthorized),
            (403, Reason::PermissionDenied),
            (404, Reason::NotFound),
            (409, Reason::Conflict),
            (412, Reason::Conflict),
            (418, Reason::Other),
            (429, Reason::RateLimited),
            (500, Reason::ServerError),
            (503, Reason::ServerError),
        ] {
            let refusal = read(status, &json!({"error": {"message": "m"}}));
            assert_eq!(refusal.reason, expected, "{status}");
            assert_eq!(refusal.message, "m");
        }
        assert_eq!(
            read(403, &json!({"error": {"status": "RESOURCE_EXHAUSTED"}})).reason,
            Reason::RateLimited
        );
        assert_eq!(
            read(403, &error_info("RATE_LIMIT_EXCEEDED", json!({}))).reason,
            Reason::RateLimited
        );
    }

    #[test]
    fn a_failed_precondition_is_an_organization_policy_only_for_pubsub() {
        let body = json!({"error": {"status": "FAILED_PRECONDITION", "message": "m"}}).to_string();
        let read = |service| refusal(400, &body, None, service, String::new()).reason;
        assert_eq!(
            read(GoogleService::PubSub),
            GoogleRefusalReason::OrganizationPolicy
        );
        assert_eq!(
            read(GoogleService::RemoteConfig),
            GoogleRefusalReason::InvalidRequest
        );
        let worded = json!({"error": {"message": "Blocked by an Organization Policy"}}).to_string();
        assert_eq!(
            refusal(
                403,
                &worded,
                None,
                GoogleService::RemoteConfig,
                String::new()
            )
            .reason,
            GoogleRefusalReason::OrganizationPolicy
        );
    }

    #[test]
    fn a_body_that_is_not_googles_is_kept_as_the_message() {
        let refusal = refusal(
            502,
            " Bad gateway\n",
            Some(7),
            GoogleService::PubSub,
            "PUT v1/t".into(),
        );
        assert_eq!(refusal.message, "Bad gateway");
        assert_eq!(refusal.google_status, None);
        assert_eq!(refusal.retry_after_secs, Some(7));
        assert_eq!(
            GoogleApiError::Refused { refusal }.to_string(),
            "server error: Bad gateway (HTTP 502 on PUT v1/t)"
        );
        // An error of unexpected types still classifies by status.
        assert_eq!(
            read(404, &json!({"error": {"message": 3, "details": "x"}})).reason,
            GoogleRefusalReason::NotFound
        );
    }
}
