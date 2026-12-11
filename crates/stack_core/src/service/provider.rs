use std::sync::Arc;

use async_trait::async_trait;

use crate::audit::{AuditBinding, AuditTarget};
use crate::domain::AppInfo;
use crate::error::StackError;
use crate::service::capabilities::accessibility_declarations::AccessibilityDeclarations;
use crate::service::capabilities::analytics::Analytics;
use crate::service::capabilities::app_details::AppDetails;
use crate::service::capabilities::app_icons::AppIcons;
use crate::service::capabilities::app_metadata::AppMetadata;
use crate::service::capabilities::app_store_versions::AppStoreVersions;
use crate::service::capabilities::beta_app_localizations::BetaAppLocalizations;
use crate::service::capabilities::beta_app_review_detail::BetaAppReviewDetail;
use crate::service::capabilities::beta_build_localizations::BetaBuildLocalizations;
use crate::service::capabilities::beta_feedback::BetaFeedback;
use crate::service::capabilities::beta_groups::BetaGroups;
use crate::service::capabilities::builds::Builds;
use crate::service::capabilities::bundle_ids::BundleIds;
use crate::service::capabilities::certificates::Certificates;
use crate::service::capabilities::devices::Devices;
use crate::service::capabilities::play_users::PlayUsers;
use crate::service::capabilities::profiles::Profiles;
use crate::service::capabilities::reviews::Reviews;
use crate::service::capabilities::store_listings::StoreListings;
use crate::service::capabilities::stores::{Stores, StoresImpl};
use crate::service::capabilities::tracks::Tracks;
use crate::service::capabilities::users::Users;
use crate::service::capabilities::webhooks::Webhooks;
use crate::service::kind::ServiceKind;

/// A capability a provider may expose. The host calls [`Provider::capabilities`]
/// to learn what a connected account can do; capabilities a provider lacks make
/// the corresponding accessor (e.g. [`Provider::reviews`]) return `None`. Grows
/// over time.
///
/// **Append only.** Both bindings encode a variant by its position (UniFFI and
/// the FRB SSE codec), so inserting or reordering variants would make a host
/// built against an older binding decode the wrong capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum Capability {
    Apps,
    Reviews,
    AppStoreVersions,
    Builds,
    BetaGroups,
    BetaBuildLocalizations,
    BetaAppLocalizations,
    BetaAppReviewDetail,
    AppMetadata,
    AccessibilityDeclarations,
    Users,
    Devices,
    BundleIds,
    Certificates,
    Profiles,
    Analytics,
    /// An app's store contact details and default language ([`AppDetails`]).
    AppDetails,
    /// An app's localized store listings ([`StoreListings`]).
    StoreListings,
    /// An app's release tracks and their releases ([`Tracks`]).
    Tracks,
    /// Where to load an app's icon from ([`AppIcons`]).
    AppIcons,
    /// Changing an app's releases: rollout, halt, resume, complete, metadata,
    /// new release and promotion through
    /// [`Tracks::apply_release_change`](crate::service::capabilities::tracks::Tracks::apply_release_change),
    /// plus the bundles a release can be made from. Hosts hide every release
    /// write on providers without it. Served by the [`Tracks`] handle.
    ReleaseManagement,
    /// The users of a Google Play developer account and their per-app grants
    /// ([`PlayUsers`]). Distinct from [`Capability::Users`], whose App Store
    /// shape (roles, visible apps) does not fit Google Play.
    PlayUsers,
    /// The crash and screenshot feedback TestFlight testers sent for an app
    /// ([`BetaFeedback`]).
    BetaFeedback,
    /// An app's App Store Connect webhooks, their pings and deliveries, and
    /// build uploads ([`Webhooks`]). API-key accounts only.
    Webhooks,
}

/// Internal, non-exported contract every concrete plugin implements. Kept off the
/// FFI on purpose: UniFFI cannot export an async *trait* cleanly, so the public
/// surface is the concrete [`Provider`] object below, which delegates here.
///
/// `Send + Sync` so a `Box<dyn ProviderImpl>` can live inside an `Arc<Provider>`
/// shared across the tokio runtime.
#[async_trait]
pub(crate) trait ProviderImpl: Send + Sync {
    /// Which service this provider speaks to.
    fn kind(&self) -> ServiceKind;

