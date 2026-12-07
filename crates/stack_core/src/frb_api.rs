//! flutter_rust_bridge (FRB) facade: the public surface the Dart binding sees.
//!
//! This is a *second* binding alongside the UniFFI/Swift facade in
//! [`crate::facade`]. It is compiled only under the `frb` cargo feature
//! (default OFF) so the iOS staticlib and the default `cargo test` are
//! unaffected.
//!
//! Like the UniFFI facade, it owns its binding concerns: the core (`service`,
//! `providers`, `auth`) stays binding-agnostic. This facade MIRRORS the UniFFI
//! surface ([`crate::facade`]) in an FRB-idiomatic shape:
//!
//! - the core's `uniffi::Object`s (`Provider`, `Reviews`, `SyncService`) are
//!   re-exposed as thin opaque FRB wrappers ([`FrbProvider`], [`FrbReviews`],
//!   [`FrbSyncService`]) whose `async` methods delegate to the inner async core
//!   methods and cross to Dart as `Future`s on FRB's own executor;
//! - the core's three foreign-trait ports ([`crate::ports::CredentialStore`],
//!   [`crate::ports::BlobStore`], [`crate::ports::DebugLogger`]) are SYNC
//!   traits exported to UniFFI via `with_foreign`. FRB v2 cannot reuse that
//!   UniFFI foreign-trait export, and its only Dart-callback mechanism
//!   (`DartFnFuture`) is inherently *async*. Driving an async Dart callback
//!   from inside a sync port method would mean blocking on the executor — a
//!   deadlock risk. So this facade ADAPTS the ports without ever calling Dart
//!   from a sync context:
//!     * credentials are passed in as plain data ([`FrbCredential`]) and wrapped
//!       in an in-memory [`CredentialStore`]; `connect` only reads secrets
//!       synchronously (no network), so this is behaviourally identical to the
//!       UniFFI path;
//!     * the debug logger is an optional Dart async closure, adapted into a
//!       [`DebugLogger`] that *buffers* every formatted line; the buffer is
//!       drained to Dart after each async provider call (logging is
//!       fire-and-forget, so order across calls is preserved without ever
//!       blocking the sync `log`);
//!     * the blob store is the real core [`crate::service::sync::SyncService`]
//!       wired to a buffering [`BlobStore`]; `sync_apps` runs the real core
//!       sync (producing the exact iOS-facing camelCase blob JSON), then the
//!       buffered `(typeName,id,json)` saves are handed to a Dart async persist
//!       callback at the FRB layer.
//!
//! FRB mirrors the core records/enums it sees in signatures into matching Dart
//! types automatically (the `uniffi::*` derives they carry do not interfere with
//! FRB codegen), so [`crate::service::kind::ServiceKind`],
//! [`crate::service::provider::Capability`],
//! [`crate::service::kind::CredentialField`], [`crate::domain::AppInfo`],
//! [`crate::domain::CustomerReview`], [`crate::domain::ReviewResponse`],
//! [`crate::domain::CustomerReviewsPage`] and [`crate::error::StackError`] all
//! cross as proper Dart types without any mirror types defined here.

use std::sync::{Arc, Mutex};

use flutter_rust_bridge::DartFnFuture;

use crate::apple_id::AppleIdSignIn;
use crate::auth::apple_session::flow::{AppleCodeMethod, AppleSignInStep};
use crate::auth::apple_session::session::AppleTeam;
use crate::crypto::{self, CryptoError, ScexportPayload};
use crate::domain::stores::{
    StoreApp, StoreBuild, StoreCapability, StoreListing, StoreProvider, StoreRelease,
    StoreReleasesAndTesterGroups, TeamMember, TesterGroup,
};
use crate::domain::{
    AccessibilityDeclarationInfo, AccountExport, AnalyticsReportData, AnalyticsReportInstancesPage,
    AnalyticsReportRequest, AnalyticsReportRequestsPage, AnalyticsReportSegmentsPage,
    AnalyticsReportsPage, AppCategoryInfo, AppInfo, AppInfoDetails, AppInfoLocalizationInfo,
    AppReviewDetailInfo, AppStoreLocalizationInfo, AppStoreVersionInfo, BetaAppLocalizationInfo,
    BetaAppReviewDetailInfo, BetaBuildLocalizationInfo, BetaGroupInfo, BetaTesterInfo,
    BuildDetailInfo, BuildInfo, BuildsPage, BundleIdCapabilityInfo, BundleIdInfo, CertificateInfo,
    CustomerReview, CustomerReviewsPage, DeviceInfo, PhasedReleaseInfo, ProvisioningProfileInfo,
    ReviewResponse, ScreenshotInfo, ScreenshotSetInfo, TeamMemberInfo, UserInfo,
};
use crate::error::StackError;
use crate::ports::{BlobStore, CredentialStore, DebugLogger, SessionStore};
use crate::service::kind::{CredentialField, ServiceKind};
use crate::service::provider::{Capability, Provider};
use crate::service::registry;
use crate::service::stores_sync;
use crate::service::sync::SyncService;

// ---------------------------------------------------------------------------
// Free functions (mirror `crate::facade`)
// ---------------------------------------------------------------------------

/// Every service the core can connect today, for the Dart host's service picker.
///
/// Calls the same real core logic as the UniFFI facade
/// ([`crate::facade::available_services`]) — `registry::available_services()` —
/// and hands the result to the FRB binding. FRB mirrors [`ServiceKind`] into a
/// matching Dart enum, so the Dart side receives the real value from real core
/// code.
///
/// # Examples
///
/// ```
/// # use stack_core::frb_api::available_services;
/// # use stack_core::ServiceKind;
/// assert_eq!(
///     available_services(),
///     vec![ServiceKind::AppStoreConnect, ServiceKind::GooglePlay]
/// );
/// ```
#[flutter_rust_bridge::frb(sync)]
pub fn available_services() -> Vec<ServiceKind> {
    registry::available_services()
}

/// The credential form the host should render to connect an account of `kind`.
///
/// Mirrors [`crate::facade::credential_schema`]. Synchronous: it only inspects
/// the static schema. FRB mirrors [`CredentialField`] into a Dart class.
#[flutter_rust_bridge::frb(sync)]
pub fn credential_schema(kind: ServiceKind) -> Vec<CredentialField> {
    registry::credential_schema(kind)
}

/// A single resolved credential the Dart host hands to [`connect`].
///
/// The UniFFI facade reads secrets through the host's (sync) `CredentialStore`
/// foreign trait. FRB cannot reuse that export and its only Dart-callback
/// mechanism is async, so the Dart host instead reads its own secure storage
/// and passes the already-resolved `(key, value)` pairs here as plain data. The
/// FRB facade wraps them in an in-memory [`CredentialStore`] and runs the exact
/// same `registry::build` the UniFFI `connect` runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrbCredential {
    /// The schema key (e.g. `issuerId`), matching a [`CredentialField::key`].
    pub key: String,
    /// The secret value for that key.
    pub value: String,
}

/// Reads the secrets the Dart host supplies and builds a connected provider.
///
/// Mirror of [`crate::facade::connect`]. Synchronous on purpose: it only wraps
/// the supplied secrets and builds the provider — no network. The returned
/// [`FrbProvider`] does the async work (`validate`, `fetch_apps`).
///
/// Key handling differs per service. App Store Connect keeps its `.p8` as-is
/// and parses it on the first request. Google Play parses its private key here,
/// including one local test signature, so a blank field or an unusable key is
/// rejected at connect rather than on the first request.
///
/// `debug_logger` is an async Dart closure invoked once per already-formatted
/// HTTP trace line (runnable cURL request + response). It is gated by
/// `debug_logging`: only when `debug_logging` is `true` is it wired into the
/// core's (sync) [`DebugLogger`] (via a buffer drained to Dart after each async
/// call, so the sync `log` never blocks on the Dart executor). When
/// `debug_logging` is `false` the closure is never called and the core never
/// logs — mirroring the UniFFI `debug_logger: None` release path.
///
/// (The flag exists because flutter_rust_bridge 2.12 cannot express an
/// `Option<DartFn>` parameter — its `DartFn` Rust-side representation is a
/// placeholder that an `Option` cannot wrap. A required callback plus a boolean
/// gate is the faithful, single-call equivalent. The host passes a no-op closure
/// and `false` in release builds.)
///
/// # Errors
/// [`StackError::InvalidCredentials`] if a required secret is missing from
/// `credentials`, or, for Google Play, if a field is blank or the private key is
/// not a usable RSA key.
pub fn connect(
    kind: ServiceKind,
    account_id: String,
    credentials: Vec<FrbCredential>,
    debug_logging: bool,
    debug_logger: impl Fn(String) -> DartFnFuture<()> + Send + Sync + 'static,
) -> Result<FrbProvider, StackError> {
    let store: Arc<dyn CredentialStore> =
        Arc::new(MapCredentialStore::new(&account_id, credentials));

    let (core_logger, log_buffer): (Option<Arc<dyn DebugLogger>>, Option<Arc<LogBuffer>>) =
        if debug_logging {
            let buffer = Arc::new(LogBuffer::new(debug_logger));
            (Some(buffer.clone()), Some(buffer))
        } else {
            (None, None)
        };

    let inner = registry::build(kind, &account_id, &store, core_logger)?;
    Ok(FrbProvider {
        inner: Provider::new(inner, &account_id),
        log_buffer,
        session_buffer: None,
    })
}

/// Builds a connected App Store Connect provider for an account added with
/// "Sign in with Apple ID", from the session blob [`FrbAppleSignIn::finish`]
/// returned.
///
/// Mirror of [`crate::facade::connect_with_apple_session`]. The UniFFI version
/// takes the host's (sync) `SessionStore` foreign trait; FRB cannot reuse it
/// and its Dart callbacks are async, so the Dart host passes the blob it
/// stored as plain data, and the core keeps every refreshed session in an
/// in-memory store the host drains with
/// [`FrbProvider::take_refreshed_session`] after its calls (then writes it to
/// its secure storage). `team_id`, the session-only capability set
/// (Analytics Reports are left out; provisioning goes to the Developer Portal,
/// except renaming or deleting a bundle id, which return
/// `StackError::Unsupported`) and `StackError::SessionExpired` on an HTTP 401
/// are as in the UniFFI version. `debug_logging` / `debug_logger` are as in
/// [`connect`]; session secrets are redacted from the trace.
///
/// # Errors
/// [`StackError::InvalidCredentials`] for a blank `account_id` or an empty
/// blob; [`StackError::Decode`] for a blob the core cannot read.
pub fn connect_with_apple_session(
    account_id: String,
    team_id: u64,
    session_blob: Vec<u8>,
    debug_logging: bool,
    debug_logger: impl Fn(String) -> DartFnFuture<()> + Send + Sync + 'static,
) -> Result<FrbProvider, StackError> {
    let (core_logger, log_buffer): (Option<Arc<dyn DebugLogger>>, Option<Arc<LogBuffer>>) =
        if debug_logging {
            let buffer = Arc::new(LogBuffer::new(debug_logger));
            (Some(buffer.clone()), Some(buffer))
        } else {
            (None, None)
        };
    let sessions = Arc::new(LatestSessionStore::new(&account_id, session_blob));
    let store: Arc<dyn SessionStore> = sessions.clone();
    let inner = registry::build_with_apple_session(&account_id, team_id, store, core_logger)?;
    Ok(FrbProvider {
        inner: Provider::new(inner, &account_id),
        log_buffer,
        session_buffer: Some(sessions),
    })
}

/// Starts an Apple ID sign-in ("Sign in with Apple ID" for App Store Connect)
/// against Apple's production hosts. Mirror of the UniFFI
/// [`AppleIdSignIn`] constructor. Offline.
///
/// # Errors
/// [`StackError::Network`] when the HTTP client cannot be built.
#[flutter_rust_bridge::frb(sync)]
pub fn apple_sign_in() -> Result<FrbAppleSignIn, StackError> {
    Ok(FrbAppleSignIn {
        inner: AppleIdSignIn::new(None)?,
    })
}

/// Starts an Apple ID sign-in over a saved session blob (signing in again
/// after `StackError::SessionExpired`; the trust cookie can spare the code).
/// Mirror of [`AppleIdSignIn::with_saved_session`]. Offline.
///
/// # Errors
/// [`StackError::Decode`] when `blob` is not a session this core wrote.
#[flutter_rust_bridge::frb(sync)]
pub fn apple_sign_in_with_saved_session(blob: Vec<u8>) -> Result<FrbAppleSignIn, StackError> {
    Ok(FrbAppleSignIn {
        inner: AppleIdSignIn::with_saved_session(blob, None)?,
    })
}

/// FRB-exposed Apple ID sign-in: a thin opaque wrapper over the core
/// [`AppleIdSignIn`] (same methods, same errors; see its docs).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbAppleSignIn {
    inner: Arc<AppleIdSignIn>,
}

impl FrbAppleSignIn {
    /// Starts the sign-in with the Apple ID and its password (used once,
    /// never stored). See [`AppleIdSignIn::start`].
    ///
    /// # Errors
    /// See [`AppleIdSignIn`].
    pub async fn start(
        &self,
        email: String,
        password: String,
    ) -> Result<AppleSignInStep, StackError> {
        self.inner.start(email, password).await
    }

    /// Asks Apple to text a code to `phone_id`. See
    /// [`AppleIdSignIn::request_sms`].
    ///
    /// # Errors
    /// See [`AppleIdSignIn`].
    pub async fn request_sms(&self, phone_id: u64) -> Result<AppleSignInStep, StackError> {
        self.inner.request_sms(phone_id).await
    }

    /// Submits the two-factor code. See [`AppleIdSignIn::submit_code`].
    ///
    /// # Errors
    /// `StackError::InvalidCredentials` for a wrong code; see
    /// [`AppleIdSignIn`].
    pub async fn submit_code(
        &self,
        code: String,
        method: AppleCodeMethod,
    ) -> Result<AppleSignInStep, StackError> {
        self.inner.submit_code(code, method).await
    }

    /// The Apple ID's teams once signed in (empty before).
    pub async fn teams(&self) -> Vec<AppleTeam> {
        self.inner.teams().await
    }

    /// Ends the sign-in and returns the session blob to store securely. See
    /// [`AppleIdSignIn::finish`].
    ///
    /// # Errors
    /// See [`AppleIdSignIn::finish`].
    pub async fn finish(&self) -> Result<Vec<u8>, StackError> {
        self.inner.finish().await
    }
}

