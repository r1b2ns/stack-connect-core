use thiserror::Error;

/// Errors that cross the FFI boundary. Every variant carries only FFI-safe fields
/// (strings, integers) so UniFFI can marshal the associated values to Swift.
#[derive(Debug, Error, uniffi::Error)]
pub enum StackError {
    #[error("invalid credentials: {message}")]
    InvalidCredentials { message: String },

    #[error("authentication failed: {message}")]
    Auth { message: String },

    #[error("pending agreements: {message}")]
    PendingAgreements { message: String },

    #[error("HTTP {status}: {message}")]
    Http { status: u16, message: String },

    #[error("failed to decode response: {message}")]
    Decode { message: String },

    #[error("network error: {message}")]
    Network { message: String },

    #[error("unsupported capability: {message}")]
    Unsupported { message: String },

    /// A review submission cannot be removed through the public App Store Connect
    /// API. This happens for an empty `READY_FOR_REVIEW` draft (zero
    /// `reviewSubmissionItems`): the `reviewSubmissions` resource forbids
    /// `DELETE`, rejects `canceled: true` in this state, and has no items to
    /// remove — so there is no API path to clear it. The host must surface this
    /// honestly (e.g. point the user at the App Store Connect website).
    #[error("submission not removable: {message}")]
    SubmissionNotRemovable { message: String },

    /// The release a Google Play track change targets (identified by its
    /// version codes) is not on the track any more: someone else replaced,
    /// completed or removed it since the host read the track. Nothing was
    /// changed; the host should reload the track and let the user decide again.
    ///
    /// Appended last: both bindings encode a variant by its position.
    #[error("release not found: {message}")]
    ReleaseNotFound { message: String },

    /// The Apple ID web session of an account added with "Sign in with Apple
    /// ID" is no longer accepted (App Store Connect answered HTTP 401, or
    /// refused the session while selecting its team). Nothing was retried: the
    /// core never holds the password, so the host must ask the user to sign in
    /// again. Never raised for an API-key account.
    ///
    /// Appended last: both bindings encode a variant by its position.
    #[error("session expired: {message}")]
    SessionExpired { message: String },

    /// An App Store Connect webhook endpoint (`/v1/webhooks`,
    /// `/v1/webhookPings`, `/v1/webhookDeliveries`, `/v1/buildUploads`), or
    /// the App Store Server Notifications URLs of an app (`/v1/apps/{id}`
    /// through [`crate::Webhooks`]), refused the request for a reason the
    /// host shows specifically: see [`WebhookErrorReason`]. `status` is the
    /// HTTP status and `message` App Store Connect's `errors[].detail` (or the
    /// raw body when it has none); for the server-notification URLs the
    /// message never echoes a URL the request set.
    /// Any other failure of these endpoints stays [`StackError::Http`]; a
    /// pending-agreements 403 stays [`StackError::PendingAgreements`].
    ///
    /// Appended last: both bindings encode a variant by its position.
    #[error("webhook request failed ({reason}, HTTP {status}): {message}")]
    Webhook {
        reason: WebhookErrorReason,
        status: u16,
        message: String,
    },
}

/// Why an App Store Connect webhook request failed ([`StackError::Webhook`]).
///
/// Append only: both bindings encode a variant by its position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum WebhookErrorReason {
    /// HTTP 409 `STATE_ERROR.TOO_MANY_WEBHOOKS`: the app already has the
    /// maximum number of webhooks (10). Nothing was created.
    TooManyWebhooks,
    /// HTTP 409 `ENTITY_ERROR.ATTRIBUTE.INVALID`: an attribute was rejected,
    /// e.g. a URL that is not HTTPS or carries a user and password. For the
    /// App Store Server Notifications URLs also any `ENTITY_ERROR.ATTRIBUTE.*`
    /// 409 and any 422 (e.g. a version other than `V1`/`V2`).
    InvalidAttribute,
    /// HTTP 403: the key's role may not manage webhooks or the app's server
    /// notification URLs (Account Holder, Admin or App Manager required).
    Forbidden,
    /// HTTP 401: App Store Connect did not accept the key.
    Unauthorized,
    /// HTTP 404: the webhook, delivery, app or build upload does not exist
    /// (or is not visible to the key).
    NotFound,
    /// HTTP 429: App Store Connect's rate limit.
    RateLimited,
    /// HTTP 5xx. **The request may still have been applied**: read the
    /// state back (e.g. list the app's webhooks) before retrying a write.
    ServerError,
}

impl std::fmt::Display for WebhookErrorReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::TooManyWebhooks => "too many webhooks",
            Self::InvalidAttribute => "invalid attribute",
            Self::Forbidden => "forbidden",
            Self::Unauthorized => "unauthorized",
            Self::NotFound => "not found",
            Self::RateLimited => "rate limited",
            Self::ServerError => "server error",
        })
    }
}

impl StackError {
    pub(crate) fn invalid_credentials(message: impl Into<String>) -> Self {
        Self::InvalidCredentials {
            message: message.into(),
        }
    }

    pub(crate) fn auth(message: impl Into<String>) -> Self {
        Self::Auth {
            message: message.into(),
        }
    }

    pub(crate) fn pending_agreements(message: impl Into<String>) -> Self {
        Self::PendingAgreements {
            message: message.into(),
        }
    }

    pub(crate) fn decode(message: impl Into<String>) -> Self {
        Self::Decode {
            message: message.into(),
        }
    }

    pub(crate) fn network(message: impl Into<String>) -> Self {
        Self::Network {
            message: message.into(),
        }
    }

    pub(crate) fn unsupported(message: impl Into<String>) -> Self {
        Self::Unsupported {
            message: message.into(),
        }
    }

    pub(crate) fn submission_not_removable(message: impl Into<String>) -> Self {
        Self::SubmissionNotRemovable {
            message: message.into(),
        }
    }

    pub(crate) fn release_not_found(message: impl Into<String>) -> Self {
        Self::ReleaseNotFound {
            message: message.into(),
        }
    }

    pub(crate) fn session_expired(message: impl Into<String>) -> Self {
        Self::SessionExpired {
            message: message.into(),
        }
    }
}

/// Turns an error a host callback threw that is not a [`StackError`] (or that
/// UniFFI could not lift) into one. The only fallible host callback is
/// [`crate::ports::AccessTokenProvider::access_token`], whose failures are
/// authentication failures, hence [`StackError::Auth`].
impl From<uniffi::UnexpectedUniFFICallbackError> for StackError {
    fn from(err: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::auth(format!(
            "the host's access token provider failed: {}",
            err.reason
        ))
    }
}