    /// The capabilities this provider exposes for the connected account.
    fn capabilities(&self) -> Vec<Capability>;

    /// Cheaply verifies the stored credentials against the live service.
    async fn validate(&self) -> Result<(), StackError>;

    /// Lists the apps visible to the connected account.
    async fn fetch_apps(&self) -> Result<Vec<AppInfo>, StackError>;

    /// The Reviews capability handle, or `None` if this provider lacks
    /// [`Capability::Reviews`]. Default `None` so providers opt in explicitly.
    fn reviews(&self) -> Option<Arc<Reviews>> {
        None
    }

    /// The App Store Versions capability handle, or `None` if this provider lacks
    /// [`Capability::AppStoreVersions`]. Default `None` so providers opt in
    /// explicitly.
    fn app_store_versions(&self) -> Option<Arc<AppStoreVersions>> {
        None
    }

    /// The Builds capability handle, or `None` if this provider lacks
    /// [`Capability::Builds`]. Default `None` so providers opt in explicitly.
    fn builds(&self) -> Option<Arc<Builds>> {
        None
    }

    /// The Beta Groups capability handle, or `None` if this provider lacks
    /// [`Capability::BetaGroups`]. Default `None` so providers opt in explicitly.
    fn beta_groups(&self) -> Option<Arc<BetaGroups>> {
        None
    }

    /// The Beta Build Localizations capability handle, or `None` if this provider
    /// lacks [`Capability::BetaBuildLocalizations`]. Default `None` so providers
    /// opt in explicitly.
    fn beta_build_localizations(&self) -> Option<Arc<BetaBuildLocalizations>> {
        None
    }

    /// The Beta App Localizations capability handle, or `None` if this provider
    /// lacks [`Capability::BetaAppLocalizations`]. Default `None` so providers
    /// opt in explicitly.
    fn beta_app_localizations(&self) -> Option<Arc<BetaAppLocalizations>> {
        None
    }

    /// The Beta App Review Detail capability handle, or `None` if this provider
    /// lacks [`Capability::BetaAppReviewDetail`]. Default `None` so providers opt
    /// in explicitly.
    fn beta_app_review_detail(&self) -> Option<Arc<BetaAppReviewDetail>> {
        None
    }

    /// The App Metadata capability handle, or `None` if this provider lacks
    /// [`Capability::AppMetadata`]. Default `None` so providers opt in
    /// explicitly.
    fn app_metadata(&self) -> Option<Arc<AppMetadata>> {
        None
    }

    /// The Accessibility Declarations capability handle, or `None` if this
    /// provider lacks [`Capability::AccessibilityDeclarations`]. Default `None` so
    /// providers opt in explicitly.
    fn accessibility_declarations(&self) -> Option<Arc<AccessibilityDeclarations>> {
        None
    }

    /// The Users capability handle, or `None` if this provider lacks
    /// [`Capability::Users`]. Default `None` so providers opt in explicitly.
    fn users(&self) -> Option<Arc<Users>> {
        None
    }

    /// The Devices capability handle, or `None` if this provider lacks
    /// [`Capability::Devices`]. Default `None` so providers opt in explicitly.
    fn devices(&self) -> Option<Arc<Devices>> {
        None
    }

    /// The BundleIds capability handle, or `None` if this provider lacks
    /// [`Capability::BundleIds`]. Default `None` so providers opt in explicitly.
    fn bundle_ids(&self) -> Option<Arc<BundleIds>> {
        None
    }

    /// The Certificates capability handle, or `None` if this provider lacks
    /// [`Capability::Certificates`]. Default `None` so providers opt in
    /// explicitly.
    fn certificates(&self) -> Option<Arc<Certificates>> {
        None
    }

    /// The Profiles capability handle, or `None` if this provider lacks
    /// [`Capability::Profiles`]. Default `None` so providers opt in explicitly.
    fn profiles(&self) -> Option<Arc<Profiles>> {
        None
    }

    /// The Analytics capability handle, or `None` if this provider lacks
    /// [`Capability::Analytics`]. Default `None` so providers opt in explicitly.
    fn analytics(&self) -> Option<Arc<Analytics>> {
        None
    }

    /// The App Details capability handle, or `None` if this provider lacks
    /// [`Capability::AppDetails`]. Default `None` so providers opt in explicitly.
    fn app_details(&self) -> Option<Arc<AppDetails>> {
        None
    }

