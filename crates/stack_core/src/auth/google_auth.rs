//! How a Google account authorizes its API calls: either a service
//! account the core signs for ([`ServiceAccountAuthenticator`]), or the
//! user's own Google sign-in, whose access token the host supplies
//! ([`HostTokenAuthenticator`]).

use std::sync::Arc;

use super::host_token::HostTokenAuthenticator;
use super::oauth_jwt::ServiceAccountAuthenticator;
use crate::error::StackError;
use crate::http_debug::BearerRedactingLogger;
use crate::ports::DebugLogger;

/// The authenticator behind every Google client (Google Play, Firebase,
/// Pub/Sub). A closed set, so an enum rather than a trait object: the
/// transport needs to know which kind it holds (to retry a 401, to name the
/// principal in errors, to redact the debug trace).
pub(crate) enum GoogleAuth {
    /// A service account: the core signs a JWT-bearer assertion, exchanges it
    /// and caches the access token. Unchanged from before host tokens existed.
    ServiceAccount(ServiceAccountAuthenticator),
    /// The user's own Google sign-in: the host supplies the access token
    /// before every request; the core never caches or stores it.
    HostToken(HostTokenAuthenticator),
}

impl From<ServiceAccountAuthenticator> for GoogleAuth {
    fn from(auth: ServiceAccountAuthenticator) -> Self {
        Self::ServiceAccount(auth)
    }
}

impl From<HostTokenAuthenticator> for GoogleAuth {
    fn from(auth: HostTokenAuthenticator) -> Self {
        Self::HostToken(auth)
    }
}

impl GoogleAuth {
    /// The bearer token for the next request.
    ///
    /// # Errors
    /// The underlying authenticator's errors.
    pub(crate) async fn bearer_token(&self) -> Result<String, StackError> {
        match self {
            Self::ServiceAccount(auth) => auth.bearer_token().await,
            Self::HostToken(auth) => auth.bearer_token().await,
        }
    }

    /// Whether a request answered with 401 is worth retrying once after
    /// [`Self::invalidate`].
    ///
    /// A service account drops its cached token, so a retry exchanges a fresh
    /// one (`true`). A host token is the host's to refresh: asking again right
    /// away would most likely return the same rejected token, so the 401 is
    /// reported as is (`false`).
    pub(crate) fn retries_unauthorized(&self) -> bool {
        match self {
            Self::ServiceAccount(_) => true,
            Self::HostToken(_) => false,
        }
    }

    /// Drops a cached token, if this authenticator keeps one (only the
    /// service account does).
    pub(crate) async fn invalidate(&self) {
        match self {
            Self::ServiceAccount(auth) => auth.invalidate().await,
            Self::HostToken(_) => {}
        }
    }

    /// Hands the HTTP tracing sink to the authenticator, when it does HTTP of
    /// its own (the service-account token exchange). Builder-style.
    pub(crate) fn with_debug_logger(self, logger: Option<Arc<dyn DebugLogger>>) -> Self {
        match self {
            Self::ServiceAccount(auth) => Self::ServiceAccount(auth.with_debug_logger(logger)),
            host @ Self::HostToken(_) => host,
        }
    }

    /// The tracing sink the API calls should log through. The service-account
    /// path keeps the documented verbatim trace; a host token is the user's
    /// own credential, so its `Authorization` header is redacted.
    pub(crate) fn api_debug_logger(
        &self,
        logger: Option<Arc<dyn DebugLogger>>,
    ) -> Option<Arc<dyn DebugLogger>> {
        match self {
            Self::ServiceAccount(_) => logger,
            Self::HostToken(_) => logger
                .map(|inner| Arc::new(BearerRedactingLogger::new(inner)) as Arc<dyn DebugLogger>),
        }
    }
}
