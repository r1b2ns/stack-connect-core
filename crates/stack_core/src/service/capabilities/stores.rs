//! The **Stores** category facet: one shared shape per capability (apps,
//! releases, builds, team, tester groups, listings), filled by every store
//! provider. Each store's [`StoresImpl`] calls its own per-store API and
//! normalizes the result with its `normalize` module
//! (`providers/{appstore,googleplay}/normalize.rs`).
//!
//! The per-store facets ([`crate::service::provider::Provider::tracks`],
//! `app_store_versions`, …) stay as they are, for store-only sections and for
//! writes.

use std::sync::Arc;

use async_trait::async_trait;

use crate::audit::{AuditBinding, AuditTarget};
use crate::domain::stores::{
    StoreApp, StoreBuild, StoreCapability, StoreListing, StoreProvider, StoreRelease,
    StoreReleasesAndTesterGroups, TeamMember, TesterGroup,
};
use crate::error::StackError;

/// Internal, non-exported contract of the Stores facet, implemented once per
/// store. Kept off the FFI for the same reason as
/// [`crate::service::provider::ProviderImpl`].
///
/// Every method stamps `account_id` into the records' origin.
#[async_trait]
pub(crate) trait StoresImpl: Send + Sync {
    /// Which store this is.
    fn provider(&self) -> StoreProvider;

    /// What this store supports in the Stores category.
    fn capabilities(&self) -> Vec<StoreCapability>;

    /// Every app visible to the account.
    async fn apps(&self, account_id: &str) -> Result<Vec<StoreApp>, StackError>;

    /// The releases of one app.
    async fn releases(
        &self,
        account_id: &str,
        app_external_id: &str,
    ) -> Result<Vec<StoreRelease>, StackError>;

    /// The builds of one app.
    async fn builds(
        &self,
        account_id: &str,
        app_external_id: &str,
    ) -> Result<Vec<StoreBuild>, StackError>;

    /// The users of the account. `developer_id` is the Google Play developer
    /// account id (ignored by App Store Connect).
    async fn team(
        &self,
        account_id: &str,
        developer_id: Option<&str>,
    ) -> Result<Vec<TeamMember>, StackError>;

    /// The tester groups of one app.
    async fn tester_groups(
        &self,
        account_id: &str,
        app_external_id: &str,
    ) -> Result<Vec<TesterGroup>, StackError>;

    /// The releases and the tester groups of one app. The default reads them
    /// separately; a store that serves both from one read (Google Play's
    /// tracks, one edit) overrides it to read once.
    async fn releases_and_tester_groups(
        &self,
        account_id: &str,
        app_external_id: &str,
    ) -> Result<(Vec<StoreRelease>, Vec<TesterGroup>), StackError> {
        let releases = self.releases(account_id, app_external_id).await?;
        let groups = self.tester_groups(account_id, app_external_id).await?;
        Ok((releases, groups))
    }

    /// The store listings of one app, for `release_external_id` when the
    /// store keeps listing text per release (App Store), else the current one.
    async fn listings(
        &self,
        account_id: &str,
        app_external_id: &str,
        release_external_id: Option<&str>,
    ) -> Result<Vec<StoreListing>, StackError>;
}

/// UniFFI-exported Stores facet handle, reached via
/// [`crate::service::provider::Provider::stores`]. Every method returns the
/// shared Stores records (see `domain::stores`), whichever store the account
/// is on, stamped with the account id the provider was connected with.
#[derive(uniffi::Object)]
pub struct Stores {
    inner: Box<dyn StoresImpl>,
    account_id: String,
    /// The audit target the provider bound this handle to (see
    /// [`crate::audit`]).
    audit: AuditBinding,
}

impl Stores {
    /// Wraps a store's impl for `account_id` into the exported handle.
    pub(crate) fn new(inner: Box<dyn StoresImpl>, account_id: String) -> Arc<Self> {
        Arc::new(Self {
            inner,
            account_id,
            audit: AuditBinding::default(),
        })
    }

    /// Audits this handle's calls into `target` (no-op for `None`).
    pub(crate) fn bind_audit(&self, target: Option<&AuditTarget>) {
        self.audit.bind(target);
    }
}

#[uniffi::export]
impl Stores {
    /// Which store the account is on (`origin.provider` of every record).
    pub fn provider(&self) -> StoreProvider {
        self.inner.provider()
    }

    /// What this store supports in the Stores category. Today both stores
    /// support every [`StoreCapability`]; Google Play's `team` also needs the
    /// developer account id.
    pub fn capabilities(&self) -> Vec<StoreCapability> {
        self.inner.capabilities()
    }