    /// The Store Listings capability handle, or `None` if this provider lacks
    /// [`Capability::StoreListings`]. Default `None` so providers opt in
    /// explicitly.
    fn store_listings(&self) -> Option<Arc<StoreListings>> {
        None
    }

    /// The Tracks capability handle, or `None` if this provider lacks
    /// [`Capability::Tracks`]. Default `None` so providers opt in explicitly.
    fn tracks(&self) -> Option<Arc<Tracks>> {
        None
    }

    /// The App Icons capability handle, or `None` if this provider lacks
    /// [`Capability::AppIcons`]. Default `None` so providers opt in explicitly.
    fn app_icons(&self) -> Option<Arc<AppIcons>> {
        None
    }

    /// The Play Users capability handle, or `None` if this provider lacks
    /// [`Capability::PlayUsers`]. Default `None` so providers opt in explicitly.
    fn play_users(&self) -> Option<Arc<PlayUsers>> {
        None
    }

    /// The Beta Feedback capability handle, or `None` if this provider lacks
    /// [`Capability::BetaFeedback`]. Default `None` so providers opt in
    /// explicitly.
    fn beta_feedback(&self) -> Option<Arc<BetaFeedback>> {
        None
    }

    /// The Webhooks capability handle, or `None` if this provider lacks
    /// [`Capability::Webhooks`]. Default `None` so providers opt in
    /// explicitly.
    fn webhooks(&self) -> Option<Arc<Webhooks>> {
        None
    }

    /// The store's implementation of the Stores category facet, or `None` for
    /// a provider that is not a store. Default `None` so providers opt in
    /// explicitly.
    fn stores(&self) -> Option<Box<dyn StoresImpl>> {
        None
    }
}

/// UniFFI-exported provider handle. A thin, binding-friendly wrapper around a
/// boxed [`ProviderImpl`]: synchronous metadata is exported directly, async work
/// runs on the tokio runtime. Adding a *service* never changes this surface —
/// only adding a *capability* would add a method here.
#[derive(uniffi::Object)]
pub struct Provider {
    inner: Box<dyn ProviderImpl>,
    /// The host's id of the connected account, stamped into the records the
    /// [`Stores`] facet returns.
    account_id: String,
    /// Where this provider's HTTP exchanges are audited; bound onto every
    /// capability handle it hands out.
    audit: AuditBinding,
}

impl Provider {
    /// Wraps a concrete plugin built by the registry into the exported handle,
    /// unaudited (the FRB facade and tests; the UniFFI facade uses
    /// [`Self::audited`]).
    #[cfg(any(test, feature = "frb"))]
    pub(crate) fn new(inner: Box<dyn ProviderImpl>, account_id: &str) -> Arc<Self> {
        Self::audited(inner, account_id, None)
    }

    /// [`Self::new`], auditing every call of the provider and of the
    /// capability handles it returns into `target` (none for `None`).
    pub(crate) fn audited(
        inner: Box<dyn ProviderImpl>,
        account_id: &str,
        target: Option<AuditTarget>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner,
            account_id: account_id.to_string(),
            audit: AuditBinding::new(target),
        })
    }

    /// The audit target, for objects built over this provider (the sync
    /// service).
    pub(crate) fn audit_target(&self) -> Option<&AuditTarget> {
        self.audit.target()
    }
}

#[uniffi::export]
impl Provider {
    /// Which service this provider speaks to.
    pub fn kind(&self) -> ServiceKind {
        self.inner.kind()
    }

    /// The capabilities exposed for the connected account.
    pub fn capabilities(&self) -> Vec<Capability> {
        self.inner.capabilities()
    }