/// Builds an [`FrbSyncService`] that syncs `provider` for `account_id`.
///
/// Mirror of [`crate::facade::make_sync_service`]. The UniFFI version takes a
/// host `BlobStore` foreign trait up front; FRB instead takes the Dart blob
/// persistence callback later, at [`FrbSyncService::sync_apps`] time (FRB's Dart
/// callbacks are async, and `sync_apps` is the only place persistence runs).
/// Synchronous: it only wires the handles together.
#[flutter_rust_bridge::frb(sync)]
pub fn make_sync_service(provider: &FrbProvider, account_id: String) -> FrbSyncService {
    FrbSyncService {
        provider: provider.inner.clone(),
        account_id,
        log_buffer: provider.log_buffer.clone(),
    }
}

// ---------------------------------------------------------------------------
// `.scexport` account export crypto (cross-compatible with the iOS app)
// ---------------------------------------------------------------------------

/// The provider discriminator the iOS export format uses for App Store Connect.
const PROVIDER_APPLE: &str = "apple";

/// iOS on-disk credential keys for an Apple account.
const IOS_KEY_ISSUER_ID: &str = "issuerID";
const IOS_KEY_PRIVATE_KEY_ID: &str = "privateKeyID";
const IOS_KEY_PRIVATE_KEY: &str = "privateKey";

/// Decrypts a `.scexport` byte buffer into an [`AccountExport`] the Dart host can
/// connect with.
///
/// The byte format is identical to the iOS app's `AccountCrypto` (magic `SCEX`,
/// versions v1/v2/v3, PBKDF2/HKDF key derivation, AES-256-GCM), so files are
/// interchangeable between iOS and the Flutter apps. After decryption the Apple
/// credential keys are remapped from the iOS on-disk keys
/// (`issuerID`/`privateKeyID`/`privateKey`) to the App Store Connect *schema*
/// keys (`issuerId`/`keyId`/`privateKeyP8`) so the result can be handed straight
/// to the connect/add-account flow. For non-Apple providers the credential map
/// is passed through unchanged (the Dart layer rejects non-Apple imports).
///
/// Synchronous: pure CPU work (key derivation + AES-GCM), no I/O.
///
/// # Errors
/// - [`StackError::Auth`] when the password is wrong or the file is corrupted
///   (AES-GCM authentication failure).
/// - [`StackError::Decode`] for an invalid file format, an unsupported version,
///   malformed JSON, or a missing required field (`name`/`providerType`/
///   `credentials`).
#[flutter_rust_bridge::frb(sync)]
pub fn decrypt_scexport(bytes: Vec<u8>, password: String) -> Result<AccountExport, StackError> {
    let payload = crypto::decrypt(&bytes, &password).map_err(map_crypto_error)?;

    let credentials = if payload.provider_type == PROVIDER_APPLE {
        remap_ios_to_schema(&payload.credentials)
    } else {
        // Non-Apple providers (Firebase / Google Play) keep their raw keys
        // (e.g. `serviceAccountJSON`); the Dart layer rejects them on import.
        payload.credentials.clone()
    };

    Ok(AccountExport {
        name: payload.name,
        provider_type: payload.provider_type,
        apps_bundles: payload.apps_bundles,
        credentials,
    })
}

/// Encrypts an [`AccountExport`] into a v3 `.scexport` byte buffer, byte-for-byte
/// compatible with the iOS app.
///
/// The Apple credential keys are remapped from the App Store Connect *schema*
/// keys (`issuerId`/`keyId`/`privateKeyP8`) back to the iOS on-disk keys
/// (`issuerID`/`privateKeyID`/`privateKey`) before serialization, so the file an
/// exported account produces opens unchanged in the iOS app. A fresh account
/// `id` (UUID v4) and `createdAt` (RFC3339-ish "now") are generated; `rules` and
/// `role` are omitted (iOS treats both as optional). Non-Apple credential maps
/// are passed through unchanged.
///
/// Synchronous: pure CPU work (key derivation + AES-GCM), no I/O.
///
/// # Errors
/// - [`StackError::Decode`] when a required field (`name`/`providerType`/
///   `credentials`) is missing, or on an internal serialization/encryption
///   failure.
#[flutter_rust_bridge::frb(sync)]
pub fn encrypt_scexport(account: AccountExport, password: String) -> Result<Vec<u8>, StackError> {
    let credentials = if account.provider_type == PROVIDER_APPLE {
        remap_schema_to_ios(&account.credentials)
    } else {
        account.credentials.clone()
    };

    let payload = ScexportPayload {
        id: Some(uuid::Uuid::new_v4().to_string()),
        name: account.name,
        provider_type: account.provider_type,
        created_at: Some(now_iso8601()),
        role: None,
        expiration_date: None,
        rules: None,
        apps_bundles: account.apps_bundles,
        credentials,
    };

    crypto::encrypt(&payload, &password).map_err(map_crypto_error)
}

/// Maps a [`CryptoError`] onto the existing [`StackError`] surface (no new
/// variant, to avoid churn in the Dart error enum): an AES-GCM auth failure is an
/// `Auth` error; everything else (bad format, unsupported version, bad JSON,
/// missing field) is a `Decode` error.
fn map_crypto_error(err: CryptoError) -> StackError {
    match err {
        CryptoError::DecryptAuthFailure => StackError::auth(err.to_string()),
        CryptoError::InvalidFormat(_)
        | CryptoError::UnsupportedVersion(_)
        | CryptoError::InvalidJson(_)
        | CryptoError::MissingField(_) => StackError::decode(err.to_string()),
    }
}

/// Remaps a decrypted iOS Apple credential map to the App Store Connect schema
/// keys. Unknown keys are preserved verbatim so nothing is silently dropped.
fn remap_ios_to_schema(
    ios: &std::collections::HashMap<String, String>,
) -> std::collections::HashMap<String, String> {
    remap(
        ios,
        &[
            (IOS_KEY_ISSUER_ID, crate::providers::appstore::KEY_ISSUER_ID),
            (
                IOS_KEY_PRIVATE_KEY_ID,
                crate::providers::appstore::KEY_KEY_ID,
            ),
            (
                IOS_KEY_PRIVATE_KEY,
                crate::providers::appstore::KEY_PRIVATE_KEY_P8,
            ),
        ],
    )
}

/// Remaps an App Store Connect schema credential map back to the iOS on-disk
/// Apple keys. Inverse of [`remap_ios_to_schema`].
fn remap_schema_to_ios(
    schema: &std::collections::HashMap<String, String>,
) -> std::collections::HashMap<String, String> {
    remap(
        schema,
        &[
            (crate::providers::appstore::KEY_ISSUER_ID, IOS_KEY_ISSUER_ID),
            (
                crate::providers::appstore::KEY_KEY_ID,
                IOS_KEY_PRIVATE_KEY_ID,
            ),
            (
                crate::providers::appstore::KEY_PRIVATE_KEY_P8,
                IOS_KEY_PRIVATE_KEY,
            ),
        ],
    )
}

/// Renames keys per `mapping` (`from` → `to`), preserving values; keys not in the
/// mapping are copied through unchanged.
fn remap(
    source: &std::collections::HashMap<String, String>,
    mapping: &[(&str, &str)],
) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::with_capacity(source.len());
    for (key, value) in source {
        let renamed = mapping
            .iter()
            .find(|(from, _)| *from == key.as_str())
            .map(|(_, to)| (*to).to_string())
            .unwrap_or_else(|| key.clone());
        out.insert(renamed, value.clone());
    }
    out
}

/// Current UTC time as an ISO8601 / RFC3339 string (`YYYY-MM-DDTHH:MM:SSZ`),
/// matching the iOS `ISO8601DateFormatter` default output. Computed from the Unix
/// epoch without pulling in a date crate, since the core treats timestamps as
/// opaque strings.
fn now_iso8601() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    // Civil-date conversion from days since the Unix epoch (Howard Hinnant's
    // algorithm), kept self-contained so the core takes no date dependency.
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

// ---------------------------------------------------------------------------
// Opaque handles
// ---------------------------------------------------------------------------

/// FRB-exposed provider handle: a thin opaque wrapper around the core
/// `Arc<Provider>`. Mirrors the async/sync split of the UniFFI [`Provider`]
/// surface for Phase 1 (validate, fetch_apps, reviews discovery), plus the cheap
/// `kind`/`capabilities` accessors. Adding a *service* never changes this
/// surface; only adding a *capability* would.
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbProvider {
    inner: Arc<Provider>,
    /// Present only when a Dart debug logger was supplied to [`connect`]; drained
    /// to Dart after each async call so the sync core `log` never blocks.
    log_buffer: Option<Arc<LogBuffer>>,
    /// Present only for an Apple ID session account
    /// ([`connect_with_apple_session`]): the newest refreshed session blob.
    session_buffer: Option<Arc<LatestSessionStore>>,
}

impl FrbProvider {
    /// Which service this provider speaks to.
    #[flutter_rust_bridge::frb(sync)]
    pub fn kind(&self) -> ServiceKind {
        self.inner.kind()
    }

    /// The capabilities exposed for the connected account.
    #[flutter_rust_bridge::frb(sync)]
    pub fn capabilities(&self) -> Vec<Capability> {
        self.inner.capabilities()
    }

    /// Verifies the stored credentials against the live service.
    ///
    /// For Google Play, `Ok` means the key works and the Play Developer
    /// Reporting API is enabled; it does not guarantee the service account can
    /// see any app yet (Play Console access can take hours to propagate).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Auth`] when the credentials are rejected, or a
    /// transport/decoding error.
    pub async fn validate(&self) -> Result<(), StackError> {
        let result = self.inner.validate().await;
        self.flush_logs().await;
        result
    }

    /// Lists the apps visible to the connected account.
    ///
    /// # Errors
    /// [`StackError::Unsupported`] if the provider lacks the Apps capability;
    /// otherwise a transport, HTTP, or decoding error.
    pub async fn fetch_apps(&self) -> Result<Vec<AppInfo>, StackError> {
        let result = self.inner.fetch_apps().await;
        self.flush_logs().await;
        result
    }

    /// The Reviews capability handle, or `None` when this provider does not
    /// expose reviews. Mirrors [`Provider::reviews`]: the discovery mechanism is
    /// a `None` return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn reviews(&self) -> Option<FrbReviews> {
        self.inner.reviews().map(|inner| FrbReviews {
            inner,
            log_buffer: self.log_buffer.clone(),
        })
    }

    /// The Builds capability handle, or `None` when this provider does not expose
    /// builds. Mirrors [`Provider::builds`]: the discovery mechanism is a `None`
    /// return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn builds(&self) -> Option<FrbBuilds> {
        self.inner.builds().map(|inner| FrbBuilds {
            inner,
            log_buffer: self.log_buffer.clone(),
        })
    }

    /// The App Store Versions capability handle, or `None` when this provider does
    /// not expose versions. Mirrors [`Provider::app_store_versions`]: the discovery
    /// mechanism is a `None` return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn app_store_versions(&self) -> Option<FrbAppStoreVersions> {
        self.inner
            .app_store_versions()
            .map(|inner| FrbAppStoreVersions {
                inner,
                log_buffer: self.log_buffer.clone(),
            })
    }

    /// The Beta Groups (TestFlight) capability handle, or `None` when this provider
    /// does not expose beta groups. Mirrors [`Provider::beta_groups`]: the discovery
    /// mechanism is a `None` return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn beta_groups(&self) -> Option<FrbBetaGroups> {
        self.inner.beta_groups().map(|inner| FrbBetaGroups {
            inner,
            log_buffer: self.log_buffer.clone(),
        })
    }

    /// The App Metadata capability handle, or `None` when this provider does not
    /// expose app metadata. Mirrors [`Provider::app_metadata`]: the discovery
    /// mechanism is a `None` return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn app_metadata(&self) -> Option<FrbAppMetadata> {
        self.inner.app_metadata().map(|inner| FrbAppMetadata {
            inner,
            log_buffer: self.log_buffer.clone(),
        })
    }

    /// The Beta App Localizations capability handle, or `None` when this provider
    /// does not expose beta app localizations. Mirrors
    /// [`Provider::beta_app_localizations`]: the discovery mechanism is a `None`
    /// return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn beta_app_localizations(&self) -> Option<FrbBetaAppLocalizations> {
        self.inner
            .beta_app_localizations()
            .map(|inner| FrbBetaAppLocalizations {
                inner,
                log_buffer: self.log_buffer.clone(),
            })
    }

    /// The Beta Build Localizations capability handle, or `None` when this provider
    /// does not expose beta build localizations. Mirrors
    /// [`Provider::beta_build_localizations`]: the discovery mechanism is a `None`
    /// return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn beta_build_localizations(&self) -> Option<FrbBetaBuildLocalizations> {
        self.inner
            .beta_build_localizations()
            .map(|inner| FrbBetaBuildLocalizations {
                inner,
                log_buffer: self.log_buffer.clone(),
            })
    }

    /// The Beta App Review Detail capability handle, or `None` when this provider
    /// does not expose the beta app review detail. Mirrors
    /// [`Provider::beta_app_review_detail`]: the discovery mechanism is a `None`
    /// return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn beta_app_review_detail(&self) -> Option<FrbBetaAppReviewDetail> {
        self.inner
            .beta_app_review_detail()
            .map(|inner| FrbBetaAppReviewDetail {
                inner,
                log_buffer: self.log_buffer.clone(),
            })
    }

    /// The Accessibility Declarations capability handle, or `None` when this
    /// provider does not expose accessibility declarations. Mirrors
    /// [`Provider::accessibility_declarations`]: the discovery mechanism is a `None`
    /// return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn accessibility_declarations(&self) -> Option<FrbAccessibilityDeclarations> {
        self.inner
            .accessibility_declarations()
            .map(|inner| FrbAccessibilityDeclarations {
                inner,
                log_buffer: self.log_buffer.clone(),
            })
    }

    /// The Users capability handle, or `None` when this provider does not expose
    /// user management. Mirrors [`Provider::users`]: the discovery mechanism is a
    /// `None` return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn users(&self) -> Option<FrbUsers> {
        self.inner.users().map(|inner| FrbUsers {
            inner,
            log_buffer: self.log_buffer.clone(),
        })
    }

    /// The Devices capability handle, or `None` when this provider does not expose
    /// device management. Mirrors [`Provider::devices`]: the discovery mechanism is
    /// a `None` return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn devices(&self) -> Option<FrbDevices> {
        self.inner.devices().map(|inner| FrbDevices {
            inner,
            log_buffer: self.log_buffer.clone(),
        })
    }

    /// The BundleIds capability handle, or `None` when this provider does not
    /// expose bundle ID management. Mirrors [`Provider::bundle_ids`]: the discovery
    /// mechanism is a `None` return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn bundle_ids(&self) -> Option<FrbBundleIds> {
        self.inner.bundle_ids().map(|inner| FrbBundleIds {
            inner,
            log_buffer: self.log_buffer.clone(),
        })
    }

    /// The Certificates capability handle, or `None` when this provider does not
    /// expose certificate management. Mirrors [`Provider::certificates`]: the
    /// discovery mechanism is a `None` return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn certificates(&self) -> Option<FrbCertificates> {
        self.inner.certificates().map(|inner| FrbCertificates {
            inner,
            log_buffer: self.log_buffer.clone(),
        })
    }

    /// The Profiles capability handle, or `None` when this provider does not expose
    /// provisioning profile management. Mirrors [`Provider::profiles`]: the
    /// discovery mechanism is a `None` return, not an error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn profiles(&self) -> Option<FrbProfiles> {
        self.inner.profiles().map(|inner| FrbProfiles {
            inner,
            log_buffer: self.log_buffer.clone(),
        })
    }

    /// The Analytics (App Store Connect Analytics Reports) capability handle, or
    /// `None` when this provider does not expose analytics. Mirrors
    /// [`Provider::analytics`]: the discovery mechanism is a `None` return, not an
    /// error.
    #[flutter_rust_bridge::frb(sync)]
    pub fn analytics(&self) -> Option<FrbAnalytics> {
        self.inner.analytics().map(|inner| FrbAnalytics {
            inner,
            log_buffer: self.log_buffer.clone(),
        })
    }

    /// The Stores category facet (apps, releases, builds, team, tester groups
    /// and listings in one shared shape for every store), or `None` when the
    /// provider is not a store. Mirrors [`Provider::stores`].
    #[flutter_rust_bridge::frb(sync)]
    pub fn stores(&self) -> Option<FrbStores> {
        self.inner.stores().map(|inner| FrbStores {
            inner,
            log_buffer: self.log_buffer.clone(),
        })
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }

    /// The newest session blob the core saved since the last call (Apple
    /// refreshed the cookies, or the team was switched), for the Dart host to
    /// write to its secure storage; `None` when nothing changed or for an
    /// API-key account. Call it after the provider's (or any capability
    /// handle's) async calls.
    #[flutter_rust_bridge::frb(sync)]
    pub fn take_refreshed_session(&self) -> Option<Vec<u8>> {
        self.session_buffer.as_ref().and_then(|b| b.take())
    }
}