    /// The account id stamped into every record (`origin.accountId`).
    pub fn account_id(&self) -> String {
        self.account_id.clone()
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Stores {
    /// Every app visible to the account.
    ///
    /// # Errors
    /// The store's transport, HTTP, auth or decoding errors.
    pub async fn apps(&self) -> Result<Vec<StoreApp>, StackError> {
        self.audit
            .run("stores.apps", self.inner.apps(&self.account_id))
            .await
    }

    /// The releases of the app whose `origin.externalId` is `app_external_id`:
    /// App Store versions (with the phased release of a live one), or the
    /// releases of every Google Play track joined with their review state.
    ///
    /// Google Play reads the tracks through a throwaway edit, which cancels
    /// any edit the same service account has open for the app elsewhere (e.g.
    /// a CI upload in progress).
    ///
    /// # Errors
    /// The store's transport, HTTP, auth or decoding errors.
    pub async fn releases(&self, app_external_id: String) -> Result<Vec<StoreRelease>, StackError> {
        self.audit
            .run(
                "stores.releases",
                self.inner.releases(&self.account_id, &app_external_id),
            )
            .await
    }

    /// The builds of the app: App Store Connect builds (one page: the newest
    /// 50, newest first; older builds are not read), or the Google Play app
    /// bundles (through a throwaway edit, as [`Self::releases`]).
    ///
    /// # Errors
    /// The store's transport, HTTP, auth or decoding errors.
    pub async fn builds(&self, app_external_id: String) -> Result<Vec<StoreBuild>, StackError> {
        self.audit
            .run(
                "stores.builds",
                self.inner.builds(&self.account_id, &app_external_id),
            )
            .await
    }

    /// The users of the account (members and pending invitations).
    /// `developer_id` is the Google Play developer account id; App Store
    /// Connect ignores it.
    ///
    /// # Errors
    /// [`StackError::Http`] `400` for Google Play without a `developer_id`
    /// (nothing is sent); otherwise the store's transport, HTTP, auth or
    /// decoding errors.
    pub async fn team(&self, developer_id: Option<String>) -> Result<Vec<TeamMember>, StackError> {
        self.audit
            .run(
                "stores.team",
                self.inner.team(&self.account_id, developer_id.as_deref()),
            )
            .await
    }

    /// The tester groups of the app: TestFlight beta groups (every page, 50
    /// per page), or the Google Play testing tracks (through a throwaway
    /// edit, as [`Self::releases`]).
    ///
    /// # Errors
    /// The store's transport, HTTP, auth or decoding errors.
    pub async fn tester_groups(
        &self,
        app_external_id: String,
    ) -> Result<Vec<TesterGroup>, StackError> {
        self.audit
            .run(
                "stores.tester_groups",
                self.inner.tester_groups(&self.account_id, &app_external_id),
            )
            .await
    }

    /// [`Self::releases`] and [`Self::tester_groups`] of the app in one call.
    /// Google Play reads the tracks once (one throwaway edit instead of two:
    /// each edit insert cancels the other open edits of the service account);
    /// App Store Connect reads both as the separate calls do.
    ///
    /// # Errors
    /// The store's transport, HTTP, auth or decoding errors.
    pub async fn releases_and_tester_groups(
        &self,
        app_external_id: String,
    ) -> Result<StoreReleasesAndTesterGroups, StackError> {
        let (releases, tester_groups) = self
            .audit
            .run(
                "stores.releases_and_tester_groups",
                self.inner
                    .releases_and_tester_groups(&self.account_id, &app_external_id),
            )
            .await?;
        Ok(StoreReleasesAndTesterGroups {
            releases,
            tester_groups,
        })
    }

    /// The store listings of the app, one per locale.
    ///
    /// App Store Connect keeps the listing text per version:
    /// `release_external_id` picks the version (`StoreRelease.origin.externalId`);
    /// `None` picks one version per platform (per platform, the newest live
    /// version by `createdDate`, else the newest version), so a multi-platform
    /// app gets one stable listing set per platform. The app-level name and
    /// subtitle come from the app info whose state matches the version (live
    /// text for a live version, the editable app info otherwise). Google Play
    /// ignores `release_external_id` (listings are not per release; reads
    /// through a throwaway edit, as [`Self::releases`]).
    ///
    /// # Errors
    /// The store's transport, HTTP, auth or decoding errors.
    pub async fn listings(
        &self,
        app_external_id: String,
        release_external_id: Option<String>,
    ) -> Result<Vec<StoreListing>, StackError> {
        self.audit
            .run(
                "stores.listings",
                self.inner.listings(
                    &self.account_id,
                    &app_external_id,
                    release_external_id.as_deref(),
                ),
            )
            .await
    }
}