    /// The Reviews capability handle, or `None` when this provider does not
    /// expose [`Capability::Reviews`]. This is the discovery mechanism: the host
    /// calls `provider.reviews()` and gets `None` when reviews are unsupported.
    pub fn reviews(&self) -> Option<Arc<Reviews>> {
        self.inner
            .reviews()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The App Store Versions capability handle, or `None` when this provider does
    /// not expose [`Capability::AppStoreVersions`]. This is the discovery
    /// mechanism: the host calls `provider.app_store_versions()` and gets `None`
    /// when versions are unsupported.
    pub fn app_store_versions(&self) -> Option<Arc<AppStoreVersions>> {
        self.inner
            .app_store_versions()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Builds capability handle, or `None` when this provider does not expose
    /// [`Capability::Builds`]. This is the discovery mechanism: the host calls
    /// `provider.builds()` and gets `None` when builds are unsupported.
    pub fn builds(&self) -> Option<Arc<Builds>> {
        self.inner
            .builds()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Beta Groups capability handle, or `None` when this provider does not
    /// expose [`Capability::BetaGroups`]. This is the discovery mechanism: the
    /// host calls `provider.beta_groups()` and gets `None` when beta groups are
    /// unsupported.
    pub fn beta_groups(&self) -> Option<Arc<BetaGroups>> {
        self.inner
            .beta_groups()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Beta Build Localizations capability handle, or `None` when this
    /// provider does not expose [`Capability::BetaBuildLocalizations`]. This is
    /// the discovery mechanism: the host calls
    /// `provider.beta_build_localizations()` and gets `None` when beta build
    /// localizations are unsupported.
    pub fn beta_build_localizations(&self) -> Option<Arc<BetaBuildLocalizations>> {
        self.inner
            .beta_build_localizations()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Beta App Localizations capability handle, or `None` when this provider
    /// does not expose [`Capability::BetaAppLocalizations`]. This is the discovery
    /// mechanism: the host calls `provider.beta_app_localizations()` and gets
    /// `None` when beta app localizations are unsupported.
    pub fn beta_app_localizations(&self) -> Option<Arc<BetaAppLocalizations>> {
        self.inner
            .beta_app_localizations()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Beta App Review Detail capability handle, or `None` when this provider
    /// does not expose [`Capability::BetaAppReviewDetail`]. This is the discovery
    /// mechanism: the host calls `provider.beta_app_review_detail()` and gets
    /// `None` when the beta app review detail is unsupported.
    pub fn beta_app_review_detail(&self) -> Option<Arc<BetaAppReviewDetail>> {
        self.inner
            .beta_app_review_detail()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The App Metadata capability handle, or `None` when this provider does not
    /// expose [`Capability::AppMetadata`]. This is the discovery mechanism: the
    /// host calls `provider.app_metadata()` and gets `None` when app metadata is
    /// unsupported.
    pub fn app_metadata(&self) -> Option<Arc<AppMetadata>> {
        self.inner
            .app_metadata()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Accessibility Declarations capability handle, or `None` when this
    /// provider does not expose [`Capability::AccessibilityDeclarations`]. This is
    /// the discovery mechanism: the host calls
    /// `provider.accessibility_declarations()` and gets `None` when accessibility
    /// declarations are unsupported.
    pub fn accessibility_declarations(&self) -> Option<Arc<AccessibilityDeclarations>> {
        self.inner
            .accessibility_declarations()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Users capability handle, or `None` when this provider does not expose
    /// [`Capability::Users`]. This is the discovery mechanism: the host calls
    /// `provider.users()` and gets `None` when user management is unsupported.
    pub fn users(&self) -> Option<Arc<Users>> {
        self.inner
            .users()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Devices capability handle, or `None` when this provider does not
    /// expose [`Capability::Devices`]. This is the discovery mechanism: the host
    /// calls `provider.devices()` and gets `None` when device management is
    /// unsupported.
    pub fn devices(&self) -> Option<Arc<Devices>> {
        self.inner
            .devices()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The BundleIds capability handle, or `None` when this provider does not
    /// expose [`Capability::BundleIds`]. This is the discovery mechanism: the host
    /// calls `provider.bundle_ids()` and gets `None` when bundle ID management is
    /// unsupported.
    pub fn bundle_ids(&self) -> Option<Arc<BundleIds>> {
        self.inner
            .bundle_ids()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Certificates capability handle, or `None` when this provider does not
    /// expose [`Capability::Certificates`]. This is the discovery mechanism: the
    /// host calls `provider.certificates()` and gets `None` when certificate
    /// management is unsupported.
    pub fn certificates(&self) -> Option<Arc<Certificates>> {
        self.inner
            .certificates()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Profiles capability handle, or `None` when this provider does not
    /// expose [`Capability::Profiles`]. This is the discovery mechanism: the host
    /// calls `provider.profiles()` and gets `None` when provisioning profile
    /// management is unsupported.
    pub fn profiles(&self) -> Option<Arc<Profiles>> {
        self.inner
            .profiles()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Analytics capability handle, or `None` when this provider does not
    /// expose [`Capability::Analytics`]. This is the discovery mechanism: the host
    /// calls `provider.analytics()` and gets `None` when analytics reports are
    /// unsupported.
    pub fn analytics(&self) -> Option<Arc<Analytics>> {
        self.inner
            .analytics()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The App Details capability handle, or `None` when this provider does not
    /// expose [`Capability::AppDetails`]. This is the discovery mechanism: the
    /// host calls `provider.app_details()` and gets `None` when app details are
    /// unsupported.
    pub fn app_details(&self) -> Option<Arc<AppDetails>> {
        self.inner
            .app_details()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Store Listings capability handle, or `None` when this provider does
    /// not expose [`Capability::StoreListings`]. This is the discovery
    /// mechanism: the host calls `provider.store_listings()` and gets `None`
    /// when store listings are unsupported.
    pub fn store_listings(&self) -> Option<Arc<StoreListings>> {
        self.inner
            .store_listings()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Tracks capability handle, or `None` when this provider does not
    /// expose [`Capability::Tracks`]. This is the discovery mechanism: the host
    /// calls `provider.tracks()` and gets `None` when release tracks are
    /// unsupported.
    pub fn tracks(&self) -> Option<Arc<Tracks>> {
        self.inner
            .tracks()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The App Icons capability handle, or `None` when this provider does not
    /// expose [`Capability::AppIcons`]. This is the discovery mechanism: the
    /// host calls `provider.app_icons()` and gets `None` when app icons are
    /// unsupported.
    pub fn app_icons(&self) -> Option<Arc<AppIcons>> {
        self.inner
            .app_icons()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Play Users capability handle, or `None` when this provider does not
    /// expose [`Capability::PlayUsers`]. This is the discovery mechanism: the
    /// host calls `provider.play_users()` and gets `None` when Google Play user
    /// management is unsupported.
    pub fn play_users(&self) -> Option<Arc<PlayUsers>> {
        self.inner
            .play_users()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Beta Feedback capability handle, or `None` when this provider does
    /// not expose [`Capability::BetaFeedback`]. This is the discovery
    /// mechanism: the host calls `provider.beta_feedback()` and gets `None`
    /// when TestFlight tester feedback is unsupported.
    pub fn beta_feedback(&self) -> Option<Arc<BetaFeedback>> {
        self.inner
            .beta_feedback()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Webhooks capability handle, or `None` when this provider does not
    /// serve App Store Connect webhooks. An App Store Connect account signed
    /// in with an Apple ID gets a handle whose calls fail with
    /// [`StackError::Unsupported`], and [`Self::capabilities`] leaves
    /// [`Capability::Webhooks`] out for it.
    pub fn webhooks(&self) -> Option<Arc<Webhooks>> {
        self.inner
            .webhooks()
            .inspect(|handle| handle.bind_audit(self.audit.target()))
    }

    /// The Stores category facet: apps, releases, builds, team, tester groups
    /// and listings in one shared shape for every store, stamped with this
    /// provider's account id. `None` when the provider is not a store. The
    /// per-store facets stay available for store-only sections and writes.
    pub fn stores(&self) -> Option<Arc<Stores>> {
        self.inner.stores().map(|inner| {
            let handle = Stores::new(inner, self.account_id.clone());
            handle.bind_audit(self.audit.target());
            handle
        })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Provider {
    /// Verifies the stored credentials against the live service.
    ///
    /// For Google Play, `Ok` means the key works and the Play Developer
    /// Reporting API is enabled; it does not guarantee the service account can
    /// see any app yet (Play Console access can take hours to propagate).
    ///
    /// # Errors
    /// [`StackError::Auth`] when the credentials are rejected (including App Store
    /// Connect "pending agreements"), or a transport/decoding error.
    pub async fn validate(&self) -> Result<(), StackError> {
        self.audit
            .run("provider.validate", self.inner.validate())
            .await
    }

    /// Lists the apps visible to the connected account.
    ///
    /// # Errors
    /// [`StackError::Unsupported`] if the provider lacks [`Capability::Apps`];
    /// otherwise a transport, HTTP, or decoding error.
    pub async fn fetch_apps(&self) -> Result<Vec<AppInfo>, StackError> {
        self.audit
            .run("provider.fetch_apps", self.inner.fetch_apps())
            .await
    }
}