/// FRB-exposed Reviews capability handle: a thin opaque wrapper around the core
/// `Arc<Reviews>`. Reached via [`FrbProvider::reviews`]. Exposes the Phase 1
/// review surface (list, paged list, reply).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbReviews {
    inner: Arc<crate::service::capabilities::reviews::Reviews>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbReviews {
    /// Lists the end-user reviews for `app_id`, newest first, including any
    /// developer responses.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn fetch_customer_reviews(
        &self,
        app_id: String,
    ) -> Result<Vec<CustomerReview>, StackError> {
        let result = self.inner.fetch_customer_reviews(app_id).await;
        self.flush_logs().await;
        result
    }

    /// Fetches a single page of customer reviews for incremental (load-more)
    /// paging, returning the page's reviews plus an opaque `nextToken`.
    ///
    /// `sort` is the raw ASC sort value (`-createdDate` | `createdDate` |
    /// `-rating` | `rating`), passed through unchanged. `filter_rating` is empty
    /// for no filter, else the ratings to include. `page_token` is `None` for
    /// the first page; otherwise pass back a previous call's `nextToken`
    /// verbatim. The returned `nextToken` is `None` once the last page is
    /// reached.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_customer_reviews_page(
        &self,
        app_id: String,
        sort: String,
        filter_rating: Vec<String>,
        limit: u32,
        page_token: Option<String>,
    ) -> Result<CustomerReviewsPage, StackError> {
        let result = self
            .inner
            .fetch_customer_reviews_page(app_id, sort, filter_rating, limit, page_token)
            .await;
        self.flush_logs().await;
        result
    }

    /// Creates or replaces the developer response for `review_id` with `body`,
    /// returning the resulting response (upsert).
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx response, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn reply_to_review(
        &self,
        review_id: String,
        body: String,
    ) -> Result<ReviewResponse, StackError> {
        let result = self.inner.reply_to_review(review_id, body).await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed Builds capability handle: a thin opaque wrapper around the core
/// `Arc<Builds>`. Reached via [`FrbProvider::builds`]. Mirrors the TestFlight/
/// release build surface (list/page builds, group builds, detail, current build,
/// expire, attach, submit for beta review, add/remove to groups).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbBuilds {
    inner: Arc<crate::service::capabilities::builds::Builds>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbBuilds {
    /// Lists the builds for `app_id`, newest first (by upload date), up to
    /// `limit`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub async fn fetch_builds(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<BuildInfo>, StackError> {
        let result = self.inner.fetch_builds(app_id, limit).await;
        self.flush_logs().await;
        result
    }

    /// Fetches a single page of builds for `app_id`, newest first (by upload
    /// date), up to `limit`. When `platform` is `Some`, only builds for that
    /// platform are returned; when `processing_states` is non-empty, only builds
    /// in those states are returned. Pass a prior call's `next_token` back as
    /// `page_token` to load the next page.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_builds_page(
        &self,
        app_id: String,
        platform: Option<String>,
        processing_states: Vec<String>,
        limit: u32,
        page_token: Option<String>,
    ) -> Result<BuildsPage, StackError> {
        let result = self
            .inner
            .fetch_builds_page(app_id, platform, processing_states, limit, page_token)
            .await;
        self.flush_logs().await;
        result
    }

    /// Lists the builds belonging to the beta group `group_id`, newest first (by
    /// upload date), up to `limit`, following pagination to the end.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_builds_for_group(
        &self,
        group_id: String,
        limit: u32,
    ) -> Result<Vec<BuildInfo>, StackError> {
        let result = self.inner.fetch_builds_for_group(group_id, limit).await;
        self.flush_logs().await;
        result
    }

    /// Fetches the full detail of the build `build_id`: the enriched build plus
    /// its associated beta groups and per-locale "What to Test" localizations.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_build_detail(
        &self,
        build_id: String,
    ) -> Result<BuildDetailInfo, StackError> {
        let result = self.inner.fetch_build_detail(build_id).await;
        self.flush_logs().await;
        result
    }

    /// Fetches the build currently attached to the App Store version `version_id`,
    /// or `None` when no build is attached.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_current_build(
        &self,
        version_id: String,
    ) -> Result<Option<BuildInfo>, StackError> {
        let result = self.inner.fetch_current_build(version_id).await;
        self.flush_logs().await;
        result
    }

    /// Marks the build `build_id` as expired (sets its `expired` attribute to
    /// `true`).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn expire_build(&self, build_id: String) -> Result<(), StackError> {
        let result = self.inner.expire_build(build_id).await;
        self.flush_logs().await;
        result
    }

    /// Attaches the build `build_id` to the App Store version `version_id` (sets
    /// the version's `build` to-one relationship).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn attach_build(
        &self,
        version_id: String,
        build_id: String,
    ) -> Result<(), StackError> {
        let result = self.inner.attach_build(version_id, build_id).await;
        self.flush_logs().await;
        result
    }

    /// Submits the build `build_id` for beta (TestFlight) review by creating a
    /// beta app review submission.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn submit_build_for_beta_review(&self, build_id: String) -> Result<(), StackError> {
        let result = self.inner.submit_build_for_beta_review(build_id).await;
        self.flush_logs().await;
        result
    }

    /// Adds the build `build_id` to each beta group in `group_ids` (appends to the
    /// build's `betaGroups` to-many relationship). An empty `group_ids` issues the
    /// request with an empty linkage array.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn add_build_to_groups(
        &self,
        build_id: String,
        group_ids: Vec<String>,
    ) -> Result<(), StackError> {
        let result = self.inner.add_build_to_groups(build_id, group_ids).await;
        self.flush_logs().await;
        result
    }

    /// Removes the build `build_id` from the beta group `group_id` (deletes the
    /// build from the group's `builds` to-many relationship).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn remove_build_from_group(
        &self,
        build_id: String,
        group_id: String,
    ) -> Result<(), StackError> {
        let result = self.inner.remove_build_from_group(build_id, group_id).await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed App Store Versions capability handle: a thin opaque wrapper around
/// the core `Arc<AppStoreVersions>`. Reached via
/// [`FrbProvider::app_store_versions`]. Mirrors the version CRUD, lifecycle
/// (submit/cancel/release/reject), phased-release, localization, screenshot, and
/// app-review-detail surface.
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbAppStoreVersions {
    inner: Arc<crate::service::capabilities::app_store_versions::AppStoreVersions>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbAppStoreVersions {
    /// Lists the App Store versions for `app_id`, up to `limit`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub async fn fetch_versions(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<AppStoreVersionInfo>, StackError> {
        let result = self.inner.fetch_versions(app_id, limit).await;
        self.flush_logs().await;
        result
    }

    /// Creates a new App Store version for `app_id` on `platform` with
    /// `version_string`, returning the created version. `platform` is the raw ASC
    /// value (`IOS` / `MAC_OS` / `TV_OS` / `VISION_OS`).
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx response, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn create_version(
        &self,
        app_id: String,
        platform: String,
        version_string: String,
    ) -> Result<AppStoreVersionInfo, StackError> {
        let result = self
            .inner
            .create_version(app_id, platform, version_string)
            .await;
        self.flush_logs().await;
        result
    }

    /// Updates the version identified by `id`, sending only the provided
    /// attributes. `earliest_release_date` is a raw ISO8601 string passed through
    /// verbatim — the core does no date parsing.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx response or [`StackError::Network`] on
    /// transport failure.
    pub async fn update_version(
        &self,
        id: String,
        version_string: Option<String>,
        copyright: Option<String>,
        release_type: Option<String>,
        earliest_release_date: Option<String>,
    ) -> Result<(), StackError> {
        let result = self
            .inner
            .update_version(
                id,
                version_string,
                copyright,
                release_type,
                earliest_release_date,
            )
            .await;
        self.flush_logs().await;
        result
    }

    /// Deletes the version identified by `id`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx response or [`StackError::Network`] on
    /// transport failure.
    pub async fn delete_version(&self, id: String) -> Result<(), StackError> {
        let result = self.inner.delete_version(id).await;
        self.flush_logs().await;
        result
    }

    /// Submits the version `version_id` of `app_id` for App Store review. When
    /// `platform` is `Some`, the review submission is scoped to that raw ASC
    /// platform value (`IOS` / `MAC_OS` / `TV_OS` / `VISION_OS`); when `None`, the
    /// submission carries no platform attribute.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn submit_for_review(
        &self,
        app_id: String,
        version_id: String,
        platform: Option<String>,
    ) -> Result<(), StackError> {
        let result = self
            .inner
            .submit_for_review(app_id, version_id, platform)
            .await;
        self.flush_logs().await;
        result
    }

    /// Cancels the active (waiting-for-review or in-review) submission for
    /// `app_id`. When no such submission exists this is a no-op that returns
    /// `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn cancel_review(&self, app_id: String) -> Result<(), StackError> {
        let result = self.inner.cancel_review(app_id).await;
        self.flush_logs().await;
        result
    }

    /// Manually releases the approved version identified by `version_id`. Any 2xx
    /// is treated as success.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn release_version(&self, version_id: String) -> Result<(), StackError> {
        let result = self.inner.release_version(version_id).await;
        self.flush_logs().await;
        result
    }

    /// Cancels the active submission for `app_id`, removing a not-yet-approved
    /// submission from review. When there is no active submission this is a no-op
    /// that returns `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn cancel_submission(&self, app_id: String) -> Result<(), StackError> {
        let result = self.inner.cancel_submission(app_id).await;
        self.flush_logs().await;
        result
    }

    /// Rejects the approved (pending-developer-release) version identified by
    /// `version_id`. When the version has no submission this is a no-op that
    /// returns `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn reject_version(&self, version_id: String) -> Result<(), StackError> {
        let result = self.inner.reject_version(version_id).await;
        self.flush_logs().await;
        result
    }

    /// Fetches the phased (staged) release for `version_id`. Returns `Ok(None)`
    /// when no phased release exists.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn fetch_phased_release(
        &self,
        version_id: String,
    ) -> Result<Option<PhasedReleaseInfo>, StackError> {
        let result = self.inner.fetch_phased_release(version_id).await;
        self.flush_logs().await;
        result
    }

    /// Creates a phased (staged) release for `version_id` with the initial
    /// `state`, returning the created phased release. `state` is the raw ASC
    /// `phasedReleaseState` value (`INACTIVE` / `ACTIVE` / `PAUSED` / `COMPLETE`).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn create_phased_release(
        &self,
        version_id: String,
        state: String,
    ) -> Result<PhasedReleaseInfo, StackError> {
        let result = self.inner.create_phased_release(version_id, state).await;
        self.flush_logs().await;
        result
    }

    /// Deletes the phased release identified by `id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn delete_phased_release(&self, id: String) -> Result<(), StackError> {
        let result = self.inner.delete_phased_release(id).await;
        self.flush_logs().await;
        result
    }

    /// Updates the `state` of the phased release identified by `id`, returning the
    /// updated phased release. `state` is the raw ASC `phasedReleaseState` value
    /// (`INACTIVE` / `ACTIVE` / `PAUSED` / `COMPLETE`).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn update_phased_release_state(
        &self,
        id: String,
        state: String,
    ) -> Result<PhasedReleaseInfo, StackError> {
        let result = self.inner.update_phased_release_state(id, state).await;
        self.flush_logs().await;
        result
    }

    /// Lists the version localizations for `version_id`. Each localization carries
    /// the per-locale product-page metadata.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn fetch_localizations(
        &self,
        version_id: String,
    ) -> Result<Vec<AppStoreLocalizationInfo>, StackError> {
        let result = self.inner.fetch_localizations(version_id).await;
        self.flush_logs().await;
        result
    }

    /// Updates the version localization identified by `id`, sending only the
    /// `Some` attributes; `None` attributes are omitted entirely.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_localization(
        &self,
        id: String,
        description: Option<String>,
        keywords: Option<String>,
        promotional_text: Option<String>,
        support_url: Option<String>,
        marketing_url: Option<String>,
        whats_new: Option<String>,
    ) -> Result<(), StackError> {
        let result = self
            .inner
            .update_localization(
                id,
                description,
                keywords,
                promotional_text,
                support_url,
                marketing_url,
                whats_new,
            )
            .await;
        self.flush_logs().await;
        result
    }

    /// Lists the screenshot sets (with their screenshots) for the version
    /// localization identified by `localization_id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn fetch_screenshot_sets(
        &self,
        localization_id: String,
    ) -> Result<Vec<ScreenshotSetInfo>, StackError> {
        let result = self.inner.fetch_screenshot_sets(localization_id).await;
        self.flush_logs().await;
        result
    }

    /// Creates a new (empty) screenshot set of `display_type` in the version
    /// localization identified by `localization_id`, returning the created set.
    /// `display_type` is the raw ASC `screenshotDisplayType` value (e.g.
    /// `APP_IPHONE_67`), passed through verbatim.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn create_screenshot_set(
        &self,
        localization_id: String,
        display_type: String,
    ) -> Result<ScreenshotSetInfo, StackError> {
        let result = self
            .inner
            .create_screenshot_set(localization_id, display_type)
            .await;
        self.flush_logs().await;
        result
    }

    /// Uploads the image `file_data` (named `file_name`) into the screenshot set
    /// identified by `screenshot_set_id`, returning the committed screenshot.
    /// Drives the App Store Connect reserve/upload/commit sequence.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response (from any step),
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn upload_screenshot(
        &self,
        screenshot_set_id: String,
        file_name: String,
        file_data: Vec<u8>,
    ) -> Result<ScreenshotInfo, StackError> {
        let result = self
            .inner
            .upload_screenshot(screenshot_set_id, file_name, file_data)
            .await;
        self.flush_logs().await;
        result
    }

    /// Deletes the screenshot identified by `screenshot_id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn delete_screenshot(&self, screenshot_id: String) -> Result<(), StackError> {
        let result = self.inner.delete_screenshot(screenshot_id).await;
        self.flush_logs().await;
        result
    }

    /// Deletes the screenshot set identified by `screenshot_set_id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn delete_screenshot_set(&self, screenshot_set_id: String) -> Result<(), StackError> {
        let result = self.inner.delete_screenshot_set(screenshot_set_id).await;
        self.flush_logs().await;
        result
    }

    /// Fetches the single app review detail for `version_id` — the version's "App
    /// Review Information". Returns `Ok(None)` when no app review detail exists.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_app_review_detail(
        &self,
        version_id: String,
    ) -> Result<Option<AppReviewDetailInfo>, StackError> {
        let result = self.inner.fetch_app_review_detail(version_id).await;
        self.flush_logs().await;
        result
    }

    /// Updates the app review detail `detail_id`, replacing only the provided
    /// attributes, and returns the updated detail. Only the `Some` attributes are
    /// sent in the PATCH body; `None` attributes are omitted entirely.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_app_review_detail(
        &self,
        detail_id: String,
        contact_first_name: Option<String>,
        contact_last_name: Option<String>,
        contact_email: Option<String>,
        contact_phone: Option<String>,
        notes: Option<String>,
        demo_account_name: Option<String>,
        demo_account_password: Option<String>,
        is_demo_account_required: Option<bool>,
    ) -> Result<AppReviewDetailInfo, StackError> {
        let result = self
            .inner
            .update_app_review_detail(
                detail_id,
                contact_first_name,
                contact_last_name,
                contact_email,
                contact_phone,
                notes,
                demo_account_name,
                demo_account_password,
                is_demo_account_required,
            )
            .await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed Beta Groups (TestFlight) capability handle: a thin opaque wrapper
/// around the core `Arc<BetaGroups>`. Reached via [`FrbProvider::beta_groups`].
/// Mirrors the group reads (list groups, list testers, tester count) and writes
/// (create/update/delete a group, add/remove a tester, resend an invite).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbBetaGroups {
    inner: Arc<crate::service::capabilities::beta_groups::BetaGroups>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbBetaGroups {
    /// Lists the beta groups for `app_id`, up to `limit`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub async fn fetch_beta_groups(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<BetaGroupInfo>, StackError> {
        let result = self.inner.fetch_beta_groups(app_id, limit).await;
        self.flush_logs().await;
        result
    }

    /// Lists the beta testers belonging to `group_id`, up to `limit`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub async fn fetch_beta_testers(
        &self,
        group_id: String,
        limit: u32,
    ) -> Result<Vec<BetaTesterInfo>, StackError> {
        let result = self.inner.fetch_beta_testers(group_id, limit).await;
        self.flush_logs().await;
        result
    }

    /// Creates a beta group named `name` under `app_id`, returning the created
    /// group. `is_internal` selects an internal vs. external group;
    /// `public_link_enabled` toggles the TestFlight public link; and
    /// `has_access_to_all_builds` grants the group every build.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn create_beta_group(
        &self,
        app_id: String,
        name: String,
        is_internal: bool,
        public_link_enabled: bool,
        has_access_to_all_builds: bool,
    ) -> Result<BetaGroupInfo, StackError> {
        let result = self
            .inner
            .create_beta_group(
                app_id,
                name,
                is_internal,
                public_link_enabled,
                has_access_to_all_builds,
            )
            .await;
        self.flush_logs().await;
        result
    }

    /// Updates the beta group `group_id`, applying only the fields that are `Some`
    /// and leaving the rest untouched. `public_link_limit` caps the number of
    /// testers who can join via the public link.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn update_beta_group(
        &self,
        group_id: String,
        name: Option<String>,
        public_link_enabled: Option<bool>,
        public_link_limit: Option<i32>,
        feedback_enabled: Option<bool>,
    ) -> Result<BetaGroupInfo, StackError> {
        let result = self
            .inner
            .update_beta_group(
                group_id,
                name,
                public_link_enabled,
                public_link_limit,
                feedback_enabled,
            )
            .await;
        self.flush_logs().await;
        result
    }

    /// Deletes the beta group `group_id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn delete_beta_group(&self, group_id: String) -> Result<(), StackError> {
        let result = self.inner.delete_beta_group(group_id).await;
        self.flush_logs().await;
        result
    }

    /// Adds a beta tester to `group_id`, creating the tester from `email` and the
    /// optional `first_name`/`last_name`, and returns the created tester.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn add_beta_tester(
        &self,
        group_id: String,
        email: String,
        first_name: Option<String>,
        last_name: Option<String>,
    ) -> Result<BetaTesterInfo, StackError> {
        let result = self
            .inner
            .add_beta_tester(group_id, email, first_name, last_name)
            .await;
        self.flush_logs().await;
        result
    }

    /// Removes the beta tester `tester_id` from `group_id` (unlinks the tester
    /// from the group; the tester itself is not deleted).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn remove_beta_tester(
        &self,
        group_id: String,
        tester_id: String,
    ) -> Result<(), StackError> {
        let result = self.inner.remove_beta_tester(group_id, tester_id).await;
        self.flush_logs().await;
        result
    }

    /// Returns the number of beta testers belonging to `group_id`, read from App
    /// Store Connect's paging metadata without materializing the full list.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_tester_count(&self, group_id: String) -> Result<u32, StackError> {
        let result = self.inner.fetch_tester_count(group_id).await;
        self.flush_logs().await;
        result
    }

    /// Resends the TestFlight invite for the beta tester `tester_id` on `app_id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn resend_invite(&self, tester_id: String, app_id: String) -> Result<(), StackError> {
        let result = self.inner.resend_invite(tester_id, app_id).await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed App Metadata capability handle: a thin opaque wrapper around the
/// core `Arc<AppMetadata>`. Reached via [`FrbProvider::app_metadata`]. Mirrors the
/// App Store product-page metadata surface: app-info localization CRUD (name/
/// subtitle + privacy links/text), App Info read, category list, category / app /
/// age-rating updates, and icon-URL resolution.
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbAppMetadata {
    inner: Arc<crate::service::capabilities::app_metadata::AppMetadata>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbAppMetadata {
    /// Lists the app-info localizations for `app_info_id`. Each carries the
    /// per-locale product-page `name`/`subtitle` and the three privacy links/text.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_app_info_localizations(
        &self,
        app_info_id: String,
    ) -> Result<Vec<AppInfoLocalizationInfo>, StackError> {
        let result = self.inner.fetch_app_info_localizations(app_info_id).await;
        self.flush_logs().await;
        result
    }

    /// Updates the app-info localization `id`, returning the updated localization.
    /// `name` is always sent; `subtitle` is sent only when `Some`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn update_app_info_localization(
        &self,
        id: String,
        name: String,
        subtitle: Option<String>,
    ) -> Result<AppInfoLocalizationInfo, StackError> {
        let result = self
            .inner
            .update_app_info_localization(id, name, subtitle)
            .await;
        self.flush_logs().await;
        result
    }

    /// Updates the privacy attributes of the app-info localization `id`, replacing
    /// only the provided `privacy_policy_url`, `privacy_choices_url`, and/or
    /// `privacy_policy_text` attributes, and returns the updated localization.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn update_app_info_localization_privacy(
        &self,
        id: String,
        privacy_policy_url: Option<String>,
        privacy_choices_url: Option<String>,
        privacy_policy_text: Option<String>,
    ) -> Result<AppInfoLocalizationInfo, StackError> {
        let result = self
            .inner
            .update_app_info_localization_privacy(
                id,
                privacy_policy_url,
                privacy_choices_url,
                privacy_policy_text,
            )
            .await;
        self.flush_logs().await;
        result
    }

    /// Creates an app-info localization for `app_info_id` in `locale`, returning
    /// the created localization. `name` is always set; `subtitle` is set only when
    /// `Some`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn create_app_info_localization(
        &self,
        app_info_id: String,
        locale: String,
        name: String,
        subtitle: Option<String>,
    ) -> Result<AppInfoLocalizationInfo, StackError> {
        let result = self
            .inner
            .create_app_info_localization(app_info_id, locale, name, subtitle)
            .await;
        self.flush_logs().await;
        result
    }

    /// Deletes the app-info localization `id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn delete_app_info_localization(&self, id: String) -> Result<(), StackError> {
        let result = self.inner.delete_app_info_localization(id).await;
        self.flush_logs().await;
        result
    }

    /// Fetches the full App Info detail for `app_id`: the app-info ids,
    /// category/age-rating wiring, and per-locale localizations, merged with the
    /// owning app's `sku`/`primary_locale`/`content_rights_declaration`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_app_info(&self, app_id: String) -> Result<AppInfoDetails, StackError> {
        let result = self.inner.fetch_app_info(app_id).await;
        self.flush_logs().await;
        result
    }

    /// Lists the top-level App Store categories (iOS), each with the ids of its
    /// subcategories.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_app_categories(&self) -> Result<Vec<AppCategoryInfo>, StackError> {
        let result = self.inner.fetch_app_categories().await;
        self.flush_logs().await;
        result
    }

    /// Updates the category relationships of the app-info `app_info_id`. Each of
    /// `primary_category_id`, `subcategory_one_id`, `secondary_category_id`, and
    /// `secondary_subcategory_one_id` is wired only when `Some`; the others are
    /// omitted (not sent as `null`).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn update_app_info_category(
        &self,
        app_info_id: String,
        primary_category_id: Option<String>,
        subcategory_one_id: Option<String>,
        secondary_category_id: Option<String>,
        secondary_subcategory_one_id: Option<String>,
    ) -> Result<(), StackError> {
        let result = self
            .inner
            .update_app_info_category(
                app_info_id,
                primary_category_id,
                subcategory_one_id,
                secondary_category_id,
                secondary_subcategory_one_id,
            )
            .await;
        self.flush_logs().await;
        result
    }

    /// Updates the app `id`, sending `content_rights_declaration` and/or
    /// `primary_locale` only when `Some`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn update_app(
        &self,
        id: String,
        content_rights_declaration: Option<String>,
        primary_locale: Option<String>,
    ) -> Result<(), StackError> {
        let result = self
            .inner
            .update_app(id, content_rights_declaration, primary_locale)
            .await;
        self.flush_logs().await;
        result
    }

    /// Updates the age-rating declaration `id`, sending all 18 attributes (all
    /// required from the host).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_age_rating(
        &self,
        id: String,
        alcohol_tobacco: String,
        contests: String,
        gambling_simulated: String,
        guns_or_other_weapons: String,
        medical_information: String,
        profanity: String,
        sexual_content_graphic: String,
        sexual_content_or_nudity: String,
        horror_or_fear: String,
        mature_or_suggestive: String,
        violence_cartoon: String,
        violence_realistic: String,
        violence_graphic: String,
        is_advertising: bool,
        is_gambling: bool,
        is_unrestricted_web_access: bool,
        is_user_generated_content: bool,
        age_rating_override: String,
    ) -> Result<(), StackError> {
        let result = self
            .inner
            .update_age_rating(
                id,
                alcohol_tobacco,
                contests,
                gambling_simulated,
                guns_or_other_weapons,
                medical_information,
                profanity,
                sexual_content_graphic,
                sexual_content_or_nudity,
                horror_or_fear,
                mature_or_suggestive,
                violence_cartoon,
                violence_realistic,
                violence_graphic,
                is_advertising,
                is_gambling,
                is_unrestricted_web_access,
                is_user_generated_content,
                age_rating_override,
            )
            .await;
        self.flush_logs().await;
        result
    }

    /// Resolves the icon URL for `app_id` from its most recent build, or `None`
    /// when there is no build / no icon token.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_icon_url(&self, app_id: String) -> Result<Option<String>, StackError> {
        let result = self.inner.fetch_icon_url(app_id).await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed Beta App Localizations capability handle: a thin opaque wrapper
/// around the core `Arc<BetaAppLocalizations>`. Reached via
/// [`FrbProvider::beta_app_localizations`]. Mirrors the TestFlight app-level
/// per-locale "feedback email" + "test description" surface (list/create/update).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbBetaAppLocalizations {
    inner: Arc<crate::service::capabilities::beta_app_localizations::BetaAppLocalizations>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbBetaAppLocalizations {
    /// Lists the beta app localizations for `app_id`, up to `limit`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub async fn fetch_beta_app_localizations(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<BetaAppLocalizationInfo>, StackError> {
        let result = self.inner.fetch_beta_app_localizations(app_id, limit).await;
        self.flush_logs().await;
        result
    }

    /// Creates a beta app localization for `app_id` in `locale`, returning the
    /// created localization. `feedback_email` is the per-locale address testers'
    /// feedback is sent to, and `description` is the per-locale TestFlight test
    /// description shown to testers; both are optional.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn create_beta_app_localization(
        &self,
        app_id: String,
        locale: String,
        feedback_email: Option<String>,
        description: Option<String>,
    ) -> Result<BetaAppLocalizationInfo, StackError> {
        let result = self
            .inner
            .create_beta_app_localization(app_id, locale, feedback_email, description)
            .await;
        self.flush_logs().await;
        result
    }

    /// Updates the beta app localization `id`, replacing only the provided
    /// `feedback_email` and/or `description` attributes, and returns the updated
    /// localization.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn update_beta_app_localization(
        &self,
        id: String,
        feedback_email: Option<String>,
        description: Option<String>,
    ) -> Result<BetaAppLocalizationInfo, StackError> {
        let result = self
            .inner
            .update_beta_app_localization(id, feedback_email, description)
            .await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed Beta Build Localizations capability handle: a thin opaque wrapper
/// around the core `Arc<BetaBuildLocalizations>`. Reached via
/// [`FrbProvider::beta_build_localizations`]. Mirrors the TestFlight per-locale
/// "What to Test" surface (list/create/update).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbBetaBuildLocalizations {
    inner: Arc<crate::service::capabilities::beta_build_localizations::BetaBuildLocalizations>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbBetaBuildLocalizations {
    /// Lists the beta build localizations for `build_id`, up to `limit`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub async fn fetch_beta_build_localizations(
        &self,
        build_id: String,
        limit: u32,
    ) -> Result<Vec<BetaBuildLocalizationInfo>, StackError> {
        let result = self
            .inner
            .fetch_beta_build_localizations(build_id, limit)
            .await;
        self.flush_logs().await;
        result
    }

    /// Creates a beta build localization for `build_id` in `locale`, returning the
    /// created localization. `whats_new` is the per-locale "What to Test" text
    /// shown to testers.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn create_beta_build_localization(
        &self,
        build_id: String,
        locale: String,
        whats_new: String,
    ) -> Result<BetaBuildLocalizationInfo, StackError> {
        let result = self
            .inner
            .create_beta_build_localization(build_id, locale, whats_new)
            .await;
        self.flush_logs().await;
        result
    }

    /// Updates the beta build localization `id`, replacing its `whats_new` testing
    /// notes, and returns the updated localization.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn update_beta_build_localization(
        &self,
        id: String,
        whats_new: String,
    ) -> Result<BetaBuildLocalizationInfo, StackError> {
        let result = self
            .inner
            .update_beta_build_localization(id, whats_new)
            .await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed Beta App Review Detail capability handle: a thin opaque wrapper
/// around the core `Arc<BetaAppReviewDetail>`. Reached via
/// [`FrbProvider::beta_app_review_detail`]. Mirrors the TestFlight "Test
/// Information" surface (fetch the app's single detail, update the contact /
/// demo-account / notes attributes).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbBetaAppReviewDetail {
    inner: Arc<crate::service::capabilities::beta_app_review_detail::BetaAppReviewDetail>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbBetaAppReviewDetail {
    /// Fetches the single beta app review detail for `app_id` — the TestFlight
    /// "Test Information" containing the beta review contact and optional demo
    /// account credentials.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_beta_app_review_detail(
        &self,
        app_id: String,
    ) -> Result<BetaAppReviewDetailInfo, StackError> {
        let result = self.inner.fetch_beta_app_review_detail(app_id).await;
        self.flush_logs().await;
        result
    }

    /// Updates the beta app review detail `detail_id`, replacing only the provided
    /// attributes, and returns the updated detail. Every attribute is optional:
    /// `contact_*` set the beta review contact, `demo_account_*` set the demo
    /// account credentials, `is_demo_account_required` toggles whether a demo
    /// account is needed, and `notes` are the reviewer notes.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_beta_app_review_detail(
        &self,
        detail_id: String,
        contact_first_name: Option<String>,
        contact_last_name: Option<String>,
        contact_email: Option<String>,
        contact_phone: Option<String>,
        demo_account_name: Option<String>,
        demo_account_password: Option<String>,
        is_demo_account_required: Option<bool>,
        notes: Option<String>,
    ) -> Result<BetaAppReviewDetailInfo, StackError> {
        let result = self
            .inner
            .update_beta_app_review_detail(
                detail_id,
                contact_first_name,
                contact_last_name,
                contact_email,
                contact_phone,
                demo_account_name,
                demo_account_password,
                is_demo_account_required,
                notes,
            )
            .await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed Accessibility Declarations capability handle: a thin opaque wrapper
/// around the core `Arc<AccessibilityDeclarations>`. Reached via
/// [`FrbProvider::accessibility_declarations`]. Mirrors the per-device-family
/// accessibility declaration surface (list, create, update features/publish,
/// delete).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbAccessibilityDeclarations {
    inner: Arc<crate::service::capabilities::accessibility_declarations::AccessibilityDeclarations>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbAccessibilityDeclarations {
    /// Lists the accessibility declarations for `app_id`, up to `limit` per page,
    /// following pagination until exhausted.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_accessibility_declarations(
        &self,
        app_id: String,
        limit: i64,
    ) -> Result<Vec<AccessibilityDeclarationInfo>, StackError> {
        let result = self
            .inner
            .fetch_accessibility_declarations(app_id, limit)
            .await;
        self.flush_logs().await;
        result
    }

    /// Creates an accessibility declaration for `app_id` targeting `device_family`
    /// (an App Store Connect device-family value such as `IPHONE`, `IPAD`,
    /// `APPLE_TV`, `APPLE_WATCH`, `MAC`, or `VISION`), returning the created
    /// declaration. The core forwards `device_family` verbatim; App Store Connect
    /// rejects unknown values with an HTTP error.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn create_accessibility_declaration(
        &self,
        app_id: String,
        device_family: String,
    ) -> Result<AccessibilityDeclarationInfo, StackError> {
        let result = self
            .inner
            .create_accessibility_declaration(app_id, device_family)
            .await;
        self.flush_logs().await;
        result
    }

    /// Updates the accessibility declaration `id`, setting all nine supported
    /// feature flags and, when `publish` is `true`, publishing the declaration (the
    /// `publish` attribute is omitted entirely when `publish` is `false`). Returns
    /// the updated declaration.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_accessibility_declaration(
        &self,
        id: String,
        publish: bool,
        supports_audio_descriptions: bool,
        supports_captions: bool,
        supports_dark_interface: bool,
        supports_differentiate_without_color: bool,
        supports_larger_text: bool,
        supports_reduced_motion: bool,
        supports_sufficient_contrast: bool,
        supports_voice_control: bool,
        supports_voiceover: bool,
    ) -> Result<AccessibilityDeclarationInfo, StackError> {
        let result = self
            .inner
            .update_accessibility_declaration(
                id,
                publish,
                supports_audio_descriptions,
                supports_captions,
                supports_dark_interface,
                supports_differentiate_without_color,
                supports_larger_text,
                supports_reduced_motion,
                supports_sufficient_contrast,
                supports_voice_control,
                supports_voiceover,
            )
            .await;
        self.flush_logs().await;
        result
    }

    /// Deletes the accessibility declaration `id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn delete_accessibility_declaration(&self, id: String) -> Result<(), StackError> {
        let result = self.inner.delete_accessibility_declaration(id).await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed Users capability handle: a thin opaque wrapper around the core
/// `Arc<Users>`. Reached via [`FrbProvider::users`]. Mirrors the account
/// team-member surface: the lightweight team-member list, the unified active +
/// pending user list, inviting a user, and deleting a user / cancelling an
/// invitation.
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbUsers {
    inner: Arc<crate::service::capabilities::users::Users>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbUsers {
    /// Lists the team members of the connected account — the lightweight
    /// projection of the active `users` resources (no pending invitations),
    /// carrying only `first_name`/`last_name`/`username` and the raw ASC `roles`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_team_members(&self) -> Result<Vec<TeamMemberInfo>, StackError> {
        let result = self.inner.fetch_team_members().await;
        self.flush_logs().await;
        result
    }

    /// Lists every user of the connected account: the active members (`users`)
    /// followed by the outstanding invitations (`userInvitations`), unified into
    /// one list and discriminated by `is_pending`. For active members `email` is
    /// taken from the `username` attribute; pending invitations carry their own
    /// `email` and `expiration_date`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_users(&self) -> Result<Vec<UserInfo>, StackError> {
        let result = self.inner.fetch_users().await;
        self.flush_logs().await;
        result
    }

    /// Invites a new user to the connected account, granting the raw ASC `roles`
    /// (e.g. `"ADMIN"`, `"DEVELOPER"`, `"APP_MANAGER"`), passed through verbatim.
    /// `all_apps_visible` and `provisioning_allowed` set the corresponding
    /// invitation flags.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn invite_user(
        &self,
        email: String,
        first_name: String,
        last_name: String,
        roles: Vec<String>,
        all_apps_visible: bool,
        provisioning_allowed: bool,
    ) -> Result<(), StackError> {
        let result = self
            .inner
            .invite_user(
                email,
                first_name,
                last_name,
                roles,
                all_apps_visible,
                provisioning_allowed,
            )
            .await;
        self.flush_logs().await;
        result
    }

    /// Deletes the user `id`. When `is_pending` is `true` the id is an outstanding
    /// `userInvitations` resource and the invitation is cancelled; otherwise the id
    /// is an active `users` resource and the member is removed.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn delete_user(&self, id: String, is_pending: bool) -> Result<(), StackError> {
        let result = self.inner.delete_user(id, is_pending).await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed Devices capability handle: a thin opaque wrapper around the core
/// `Arc<Devices>`. Reached via [`FrbProvider::devices`]. Mirrors the registered
/// device surface (list, register, rename/disable).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbDevices {
    inner: Arc<crate::service::capabilities::devices::Devices>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbDevices {
    /// Lists every registered device of the connected account, sorted by name,
    /// following pagination until exhausted.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_devices(&self) -> Result<Vec<DeviceInfo>, StackError> {
        let result = self.inner.fetch_devices().await;
        self.flush_logs().await;
        result
    }

    /// Registers a new device with `name`, ASC `platform` (a raw `BundleIdPlatform`
    /// value such as `IOS`, `MAC_OS`, or `UNIVERSAL`, forwarded verbatim — App
    /// Store Connect rejects unknown values with an HTTP error), and `udid`,
    /// returning the created device.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn create_device(
        &self,
        name: String,
        platform: String,
        udid: String,
    ) -> Result<DeviceInfo, StackError> {
        let result = self.inner.create_device(name, platform, udid).await;
        self.flush_logs().await;
        result
    }

    /// Updates the device `id`, sending only the attributes that are `Some`: `name`
    /// renames the device, and `status` (`"DISABLED"` to remove it from the
    /// account, `"ENABLED"` to re-enable it) changes its status. Attributes left
    /// `None` are omitted from the request entirely.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn update_device(
        &self,
        id: String,
        name: Option<String>,
        status: Option<String>,
    ) -> Result<(), StackError> {
        let result = self.inner.update_device(id, name, status).await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed BundleIds capability handle: a thin opaque wrapper around the core
/// `Arc<BundleIds>`. Reached via [`FrbProvider::bundle_ids`]. Mirrors the bundle
/// ID reads/writes (list, create, rename, delete) plus the per-bundle capability
/// sub-collection (list, enable, disable).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbBundleIds {
    inner: Arc<crate::service::capabilities::bundle_ids::BundleIds>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbBundleIds {
    /// Lists every bundle ID of the connected account, sorted by name, following
    /// pagination until exhausted.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_bundle_ids(&self) -> Result<Vec<BundleIdInfo>, StackError> {
        let result = self.inner.fetch_bundle_ids().await;
        self.flush_logs().await;
        result
    }

    /// Registers a new bundle ID with `identifier`, `name`, and ASC `platform` (a
    /// raw `BundleIdPlatform` value such as `IOS`, `MAC_OS`, or `UNIVERSAL`,
    /// forwarded verbatim — App Store Connect rejects unknown values with an HTTP
    /// error), returning the created bundle ID.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn create_bundle_id(
        &self,
        identifier: String,
        name: String,
        platform: String,
    ) -> Result<BundleIdInfo, StackError> {
        let result = self
            .inner
            .create_bundle_id(identifier, name, platform)
            .await;
        self.flush_logs().await;
        result
    }

    /// Renames the bundle ID `id`. Only the `name` is mutable; the identifier and
    /// platform are fixed at creation.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn update_bundle_id(&self, id: String, name: String) -> Result<(), StackError> {
        let result = self.inner.update_bundle_id(id, name).await;
        self.flush_logs().await;
        result
    }

    /// Deletes the bundle ID `id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn delete_bundle_id(&self, id: String) -> Result<(), StackError> {
        let result = self.inner.delete_bundle_id(id).await;
        self.flush_logs().await;
        result
    }

    /// Lists the capabilities enabled on `bundle_id`, following pagination until
    /// exhausted. Entries whose `capabilityType` is missing or empty are skipped.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_bundle_id_capabilities(
        &self,
        bundle_id: String,
    ) -> Result<Vec<BundleIdCapabilityInfo>, StackError> {
        let result = self.inner.fetch_bundle_id_capabilities(bundle_id).await;
        self.flush_logs().await;
        result
    }

    /// Enables `capability_type` (a raw ASC `capabilityType` string, forwarded
    /// verbatim) on `bundle_id`, returning the created capability.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn enable_capability(
        &self,
        bundle_id: String,
        capability_type: String,
    ) -> Result<BundleIdCapabilityInfo, StackError> {
        let result = self
            .inner
            .enable_capability(bundle_id, capability_type)
            .await;
        self.flush_logs().await;
        result
    }

    /// Disables the capability `capability_id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn disable_capability(&self, capability_id: String) -> Result<(), StackError> {
        let result = self.inner.disable_capability(capability_id).await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed Certificates capability handle: a thin opaque wrapper around the
/// core `Arc<Certificates>`. Reached via [`FrbProvider::certificates`]. Mirrors
/// the signing-certificate reads (list, fetch content) and writes (create from a
/// CSR, revoke).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbCertificates {
    inner: Arc<crate::service::capabilities::certificates::Certificates>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbCertificates {
    /// Lists every certificate of the connected account, sorted by display name,
    /// following pagination until exhausted. The list does not include certificate
    /// content, so every entry's `certificate_content` is `None`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_certificates(&self) -> Result<Vec<CertificateInfo>, StackError> {
        let result = self.inner.fetch_certificates().await;
        self.flush_logs().await;
        result
    }

    /// Fetches the base64-encoded `certificateContent` of the certificate `id`,
    /// returning `None` when App Store Connect omits the attribute.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_certificate_content(
        &self,
        id: String,
    ) -> Result<Option<String>, StackError> {
        let result = self.inner.fetch_certificate_content(id).await;
        self.flush_logs().await;
        result
    }

    /// Creates a certificate from `csr_content` (a base64/PEM CSR) of
    /// `certificate_type` (a raw ASC `CertificateType` value, forwarded verbatim —
    /// App Store Connect rejects unknown values with an HTTP error). When
    /// `pass_type_id` is `Some` and non-empty it is attached as the `passTypeId`
    /// relationship; otherwise when `merchant_id` is `Some` and non-empty it is
    /// attached as the `merchantId` relationship; otherwise no relationship is
    /// sent. The returned certificate includes its `certificate_content`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn create_certificate(
        &self,
        csr_content: String,
        certificate_type: String,
        pass_type_id: Option<String>,
        merchant_id: Option<String>,
    ) -> Result<CertificateInfo, StackError> {
        let result = self
            .inner
            .create_certificate(csr_content, certificate_type, pass_type_id, merchant_id)
            .await;
        self.flush_logs().await;
        result
    }

    /// Revokes (deletes) the certificate `id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn revoke_certificate(&self, id: String) -> Result<(), StackError> {
        let result = self.inner.revoke_certificate(id).await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed Profiles capability handle: a thin opaque wrapper around the core
/// `Arc<Profiles>`. Reached via [`FrbProvider::profiles`]. Mirrors the
/// provisioning-profile reads (list with resolved bundle ID, fetch content) and
/// writes (create from a bundle ID + certificates + optional devices, delete).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbProfiles {
    inner: Arc<crate::service::capabilities::profiles::Profiles>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbProfiles {
    /// Lists every provisioning profile of the connected account, sorted by name,
    /// following pagination until exhausted. Each profile's `bundle_id` is resolved
    /// to the referenced bundle ID's `identifier` string via the response's
    /// `included[]` bundleIds (or `None` when the relationship is missing or the
    /// bundle ID is absent from `included[]`). The list does not include profile
    /// content, so every entry's `profile_content` is `None`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_profiles(&self) -> Result<Vec<ProvisioningProfileInfo>, StackError> {
        let result = self.inner.fetch_profiles().await;
        self.flush_logs().await;
        result
    }

    /// Creates a provisioning profile named `name` of `profile_type` (a raw ASC
    /// `ProfileType` value such as `IOS_APP_DEVELOPMENT`, `IOS_APP_STORE`, or
    /// `MAC_APP_STORE`, forwarded verbatim — App Store Connect rejects unknown
    /// values with an HTTP error), related to the bundle ID `bundle_id_id` and the
    /// signing certificates `certificate_ids`. When `device_ids` is non-empty the
    /// `devices` relationship is attached; when empty it is omitted entirely (App
    /// Store Connect rejects an empty `devices` array for App Store profiles). The
    /// `certificates` relationship is always sent, even when `certificate_ids` is
    /// empty. The returned profile includes its `profile_content`; its `bundle_id`
    /// is `None` (not resolved on create).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn create_profile(
        &self,
        name: String,
        profile_type: String,
        bundle_id_id: String,
        certificate_ids: Vec<String>,
        device_ids: Vec<String>,
    ) -> Result<ProvisioningProfileInfo, StackError> {
        let result = self
            .inner
            .create_profile(
                name,
                profile_type,
                bundle_id_id,
                certificate_ids,
                device_ids,
            )
            .await;
        self.flush_logs().await;
        result
    }

    /// Deletes the profile `id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn delete_profile(&self, id: String) -> Result<(), StackError> {
        let result = self.inner.delete_profile(id).await;
        self.flush_logs().await;
        result
    }

    /// Fetches the base64-encoded `profileContent` of the profile `id`, returning
    /// `None` when App Store Connect omits the attribute.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_profile_content(&self, id: String) -> Result<Option<String>, StackError> {
        let result = self.inner.fetch_profile_content(id).await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed Analytics (App Store Connect Analytics Reports) capability handle:
/// a thin opaque wrapper around the core `Arc<Analytics>`. Reached via
/// [`FrbProvider::analytics`]. Mirrors the M0 reads (navigate report requests →
/// reports → instances → segments, each paginated), the M1 write (create a report
/// request), and the L2 download (fetch + gunzip + parse a segment).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbAnalytics {
    inner: Arc<crate::service::capabilities::analytics::Analytics>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbAnalytics {
    /// Creates an analytics report request for `app_id` with `access_type` (the
    /// raw ASC value — `ONGOING` / `ONE_TIME_SNAPSHOT` — passed through verbatim),
    /// returning the created request.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn create_analytics_report_request(
        &self,
        app_id: String,
        access_type: String,
    ) -> Result<AnalyticsReportRequest, StackError> {
        let result = self
            .inner
            .create_analytics_report_request(app_id, access_type)
            .await;
        self.flush_logs().await;
        result
    }

    /// Fetches a single page of the analytics report requests for `app_id`,
    /// optionally filtered by `filter_access_type`. `page_token` is `None` for the
    /// first page; otherwise pass back a previous call's `next_token` verbatim.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_analytics_report_requests_page(
        &self,
        app_id: String,
        filter_access_type: Option<String>,
        limit: u32,
        page_token: Option<String>,
    ) -> Result<AnalyticsReportRequestsPage, StackError> {
        let result = self
            .inner
            .fetch_analytics_report_requests_page(app_id, filter_access_type, limit, page_token)
            .await;
        self.flush_logs().await;
        result
    }

    /// Fetches a single page of the reports under the report request `request_id`,
    /// optionally filtered by `filter_category`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_analytics_reports_page(
        &self,
        request_id: String,
        filter_category: Option<String>,
        limit: u32,
        page_token: Option<String>,
    ) -> Result<AnalyticsReportsPage, StackError> {
        let result = self
            .inner
            .fetch_analytics_reports_page(request_id, filter_category, limit, page_token)
            .await;
        self.flush_logs().await;
        result
    }

    /// Fetches a single page of the instances of the report `report_id`,
    /// optionally filtered by `filter_granularity`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_analytics_report_instances_page(
        &self,
        report_id: String,
        filter_granularity: Option<String>,
        limit: u32,
        page_token: Option<String>,
    ) -> Result<AnalyticsReportInstancesPage, StackError> {
        let result = self
            .inner
            .fetch_analytics_report_instances_page(report_id, filter_granularity, limit, page_token)
            .await;
        self.flush_logs().await;
        result
    }

    /// Fetches a single page of the segments of the report instance `instance_id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub async fn fetch_analytics_report_segments_page(
        &self,
        instance_id: String,
        limit: u32,
        page_token: Option<String>,
    ) -> Result<AnalyticsReportSegmentsPage, StackError> {
        let result = self
            .inner
            .fetch_analytics_report_segments_page(instance_id, limit, page_token)
            .await;
        self.flush_logs().await;
        result
    }

    /// Downloads the analytics segment at the pre-signed `url` (no bearer auth),
    /// gunzips it, and parses the tab-delimited payload into generic headers +
    /// rows. Transfers advertising, or growing past, `max_bytes` are refused so
    /// the host can download such large segments via the URL directly.
    ///
    /// # Errors
    /// [`StackError::Unsupported`] when the segment exceeds `max_bytes`,
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// when the gzip payload cannot be inflated or is not valid UTF-8, or
    /// [`StackError::Network`] on transport failure.
    pub async fn download_analytics_segment(
        &self,
        url: String,
        max_bytes: u64,
    ) -> Result<AnalyticsReportData, StackError> {
        let result = self.inner.download_analytics_segment(url, max_bytes).await;
        self.flush_logs().await;
        result
    }

    /// Drains any buffered debug lines to the Dart logger. No-op when no logger
    /// was supplied.
    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed Stores category facet: a thin opaque wrapper around the core
/// `Arc<Stores>`. Reached via [`FrbProvider::stores`]; every method mirrors
/// [`crate::service::capabilities::stores::Stores`] and returns the same shared
/// records (FRB mirrors them into Dart classes).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbStores {
    inner: Arc<crate::service::capabilities::stores::Stores>,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbStores {
    /// Which store the account is on.
    #[flutter_rust_bridge::frb(sync)]
    pub fn provider(&self) -> StoreProvider {
        self.inner.provider()
    }

    /// What this store supports in the Stores category.
    #[flutter_rust_bridge::frb(sync)]
    pub fn capabilities(&self) -> Vec<StoreCapability> {
        self.inner.capabilities()
    }

    /// The account id stamped into every record.
    #[flutter_rust_bridge::frb(sync)]
    pub fn account_id(&self) -> String {
        self.inner.account_id()
    }

    /// Every app visible to the account.
    ///
    /// # Errors
    /// As the core `Stores::apps`.
    pub async fn apps(&self) -> Result<Vec<StoreApp>, StackError> {
        let result = self.inner.apps().await;
        self.flush_logs().await;
        result
    }

    /// The releases of one app.
    ///
    /// # Errors
    /// As the core `Stores::releases`.
    pub async fn releases(&self, app_external_id: String) -> Result<Vec<StoreRelease>, StackError> {
        let result = self.inner.releases(app_external_id).await;
        self.flush_logs().await;
        result
    }

    /// The builds of one app.
    ///
    /// # Errors
    /// As the core `Stores::builds`.
    pub async fn builds(&self, app_external_id: String) -> Result<Vec<StoreBuild>, StackError> {
        let result = self.inner.builds(app_external_id).await;
        self.flush_logs().await;
        result
    }

    /// The users of the account; `developer_id` is the Google Play developer
    /// account id (required there, ignored by App Store Connect).
    ///
    /// # Errors
    /// As the core `Stores::team`.
    pub async fn team(&self, developer_id: Option<String>) -> Result<Vec<TeamMember>, StackError> {
        let result = self.inner.team(developer_id).await;
        self.flush_logs().await;
        result
    }

    /// The tester groups of one app.
    ///
    /// # Errors
    /// As the core `Stores::tester_groups`.
    pub async fn tester_groups(
        &self,
        app_external_id: String,
    ) -> Result<Vec<TesterGroup>, StackError> {
        let result = self.inner.tester_groups(app_external_id).await;
        self.flush_logs().await;
        result
    }

    /// The releases and the tester groups of one app in one call (Google
    /// Play: one tracks read, one edit instead of two).
    ///
    /// # Errors
    /// As the core `Stores::releases_and_tester_groups`.
    pub async fn releases_and_tester_groups(
        &self,
        app_external_id: String,
    ) -> Result<StoreReleasesAndTesterGroups, StackError> {
        let result = self.inner.releases_and_tester_groups(app_external_id).await;
        self.flush_logs().await;
        result
    }

    /// The listings of one app (for App Store Connect, of
    /// `release_external_id`, else of one version per platform: the newest
    /// live one, else the newest).
    ///
    /// # Errors
    /// As the core `Stores::listings`.
    pub async fn listings(
        &self,
        app_external_id: String,
        release_external_id: Option<String>,
    ) -> Result<Vec<StoreListing>, StackError> {
        let result = self
            .inner
            .listings(app_external_id, release_external_id)
            .await;
        self.flush_logs().await;
        result
    }

    async fn flush_logs(&self) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
    }
}

/// FRB-exposed sync-service handle. Mirrors the core
/// [`crate::service::sync::SyncService`]; unlike the UniFFI version it takes the
/// Dart blob persistence callback at [`Self::sync_apps`] time rather than up
/// front (FRB Dart callbacks are async).
#[flutter_rust_bridge::frb(opaque)]
pub struct FrbSyncService {
    provider: Arc<Provider>,
    account_id: String,
    log_buffer: Option<Arc<LogBuffer>>,
}

impl FrbSyncService {
    /// Fetches every visible app and persists each as an AppModel-compatible base
    /// blob through the Dart `persist` callback, then returns the fetched apps.
    ///
    /// This reuses the real core [`SyncService::sync_apps`] so the persisted blob
    /// JSON is byte-for-byte the iOS-facing camelCase contract
    /// (`{id,name,bundleId,platform,accountId}`, keyed by the bare app id). The
    /// core writes each blob into a buffering [`BlobStore`]; once the async core
    /// sync completes, the buffered `(typeName, id, json)` saves are handed to
    /// `persist` in order. `persist` is the Dart async equivalent of
    /// [`BlobStore::save`].
    ///
    /// # Errors
    /// Propagates whatever [`SyncService::sync_apps`] returns
    /// (HTTP/Decode/Network), or [`StackError::Decode`] if an app fails to
    /// serialize.
    pub async fn sync_apps(
        &self,
        persist: impl Fn(String, String, String) -> DartFnFuture<()> + Send + Sync + 'static,
    ) -> Result<Vec<AppInfo>, StackError> {
        let store = Arc::new(BufferingBlobStore::default());
        let core: Arc<dyn BlobStore> = store.clone();
        let svc = SyncService::new(self.provider.clone(), core, self.account_id.clone());

        let result = svc.sync_apps().await;
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
        let apps = result?;

        for (type_name, id, json) in store.take() {
            persist(type_name, id, json).await;
        }
        Ok(apps)
    }

    /// Mirror of the core `SyncService::sync_store_apps`: syncs the shared
    /// `stores.app` records. FRB cannot call Dart from the core's sync
    /// `BlobStore`, so the Dart host passes `existing` (the JSON of every
    /// `stores.app` blob it holds, any account; the core prunes only this
    /// account's, and only blobs that are well-formed records of the synced
    /// type: anything else in `existing` is ignored), and the core's saves
    /// and stale deletes are replayed, in order, to `persist(typeName, id,
    /// json)` and `remove(typeName, id)` once the core sync finishes, also
    /// when it fails part-way.
    ///
    /// The replay runs after the core's per-(type, account, scope) lock is
    /// released, so the Dart host must not run two syncs of the same type and
    /// scope at once (or must apply their replays one after the other).
    ///
    /// # Errors
    /// As the core `SyncService::sync_store_apps`.
    pub async fn sync_store_apps(
        &self,
        existing: Vec<String>,
        persist: impl Fn(String, String, String) -> DartFnFuture<()> + Send + Sync + 'static,
        remove: impl Fn(String, String) -> DartFnFuture<()> + Send + Sync + 'static,
    ) -> Result<Vec<StoreApp>, StackError> {
        let (svc, store) = self.replay_service(existing);
        let result = svc.sync_store_apps().await;
        self.finish_replay(&store, &persist, &remove).await;
        result
    }

    /// Mirror of the core `SyncService::sync_store_releases` (see
    /// [`Self::sync_store_apps`] for `existing`, `persist` and `remove`).
    ///
    /// # Errors
    /// As the core `SyncService::sync_store_releases`.
    pub async fn sync_store_releases(
        &self,
        app_external_ids: Vec<String>,
        existing: Vec<String>,
        persist: impl Fn(String, String, String) -> DartFnFuture<()> + Send + Sync + 'static,
        remove: impl Fn(String, String) -> DartFnFuture<()> + Send + Sync + 'static,
    ) -> Result<Vec<StoreRelease>, StackError> {
        let (svc, store) = self.replay_service(existing);
        let result = svc.sync_store_releases(app_external_ids).await;
        self.finish_replay(&store, &persist, &remove).await;
        result
    }

    /// Mirror of the core `SyncService::sync_store_builds` (see
    /// [`Self::sync_store_apps`] for `existing`, `persist` and `remove`).
    ///
    /// # Errors
    /// As the core `SyncService::sync_store_builds`.
    pub async fn sync_store_builds(
        &self,
        app_external_ids: Vec<String>,
        existing: Vec<String>,
        persist: impl Fn(String, String, String) -> DartFnFuture<()> + Send + Sync + 'static,
        remove: impl Fn(String, String) -> DartFnFuture<()> + Send + Sync + 'static,
    ) -> Result<Vec<StoreBuild>, StackError> {
        let (svc, store) = self.replay_service(existing);
        let result = svc.sync_store_builds(app_external_ids).await;
        self.finish_replay(&store, &persist, &remove).await;
        result
    }

    /// Mirror of the core `SyncService::sync_store_tester_groups` (see
    /// [`Self::sync_store_apps`] for `existing`, `persist` and `remove`).
    ///
    /// # Errors
    /// As the core `SyncService::sync_store_tester_groups`.
    pub async fn sync_store_tester_groups(
        &self,
        app_external_ids: Vec<String>,
        existing: Vec<String>,
        persist: impl Fn(String, String, String) -> DartFnFuture<()> + Send + Sync + 'static,
        remove: impl Fn(String, String) -> DartFnFuture<()> + Send + Sync + 'static,
    ) -> Result<Vec<TesterGroup>, StackError> {
        let (svc, store) = self.replay_service(existing);
        let result = svc.sync_store_tester_groups(app_external_ids).await;
        self.finish_replay(&store, &persist, &remove).await;
        result
    }

    /// Mirror of the core
    /// `SyncService::sync_store_releases_and_tester_groups` (see
    /// [`Self::sync_store_apps`] for `persist` and `remove`). `existing` holds
    /// the `stores.release` AND `stores.tester_group` blobs the host has (any
    /// account, mixed); each type's pruning only considers the blobs that are
    /// records of that type.
    ///
    /// # Errors
    /// As the core `SyncService::sync_store_releases_and_tester_groups`.
    pub async fn sync_store_releases_and_tester_groups(
        &self,
        app_external_ids: Vec<String>,
        existing: Vec<String>,
        persist: impl Fn(String, String, String) -> DartFnFuture<()> + Send + Sync + 'static,
        remove: impl Fn(String, String) -> DartFnFuture<()> + Send + Sync + 'static,
    ) -> Result<StoreReleasesAndTesterGroups, StackError> {
        let (svc, store) = self.replay_service(existing);
        let result = svc
            .sync_store_releases_and_tester_groups(app_external_ids)
            .await;
        self.finish_replay(&store, &persist, &remove).await;
        result
    }

    /// Mirror of the core `SyncService::sync_store_listings` (see
    /// [`Self::sync_store_apps`] for `existing`, `persist` and `remove`).
    ///
    /// # Errors
    /// As the core `SyncService::sync_store_listings`.
    pub async fn sync_store_listings(
        &self,
        app_external_ids: Vec<String>,
        existing: Vec<String>,
        persist: impl Fn(String, String, String) -> DartFnFuture<()> + Send + Sync + 'static,
        remove: impl Fn(String, String) -> DartFnFuture<()> + Send + Sync + 'static,
    ) -> Result<Vec<StoreListing>, StackError> {
        let (svc, store) = self.replay_service(existing);
        let result = svc.sync_store_listings(app_external_ids).await;
        self.finish_replay(&store, &persist, &remove).await;
        result
    }

    /// Mirror of the core `SyncService::sync_store_team` (see
    /// [`Self::sync_store_apps`] for `existing`, `persist` and `remove`).
    ///
    /// # Errors
    /// As the core `SyncService::sync_store_team`.
    pub async fn sync_store_team(
        &self,
        developer_id: Option<String>,
        existing: Vec<String>,
        persist: impl Fn(String, String, String) -> DartFnFuture<()> + Send + Sync + 'static,
        remove: impl Fn(String, String) -> DartFnFuture<()> + Send + Sync + 'static,
    ) -> Result<Vec<TeamMember>, StackError> {
        let (svc, store) = self.replay_service(existing);
        let result = svc.sync_store_team(developer_id).await;
        self.finish_replay(&store, &persist, &remove).await;
        result
    }

    /// A core sync service over a [`ReplayBlobStore`] seeded with `existing`.
    fn replay_service(&self, existing: Vec<String>) -> (Arc<SyncService>, Arc<ReplayBlobStore>) {
        let store = Arc::new(ReplayBlobStore::new(existing));
        let core: Arc<dyn BlobStore> = store.clone();
        let svc = SyncService::new(self.provider.clone(), core, self.account_id.clone());
        (svc, store)
    }

    /// Flushes the debug log, then replays the recorded writes to Dart.
    async fn finish_replay(
        &self,
        store: &ReplayBlobStore,
        persist: &(dyn Fn(String, String, String) -> DartFnFuture<()> + Send + Sync),
        remove: &(dyn Fn(String, String) -> DartFnFuture<()> + Send + Sync),
    ) {
        if let Some(buffer) = &self.log_buffer {
            buffer.flush().await;
        }
        for op in store.take() {
            match op {
                BlobOp::Save(type_name, id, json) => persist(type_name, id, json).await,
                BlobOp::Delete(type_name, id) => remove(type_name, id).await,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Port adapters (Dart data/callbacks -> core sync traits). FRB-only.
// ---------------------------------------------------------------------------

/// In-memory [`CredentialStore`] over the resolved secrets the Dart host passed
/// to [`connect`]. Read-only for the connect path: `set_secret`/`delete` are
/// no-ops because `connect` only reads (the host owns its own storage).
///
/// `#[frb(ignore)]`: an internal port adapter, never crosses the boundary.
#[flutter_rust_bridge::frb(ignore)]
struct MapCredentialStore {
    account_id: String,
    secrets: std::collections::HashMap<String, String>,
}

impl MapCredentialStore {
    fn new(account_id: &str, credentials: Vec<FrbCredential>) -> Self {
        Self {
            account_id: account_id.to_string(),
            secrets: credentials.into_iter().map(|c| (c.key, c.value)).collect(),
        }
    }
}

impl CredentialStore for MapCredentialStore {
    fn secret(&self, account_id: String, key: String) -> Option<String> {
        if account_id == self.account_id {
            self.secrets.get(&key).cloned()
        } else {
            None
        }
    }

    fn set_secret(&self, _account_id: String, _key: String, _value: String) {}

    fn delete(&self, _account_id: String) {}
}

/// Buffers the formatted debug lines the core's (sync) [`DebugLogger`] emits, so
/// they can be flushed to the async Dart closure between calls without blocking
/// the sync `log`. Fire-and-forget by contract, so cross-call order is preserved
/// by flushing after each async provider/reviews call.
///
/// `#[frb(ignore)]`: an internal port adapter, never crosses the boundary.
#[flutter_rust_bridge::frb(ignore)]
struct LogBuffer {
    pending: Mutex<Vec<String>>,
    sink: Box<dyn Fn(String) -> DartFnFuture<()> + Send + Sync + 'static>,
}

impl LogBuffer {
    fn new(sink: impl Fn(String) -> DartFnFuture<()> + Send + Sync + 'static) -> Self {
        Self {
            pending: Mutex::new(Vec::new()),
            sink: Box::new(sink),
        }
    }

    /// Hands every buffered line to the Dart sink in order, then clears the
    /// buffer.
    async fn flush(&self) {
        let lines = {
            let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for line in lines {
            (self.sink)(line).await;
        }
    }
}

impl DebugLogger for LogBuffer {
    fn log(&self, message: String) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(message);
    }
}

/// [`SessionStore`] for one account over the blob the Dart host passed in:
/// `load` returns the latest blob; `save` replaces it and marks it pending for
/// [`FrbProvider::take_refreshed_session`]. Never calls Dart (see the module
/// docs on sync ports).
///
/// `#[frb(ignore)]`: an internal port adapter, never crosses the boundary.
#[flutter_rust_bridge::frb(ignore)]
struct LatestSessionStore {
    account_id: String,
    state: Mutex<(Option<Vec<u8>>, bool)>,
}

impl LatestSessionStore {
    fn new(account_id: &str, blob: Vec<u8>) -> Self {
        let blob = (!blob.is_empty()).then_some(blob);
        Self {
            account_id: account_id.to_string(),
            state: Mutex::new((blob, false)),
        }
    }

    /// The pending blob, once.
    fn take(&self) -> Option<Vec<u8>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.1 {
            return None;
        }
        state.1 = false;
        state.0.clone()
    }
}

impl SessionStore for LatestSessionStore {
    fn load(&self, account_id: String) -> Option<Vec<u8>> {
        if account_id != self.account_id {
            return None;
        }
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
    }

    fn save(&self, account_id: String, blob: Vec<u8>) {
        if account_id != self.account_id {
            return;
        }
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = (Some(blob), true);
    }
}

/// [`BlobStore`] that records every `save` into a buffer so the FRB layer can
/// replay them to an async Dart persist callback after the core sync completes.
/// Only `save` is exercised by [`SyncService::sync_apps`]; the read/delete
/// methods are present to satisfy the trait and are unused on this path.
///
/// `#[frb(ignore)]`: an internal port adapter, never crosses the boundary.
#[derive(Default)]
#[flutter_rust_bridge::frb(ignore)]
struct BufferingBlobStore {
    saved: Mutex<Vec<(String, String, String)>>,
}

impl BufferingBlobStore {
    /// Drains the recorded saves in insertion order.
    fn take(&self) -> Vec<(String, String, String)> {
        std::mem::take(&mut *self.saved.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl BlobStore for BufferingBlobStore {
    fn save(&self, type_name: String, id: String, json: String) {
        self.saved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((type_name, id, json));
    }

    fn fetch(&self, _type_name: String, _id: String) -> Option<String> {
        None
    }

    fn fetch_all(&self, _type_name: String) -> Vec<String> {
        Vec::new()
    }

    fn delete(&self, _type_name: String, _id: String) {}
}

/// One write the core made through a [`ReplayBlobStore`].
#[flutter_rust_bridge::frb(ignore)]
#[derive(Debug, Clone, PartialEq, Eq)]
enum BlobOp {
    Save(String, String, String),
    Delete(String, String),
}

/// [`BlobStore`] for the Stores sync: `fetch_all` answers with the blobs the
/// Dart host passed in (`existing`), and every `save` / `delete` is recorded
/// so the FRB layer can replay them, in order, to async Dart callbacks after
/// the core sync (the core never calls Dart from a sync port). `fetch` is
/// unused by the sync and answers from `existing` by id.
///
/// `#[frb(ignore)]`: an internal port adapter, never crosses the boundary.
#[flutter_rust_bridge::frb(ignore)]
struct ReplayBlobStore {
    existing: Vec<String>,
    ops: Mutex<Vec<BlobOp>>,
}

impl ReplayBlobStore {
    fn new(existing: Vec<String>) -> Self {
        Self {
            existing,
            ops: Mutex::new(Vec::new()),
        }
    }

    /// Drains the recorded writes in order.
    fn take(&self) -> Vec<BlobOp> {
        std::mem::take(&mut *self.ops.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn push(&self, op: BlobOp) {
        self.ops.lock().unwrap_or_else(|e| e.into_inner()).push(op);
    }
}

impl BlobStore for ReplayBlobStore {
    fn save(&self, type_name: String, id: String, json: String) {
        self.push(BlobOp::Save(type_name, id, json));
    }

    fn fetch(&self, _type_name: String, id: String) -> Option<String> {
        self.existing
            .iter()
            .find(|json| {
                serde_json::from_str::<serde_json::Value>(json)
                    .ok()
                    .and_then(|v| v.get("id").and_then(|i| i.as_str().map(|i| i == id)))
                    .unwrap_or(false)
            })
            .cloned()
    }

    /// The blobs of `existing` that are well-formed Stores records of
    /// `type_name` (see [`stores_sync::is_record_of_type`]): the host may
    /// pass every `stores.*` blob it has, of several types, and only the
    /// synced type's records may become pruning candidates. Any other
    /// `type_name` answers every blob, as before.
    fn fetch_all(&self, type_name: String) -> Vec<String> {
        self.existing
            .iter()
            .filter(|json| stores_sync::is_record_of_type(&type_name, json).unwrap_or(true))
            .cloned()
            .collect()
    }

    fn delete(&self, type_name: String, id: String) {
        self.push(BlobOp::Delete(type_name, id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn available_services_returns_every_service() {
        assert_eq!(
            available_services(),
            vec![ServiceKind::AppStoreConnect, ServiceKind::GooglePlay]
        );
    }

    /// The per-app scope (`appsBundles`) survives a full FRB round-trip:
    /// `encrypt_scexport` carries it into the `.scexport` file and
    /// `decrypt_scexport` carries it back out to the Dart-facing `AccountExport`.
    #[test]
    fn scexport_round_trip_preserves_apps_bundles() {
        let mut credentials = std::collections::HashMap::new();
        credentials.insert("issuerId".to_string(), "issuer-123".to_string());
        credentials.insert("keyId".to_string(), "key-abc".to_string());
        credentials.insert("privateKeyP8".to_string(), "-----PEM-----".to_string());

        let scope = vec!["com.a".to_string(), "com.b".to_string()];
        let account = AccountExport {
            name: "My Team".to_string(),
            provider_type: "apple".to_string(),
            apps_bundles: Some(scope.clone()),
            credentials,
        };

        let bytes = encrypt_scexport(account.clone(), "pw".to_string()).unwrap();
        let decoded = decrypt_scexport(bytes, "pw".to_string()).unwrap();

        assert_eq!(decoded.apps_bundles, Some(scope));
        // Credentials round-trip through the iOS<->schema key remap unchanged.
        assert_eq!(decoded.credentials, account.credentials);
    }

    /// Backward compatibility at the FRB boundary: an account with no scope
    /// (`apps_bundles == None`) round-trips as `None` — the file omits the key.
    #[test]
    fn scexport_round_trip_without_scope_is_none() {
        let mut credentials = std::collections::HashMap::new();
        credentials.insert("issuerId".to_string(), "issuer-123".to_string());
        credentials.insert("keyId".to_string(), "key-abc".to_string());
        credentials.insert("privateKeyP8".to_string(), "-----PEM-----".to_string());

        let account = AccountExport {
            name: "My Team".to_string(),
            provider_type: "apple".to_string(),
            apps_bundles: None,
            credentials,
        };

        let bytes = encrypt_scexport(account, "pw".to_string()).unwrap();
        let decoded = decrypt_scexport(bytes, "pw".to_string()).unwrap();

        assert_eq!(decoded.apps_bundles, None);
    }

    #[test]
    fn credential_schema_matches_registry() {
        let schema = credential_schema(ServiceKind::AppStoreConnect);
        let keys: Vec<&str> = schema.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, vec!["issuerId", "keyId", "privateKeyP8"]);
    }

    #[test]
    fn credential_schema_matches_registry_for_google_play() {
        assert_eq!(
            credential_schema(ServiceKind::GooglePlay),
            registry::credential_schema(ServiceKind::GooglePlay)
        );
        let keys: Vec<String> = credential_schema(ServiceKind::GooglePlay)
            .into_iter()
            .map(|f| f.key)
            .collect();
        assert_eq!(keys, vec!["clientEmail", "privateKeyId", "privateKey"]);
    }

    const PLAY_PKCS8_PEM: &str = include_str!("../tests/fixtures/test_rsa_private_pkcs8.pem");

    /// The three Google Play secrets as the Dart host would hand them over.
    fn play_credentials() -> Vec<FrbCredential> {
        [
            ("clientEmail", "play-bot@my-project.iam.gserviceaccount.com"),
            ("privateKeyId", "0123456789abcdef0123456789abcdef01234567"),
            ("privateKey", PLAY_PKCS8_PEM),
        ]
        .into_iter()
        .map(|(key, value)| FrbCredential {
            key: key.to_string(),
            value: value.to_string(),
        })
        .collect()
    }

    #[test]
    fn connect_google_play_from_frb_credentials() {
        // `FrbProvider` is not `Debug`, so match instead of `unwrap`.
        let provider = match connect(
            ServiceKind::GooglePlay,
            "acct-1".to_string(),
            play_credentials(),
            false,
            |_| Box::pin(async {}),
        ) {
            Ok(provider) => provider,
            Err(err) => panic!("expected a Google Play provider, got {err:?}"),
        };
        assert_eq!(provider.kind(), ServiceKind::GooglePlay);
        assert_eq!(
            provider.capabilities(),
            vec![
                Capability::Apps,
                Capability::Reviews,
                Capability::AppDetails,
                Capability::StoreListings,
                Capability::Tracks,
                Capability::AppIcons,
                Capability::ReleaseManagement,
                Capability::PlayUsers,
            ]
        );
        // Play reviews reach Dart through the existing `FrbReviews` handle.
        assert!(provider.reviews().is_some());
        assert!(provider.log_buffer.is_none());
    }

    #[test]
    fn connect_google_play_missing_secret_is_invalid_credentials() {
        let mut credentials = play_credentials();
        credentials.retain(|c| c.key != "privateKey");

        let result = connect(
            ServiceKind::GooglePlay,
            "acct-1".to_string(),
            credentials,
            false,
            |_| Box::pin(async {}),
        );
        assert!(matches!(
            result,
            Err(StackError::InvalidCredentials { ref message })
                if message == "missing credential: privateKey"
        ));
    }

    #[test]
    fn map_credential_store_returns_matching_secret() {
        let store = MapCredentialStore::new(
            "acct-1",
            vec![
                FrbCredential {
                    key: "issuerId".to_string(),
                    value: "issuer-x".to_string(),
                },
                FrbCredential {
                    key: "keyId".to_string(),
                    value: "key-y".to_string(),
                },
            ],
        );

        assert_eq!(
            store.secret("acct-1".to_string(), "issuerId".to_string()),
            Some("issuer-x".to_string())
        );
        assert_eq!(
            store.secret("acct-1".to_string(), "keyId".to_string()),
            Some("key-y".to_string())
        );
        // Missing key -> None (registry::build turns this into InvalidCredentials).
        assert_eq!(
            store.secret("acct-1".to_string(), "privateKeyP8".to_string()),
            None
        );
    }

    #[test]
    fn map_credential_store_isolates_by_account() {
        let store = MapCredentialStore::new(
            "acct-1",
            vec![FrbCredential {
                key: "issuerId".to_string(),
                value: "issuer-x".to_string(),
            }],
        );
        // A lookup for a different account never leaks another account's secret.
        assert_eq!(
            store.secret("acct-2".to_string(), "issuerId".to_string()),
            None
        );
    }

    #[test]
    fn buffering_blob_store_records_saves_in_order_and_drains_once() {
        let store = BufferingBlobStore::default();
        store.save(
            "app".to_string(),
            "1".to_string(),
            "{\"id\":\"1\"}".to_string(),
        );
        store.save(
            "app".to_string(),
            "2".to_string(),
            "{\"id\":\"2\"}".to_string(),
        );

        let drained = store.take();
        assert_eq!(
            drained,
            vec![
                (
                    "app".to_string(),
                    "1".to_string(),
                    "{\"id\":\"1\"}".to_string()
                ),
                (
                    "app".to_string(),
                    "2".to_string(),
                    "{\"id\":\"2\"}".to_string()
                ),
            ]
        );
        // A second drain is empty: each save is replayed to Dart exactly once.
        assert!(store.take().is_empty());
    }

    #[test]
    fn buffering_blob_store_read_methods_are_inert() {
        let store = BufferingBlobStore::default();
        store.save("app".to_string(), "1".to_string(), "{}".to_string());
        // sync_apps never reads; these stay inert so a save is observed only via take().
        assert_eq!(store.fetch("app".to_string(), "1".to_string()), None);
        assert!(store.fetch_all("app".to_string()).is_empty());
    }

    #[test]
    fn log_buffer_collects_without_blocking_then_flushes_in_order() {
        // The async `flush` is exercised in the Dart integration slice (it needs a
        // Dart sink); here we assert the *sync* side: `log` only buffers, in order,
        // and never touches the async sink.
        let buffer = LogBuffer::new(|_line| Box::pin(async {}));
        buffer.log("request 1".to_string());
        buffer.log("response 1".to_string());

        let pending = buffer.pending.lock().unwrap();
        assert_eq!(
            *pending,
            vec!["request 1".to_string(), "response 1".to_string()]
        );
    }
    #[test]
    fn replay_blob_store_records_writes_in_order_and_serves_existing() {
        let store = ReplayBlobStore::new(vec![r#"{"id":"a.1"}"#.to_string()]);
        // Not a Stores app record: never served to the `stores.app` pruning.
        assert!(store.fetch_all("stores.app".into()).is_empty());
        // Other (non-Stores) types are served as passed.
        assert_eq!(store.fetch_all("app".into()).len(), 1);
        assert!(store.fetch("stores.app".into(), "a.1".into()).is_some());
        assert!(store.fetch("stores.app".into(), "a.2".into()).is_none());
        store.save("stores.app".into(), "a.2".into(), "{}".into());
        store.delete("stores.app".into(), "a.1".into());
        assert_eq!(
            store.take(),
            [
                BlobOp::Save("stores.app".into(), "a.2".into(), "{}".into()),
                BlobOp::Delete("stores.app".into(), "a.1".into()),
            ]
        );
        assert!(store.take().is_empty());
    }

    mod stores_sync {
        use async_trait::async_trait;

        use super::*;
        use crate::domain::stores::{StoreRecordOrigin, STORES_SCHEMA_VERSION};
        use crate::service::capabilities::stores::StoresImpl;
        use crate::service::provider::ProviderImpl;

        fn app(account_id: &str, external_id: &str) -> StoreApp {
            let origin = StoreRecordOrigin::new(account_id, StoreProvider::GooglePlay, external_id);
            StoreApp {
                id: origin.record_id(),
                origin,
                schema_version: STORES_SCHEMA_VERSION,
                name: "App".into(),
                identifier: external_id.into(),
                platforms: vec![],
                details: None,
            }
        }

        struct OneAppStores;

        #[async_trait]
        impl StoresImpl for OneAppStores {
            fn provider(&self) -> StoreProvider {
                StoreProvider::GooglePlay
            }
            fn capabilities(&self) -> Vec<StoreCapability> {
                vec![StoreCapability::Apps]
            }
            async fn apps(&self, account_id: &str) -> Result<Vec<StoreApp>, StackError> {
                Ok(vec![app(account_id, "com.kept")])
            }
            async fn releases(&self, _: &str, _: &str) -> Result<Vec<StoreRelease>, StackError> {
                Ok(vec![])
            }
            async fn builds(&self, _: &str, _: &str) -> Result<Vec<StoreBuild>, StackError> {
                Ok(vec![])
            }
            async fn team(&self, _: &str, _: Option<&str>) -> Result<Vec<TeamMember>, StackError> {
                Ok(vec![])
            }
            async fn tester_groups(
                &self,
                _: &str,
                _: &str,
            ) -> Result<Vec<TesterGroup>, StackError> {
                Ok(vec![])
            }
            async fn listings(
                &self,
                _: &str,
                _: &str,
                _: Option<&str>,
            ) -> Result<Vec<StoreListing>, StackError> {
                Ok(vec![])
            }
        }

        struct StoreOnlyProvider;

        #[async_trait]
        impl ProviderImpl for StoreOnlyProvider {
            fn kind(&self) -> ServiceKind {
                ServiceKind::GooglePlay
            }
            fn capabilities(&self) -> Vec<Capability> {
                vec![]
            }
            async fn validate(&self) -> Result<(), StackError> {
                Ok(())
            }
            async fn fetch_apps(&self) -> Result<Vec<AppInfo>, StackError> {
                Ok(vec![])
            }
            fn stores(&self) -> Option<Box<dyn StoresImpl>> {
                Some(Box::new(OneAppStores))
            }
        }

        fn group(account_id: &str, external_id: &str) -> TesterGroup {
            let origin = StoreRecordOrigin::new(account_id, StoreProvider::GooglePlay, external_id);
            TesterGroup {
                id: origin.record_id(),
                origin,
                schema_version: STORES_SCHEMA_VERSION,
                app_external_id: "com.kept".into(),
                name: "beta".into(),
                level: crate::domain::stores::TestingLevel::Open,
                tester_count: None,
                public_link: None,
                created_at: None,
                details: None,
            }
        }

        /// Finding: `ReplayBlobStore::fetch_all` ignored `type_name`, so Dart
        /// passing every `stores.*` blob made blobs of other types pruning
        /// candidates (the app pruning deleted a tester group of the account).
        #[test]
        fn replay_fetch_all_serves_only_records_of_the_asked_type() {
            let app_json = serde_json::to_string(&app("acct", "com.a")).unwrap();
            let group_json = serde_json::to_string(&group("acct", "com.kept/beta")).unwrap();
            let store = ReplayBlobStore::new(vec![
                app_json.clone(),
                group_json.clone(),
                "not json".into(),
            ]);
            assert_eq!(store.fetch_all("stores.app".into()), [app_json]);
            assert_eq!(store.fetch_all("stores.tester_group".into()), [group_json]);
            assert!(store.fetch_all("stores.release".into()).is_empty());
        }

        #[tokio::test]
        async fn sync_store_apps_leaves_other_types_in_existing_alone() {
            let provider = FrbProvider {
                inner: Provider::new(Box::new(StoreOnlyProvider), "acct"),
                log_buffer: None,
                session_buffer: None,
            };
            let svc = make_sync_service(&provider, "acct".into());
            let existing = vec![
                serde_json::to_string(&group("acct", "com.kept/beta")).unwrap(),
                serde_json::to_string(&app("acct", "com.stale")).unwrap(),
            ];
            let removes = Arc::new(Mutex::new(Vec::new()));
            let sink = removes.clone();
            svc.sync_store_apps(
                existing,
                |_, _, _| Box::pin(async {}),
                move |t, id| {
                    sink.lock().unwrap().push(format!("{t} {id}"));
                    Box::pin(async {})
                },
            )
            .await
            .unwrap();
            assert_eq!(*removes.lock().unwrap(), ["stores.app acct.com.stale"]);
        }

        /// The combined FRB sync takes one mixed `existing` and prunes each
        /// type against its own records only.
        #[tokio::test]
        async fn sync_store_releases_and_tester_groups_prunes_each_type_alone() {
            let provider = FrbProvider {
                inner: Provider::new(Box::new(StoreOnlyProvider), "acct"),
                log_buffer: None,
                session_buffer: None,
            };
            let svc = make_sync_service(&provider, "acct".into());
            let existing = vec![
                serde_json::to_string(&group("acct", "com.kept/stale")).unwrap(),
                serde_json::to_string(&app("acct", "com.kept")).unwrap(),
            ];
            let calls = Arc::new(Mutex::new(Vec::new()));
            let sink = calls.clone();
            let both = svc
                .sync_store_releases_and_tester_groups(
                    vec!["com.kept".into()],
                    existing,
                    |_, _, _| Box::pin(async {}),
                    move |t, id| {
                        sink.lock().unwrap().push(format!("remove {t} {id}"));
                        Box::pin(async {})
                    },
                )
                .await
                .unwrap();
            assert!(both.releases.is_empty() && both.tester_groups.is_empty());
            assert_eq!(
                *calls.lock().unwrap(),
                ["remove stores.tester_group acct.com.kept/stale"]
            );
        }

        #[tokio::test]
        async fn sync_store_apps_replays_saves_and_scoped_deletes_to_dart() {
            let provider = FrbProvider {
                inner: Provider::new(Box::new(StoreOnlyProvider), "acct"),
                log_buffer: None,
                session_buffer: None,
            };
            assert_eq!(provider.stores().unwrap().account_id(), "acct");
            let svc = make_sync_service(&provider, "acct".into());
            let existing = vec![
                serde_json::to_string(&app("acct", "com.stale")).unwrap(),
                serde_json::to_string(&app("other", "com.stale")).unwrap(),
            ];
            let calls = Arc::new(Mutex::new(Vec::new()));
            let (saves, removes) = (calls.clone(), calls.clone());

            let apps = svc
                .sync_store_apps(
                    existing,
                    move |t, id, _json| {
                        saves.lock().unwrap().push(format!("save {t} {id}"));
                        Box::pin(async {})
                    },
                    move |t, id| {
                        removes.lock().unwrap().push(format!("remove {t} {id}"));
                        Box::pin(async {})
                    },
                )
                .await
                .unwrap();

            assert_eq!(apps.len(), 1);
            assert_eq!(
                *calls.lock().unwrap(),
                [
                    "save stores.app acct.com.kept",
                    "remove stores.app acct.com.stale"
                ]
            );
        }
    }
}
