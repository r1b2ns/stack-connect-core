//! Generic sync orchestrator over the [`BlobStore`] port. Pulls entities from a
//! connected [`Provider`] and persists each as a JSON blob through the
//! host-implemented store, keeping the core stateless. Syncs the legacy
//! `"app"` blob ([`SyncService::sync_apps`]) and the shared Stores records
//! (`sync_store_*`, see [`crate::service::stores_sync`]).

use std::future::Future;
use std::sync::Arc;

use crate::domain::stores::{
    StoreApp, StoreBuild, StoreListing, StoreRecord, StoreRelease, StoreReleasesAndTesterGroups,
    TeamMember, TesterGroup,
};
use crate::domain::AppInfo;
use crate::error::StackError;
use crate::ports::BlobStore;
use crate::service::capabilities::stores::Stores;
use crate::service::provider::Provider;
use crate::service::stores_sync::{self, PruneScope};

/// Stable [`BlobStore`] `type_name` for persisted apps. The host (iOS) maps this
/// string to its SwiftData entity. Keep in sync with the iOS `PersistentStorable`
/// mapping.
pub(crate) const BLOB_TYPE_APP: &str = "app";

/// Serialize-only view of an [`AppInfo`] plus the owning account, persisted as the
/// AppModel-compatible base blob. Emits exactly the base fields the core owns plus
/// `accountId`, in the iOS-facing camelCase contract:
/// `{"id","name","bundleId","platform","accountId"}`.
///
/// The Swift adapter MERGES these base fields into its rich `AppModel`, preserving
/// enrichment/user-owned fields, and builds the iOS composite key
/// `"<accountId>.<appId>"` itself from the `accountId` carried in this JSON. The
/// core therefore keys the blob by the bare app id, never a composite.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct AppBlob<'a> {
    id: &'a str,
    name: &'a str,
    bundle_id: &'a str,
    platform: Option<&'a str>,
    account_id: &'a str,
}

/// Generic sync orchestrator: pulls from a connected [`Provider`] and persists
/// each entity as a JSON blob through the host [`BlobStore`]. The core stays
/// stateless — all persistence lives behind the foreign trait.
///
/// Reached from Swift via [`crate::facade::make_sync_service`].
#[derive(uniffi::Object)]
pub struct SyncService {
    provider: Arc<Provider>,
    store: Arc<dyn BlobStore>,
    account_id: String,
}

impl SyncService {
    /// Wires a connected provider to the host store for the given `account_id`.
    /// Synchronous; the returned object does the async work.
    pub(crate) fn new(
        provider: Arc<Provider>,
        store: Arc<dyn BlobStore>,
        account_id: String,
    ) -> Arc<Self> {
        Arc::new(Self {
            provider,
            store,
            account_id,
        })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl SyncService {
    /// Fetches every visible app and persists each as an AppModel-compatible base
    /// blob under [`BLOB_TYPE_APP`], keyed by the bare app id (never a composite
    /// key). Each blob carries `{id,name,bundleId,platform,accountId}` — the base
    /// fields the core owns plus this service's `account_id`. Returns the fetched
    /// apps so the host can drive post-sync enrichment without re-fetching.
    ///
    /// The Swift side merges these base fields into its rich `AppModel`, preserving
    /// enrichment/user-owned fields, and derives the iOS composite key
    /// `"<accountId>.<appId>"` from the `accountId` carried in the JSON.
    ///
    /// # Errors
    /// Propagates whatever [`Provider::fetch_apps`] returns (HTTP/Decode/Network),
    /// or [`StackError::Decode`] if an app fails to serialize.
    pub async fn sync_apps(&self) -> Result<Vec<AppInfo>, StackError> {
        crate::audit::scope::operation(
            self.provider.audit_target(),
            "sync.sync_apps",
            self.sync_apps_audited(),
        )
        .await
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl SyncService {
    /// Fetches every app as a shared [`StoreApp`] and persists each under the
    /// blob type `stores.app` with id `"{accountId}.{externalId}"`, then
    /// deletes this account's `stores.app` blobs the store no longer returned.
    /// The legacy `"app"` blob ([`Self::sync_apps`]) is not touched. Returns
    /// the records.
    ///
    /// The records carry the account id the provider was connected with
    /// (`origin.accountId`), which is also the account the pruning is scoped
    /// to.
    ///
    /// # Errors
    /// [`StackError::Unsupported`] when the provider is not a store; else what
    /// [`Stores::apps`] returns, or [`StackError::Decode`] if a record fails to
    /// serialize. Nothing is deleted on an error.
    pub async fn sync_store_apps(&self) -> Result<Vec<StoreApp>, StackError> {
        crate::audit::scope::operation(
            self.provider.audit_target(),
            "sync.sync_store_apps",
            async {
                let stores = self.stores()?;
                let records = stores.apps().await?;
                self.persist(&stores, &records, PruneScope::Account)?;
                Ok(records)
            },
        )
        .await
    }

    /// Fetches the releases of each app in `app_external_ids` (the
    /// `origin.externalId` of a [`StoreApp`]) and persists them as
    /// `stores.release`, pruning per app (see [`Self::sync_store_apps`]).
    ///
    /// Apps are synced one after the other; on the first failing app the
    /// call returns its error, and the apps before it stay synced.
    ///
    /// # Errors
    /// As [`Self::sync_store_apps`], with [`Stores::releases`].
    pub async fn sync_store_releases(
        &self,
        app_external_ids: Vec<String>,
    ) -> Result<Vec<StoreRelease>, StackError> {
        crate::audit::scope::operation(
            self.provider.audit_target(),
            "sync.sync_store_releases",
            self.sync_per_app(app_external_ids, |stores, app| async move {
                stores.releases(app).await
            }),
        )
        .await
    }

    /// Fetches the builds of each app and persists them as `stores.build`
    /// (see [`Self::sync_store_releases`]).
    ///
    /// # Errors
    /// As [`Self::sync_store_releases`], with [`Stores::builds`].
    pub async fn sync_store_builds(
        &self,
        app_external_ids: Vec<String>,
    ) -> Result<Vec<StoreBuild>, StackError> {
        crate::audit::scope::operation(
            self.provider.audit_target(),
            "sync.sync_store_builds",
            self.sync_per_app(app_external_ids, |stores, app| async move {
                stores.builds(app).await
            }),
        )
        .await
    }

    /// Fetches the tester groups of each app and persists them as
    /// `stores.tester_group` (see [`Self::sync_store_releases`]).
    ///
    /// # Errors
    /// As [`Self::sync_store_releases`], with [`Stores::tester_groups`].
    pub async fn sync_store_tester_groups(
        &self,
        app_external_ids: Vec<String>,
    ) -> Result<Vec<TesterGroup>, StackError> {
        crate::audit::scope::operation(
            self.provider.audit_target(),
            "sync.sync_store_tester_groups",
            self.sync_per_app(app_external_ids, |stores, app| async move {
                stores.tester_groups(app).await
            }),
        )
        .await
    }

    /// Fetches the releases AND the tester groups of each app in one read
    /// per app where the store allows it, and persists them as
    /// `stores.release` and `stores.tester_group`, each type pruned per app
    /// (see [`Self::sync_store_releases`]). Google Play reads each app's
    /// tracks through ONE throwaway edit instead of the two that
    /// [`Self::sync_store_releases`] + [`Self::sync_store_tester_groups`]
    /// open (every edit insert cancels the other open edits of the service
    /// account). App Store Connect reads both as the separate methods do.
    ///
    /// # Errors
    /// As [`Self::sync_store_releases`], with
    /// [`Stores::releases_and_tester_groups`]. For a failing app nothing of
    /// that app is persisted.
    pub async fn sync_store_releases_and_tester_groups(
        &self,
        app_external_ids: Vec<String>,
    ) -> Result<StoreReleasesAndTesterGroups, StackError> {
        crate::audit::scope::operation(
            self.provider.audit_target(),
            "sync.sync_store_releases_and_tester_groups",
            async {
                let stores = self.stores()?;
                let mut all = StoreReleasesAndTesterGroups {
                    releases: Vec::new(),
                    tester_groups: Vec::new(),
                };
                for app in app_external_ids {
                    let both = stores.releases_and_tester_groups(app.clone()).await?;
                    self.persist(&stores, &both.releases, PruneScope::App(&app))?;
                    self.persist(&stores, &both.tester_groups, PruneScope::App(&app))?;
                    all.releases.extend(both.releases);
                    all.tester_groups.extend(both.tester_groups);
                }
                Ok(all)
            },
        )
        .await
    }

    /// Fetches the current listings of each app (for App Store Connect, one
    /// version per platform: the newest live version by `createdDate`, else
    /// the newest version) and persists them as `stores.listing` (see
    /// [`Self::sync_store_releases`]).
    ///
    /// # Errors
    /// As [`Self::sync_store_releases`], with [`Stores::listings`].
    pub async fn sync_store_listings(
        &self,
        app_external_ids: Vec<String>,
    ) -> Result<Vec<StoreListing>, StackError> {
        crate::audit::scope::operation(
            self.provider.audit_target(),
            "sync.sync_store_listings",
            self.sync_per_app(app_external_ids, |stores, app| async move {
                stores.listings(app, None).await
            }),
        )
        .await
    }

    /// Fetches the users of the account and persists them as
    /// `stores.team_member`, pruning per account. `developer_id` is the
    /// Google Play developer account id (required there, ignored by App Store
    /// Connect).
    ///
    /// # Errors
    /// As [`Self::sync_store_apps`], with [`Stores::team`].
    pub async fn sync_store_team(
        &self,
        developer_id: Option<String>,
    ) -> Result<Vec<TeamMember>, StackError> {
        crate::audit::scope::operation(
            self.provider.audit_target(),
            "sync.sync_store_team",
            async {
                let stores = self.stores()?;
                let records = stores.team(developer_id).await?;
                self.persist(&stores, &records, PruneScope::Account)?;
                Ok(records)
            },
        )
        .await
    }
}

impl SyncService {
    /// The provider's Stores facet.
    fn stores(&self) -> Result<Arc<Stores>, StackError> {
        self.provider
            .stores()
            .ok_or_else(|| StackError::unsupported("this provider has no Stores category"))
    }

    /// Persists `records` for the Stores handle's account (see
    /// [`stores_sync::persist`]).
    fn persist<R: StoreRecord>(
        &self,
        stores: &Stores,
        records: &[R],
        scope: PruneScope<'_>,
    ) -> Result<(), StackError> {
        stores_sync::persist(self.store.as_ref(), &stores.account_id(), records, scope)
    }

    /// Fetches and persists one per-app record type, app by app.
    async fn sync_per_app<R, F, Fut>(
        &self,
        app_external_ids: Vec<String>,
        fetch: F,
    ) -> Result<Vec<R>, StackError>
    where
        R: StoreRecord,
        F: Fn(Arc<Stores>, String) -> Fut,
        Fut: Future<Output = Result<Vec<R>, StackError>>,
    {
        let stores = self.stores()?;
        let mut all = Vec::new();
        for app in app_external_ids {
            let records = fetch(Arc::clone(&stores), app.clone()).await?;
            self.persist(&stores, &records, PruneScope::App(&app))?;
            all.extend(records);
        }
        Ok(all)
    }
}

impl SyncService {
    /// [`Self::sync_apps`], inside its audit operation.
    async fn sync_apps_audited(&self) -> Result<Vec<AppInfo>, StackError> {
        let apps = self.provider.fetch_apps().await?;
        for app in &apps {
            let blob = AppBlob {
                id: &app.id,
                name: &app.name,
                bundle_id: &app.bundle_id,
                platform: app.platform.as_deref(),
                account_id: &self.account_id,
            };
            let json = serde_json::to_string(&blob)
                .map_err(|e| StackError::decode(format!("serialize app {}: {e}", app.id)))?;
            self.store
                .save(BLOB_TYPE_APP.to_string(), app.id.clone(), json);
        }
        Ok(apps)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;
    use crate::service::kind::ServiceKind;
    use crate::service::provider::{Capability, ProviderImpl};

    /// In-memory [`BlobStore`] backed by a `Mutex<HashMap>`, so tests can assert
    /// exactly what the sync loop persisted with no host involvement.
    #[derive(Default)]
    struct InMemoryStore {
        blobs: Mutex<HashMap<(String, String), String>>,
    }

    impl BlobStore for InMemoryStore {
        fn save(&self, type_name: String, id: String, json: String) {
            self.blobs.lock().unwrap().insert((type_name, id), json);
        }

        fn fetch(&self, type_name: String, id: String) -> Option<String> {
            self.blobs.lock().unwrap().get(&(type_name, id)).cloned()
        }

        fn fetch_all(&self, type_name: String) -> Vec<String> {
            self.blobs
                .lock()
                .unwrap()
                .iter()
                .filter(|((t, _), _)| *t == type_name)
                .map(|(_, json)| json.clone())
                .collect()
        }

        fn delete(&self, type_name: String, id: String) {
            self.blobs.lock().unwrap().remove(&(type_name, id));
        }
    }

    /// A [`ProviderImpl`] that returns canned apps with no network, so the sync
    /// loop can be driven deterministically.
    struct FakeProvider {
        apps: Vec<AppInfo>,
    }

    #[async_trait]
    impl ProviderImpl for FakeProvider {
        fn kind(&self) -> ServiceKind {
            ServiceKind::AppStoreConnect
        }

        fn capabilities(&self) -> Vec<Capability> {
            vec![Capability::Apps]
        }

        async fn validate(&self) -> Result<(), StackError> {
            Ok(())
        }

        async fn fetch_apps(&self) -> Result<Vec<AppInfo>, StackError> {
            Ok(self.apps.clone())
        }
    }

    fn app(id: &str, name: &str, bundle_id: &str) -> AppInfo {
        AppInfo {
            id: id.to_string(),
            name: name.to_string(),
            bundle_id: bundle_id.to_string(),
            platform: Some("IOS".to_string()),
        }
    }

    const ACCOUNT_ID: &str = "acct-1";

    fn service_with(apps: Vec<AppInfo>) -> (Arc<SyncService>, Arc<InMemoryStore>) {
        let provider = Provider::new(Box::new(FakeProvider { apps }), ACCOUNT_ID);
        let store = Arc::new(InMemoryStore::default());
        let svc = SyncService::new(provider, store.clone(), ACCOUNT_ID.to_string());
        (svc, store)
    }

    #[tokio::test]
    async fn returns_fetched_apps_and_persists_each_keyed_by_id() {
        let apps = vec![app("1", "Foo", "com.foo"), app("2", "Bar", "com.bar")];
        let (svc, store) = service_with(apps.clone());

        let returned = svc.sync_apps().await.expect("sync should succeed");

        // The host drives enrichment from the returned list without re-fetching.
        assert_eq!(returned, apps);
        assert_eq!(store.fetch_all(BLOB_TYPE_APP.to_string()).len(), 2);

        // Keyed by the bare app id, not a composite "<accountId>.<appId>".
        assert!(store
            .fetch(BLOB_TYPE_APP.to_string(), "acct-1.1".to_string())
            .is_none());
        let blob = store
            .fetch(BLOB_TYPE_APP.to_string(), "1".to_string())
            .expect("app 1 should be persisted");

        // The persisted JSON uses the iOS-facing camelCase contract and carries
        // the owning account id.
        assert!(blob.contains("\"bundleId\":\"com.foo\""));
        assert!(blob.contains("\"accountId\":\"acct-1\""));
        assert!(!blob.contains("bundle_id"));
        assert!(!blob.contains("account_id"));
    }

    #[tokio::test]
    async fn persisted_blob_has_exactly_the_appmodel_base_fields() {
        let (svc, store) = service_with(vec![app("42", "Answer", "com.answer")]);

        svc.sync_apps().await.expect("sync should succeed");

        let blob = store
            .fetch(BLOB_TYPE_APP.to_string(), "42".to_string())
            .expect("app 42 should be persisted");
        let value: serde_json::Value =
            serde_json::from_str(&blob).expect("blob should be valid JSON");
        let obj = value.as_object().expect("blob should be a JSON object");

        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["accountId", "bundleId", "id", "name", "platform"]);

        assert_eq!(obj["id"], "42");
        assert_eq!(obj["name"], "Answer");
        assert_eq!(obj["bundleId"], "com.answer");
        assert_eq!(obj["platform"], "IOS");
        assert_eq!(obj["accountId"], "acct-1");
    }

    #[tokio::test]
    async fn upsert_replaces_existing_blob_for_same_id() {
        // Second pass with a renamed app under the same id must overwrite, not
        // duplicate.
        let (svc1, store) = service_with(vec![app("1", "Old", "com.app")]);
        svc1.sync_apps().await.expect("first sync should succeed");

        let provider = Provider::new(
            Box::new(FakeProvider {
                apps: vec![app("1", "New", "com.app")],
            }),
            ACCOUNT_ID,
        );
        let svc2 = SyncService::new(provider, store.clone(), ACCOUNT_ID.to_string());
        let returned = svc2.sync_apps().await.expect("second sync should succeed");

        assert_eq!(returned.len(), 1);
        assert_eq!(store.fetch_all(BLOB_TYPE_APP.to_string()).len(), 1);
        let blob = store
            .fetch(BLOB_TYPE_APP.to_string(), "1".to_string())
            .expect("app 1 should be persisted");
        assert!(blob.contains("\"name\":\"New\""));
    }

    #[tokio::test]
    async fn empty_provider_persists_nothing() {
        let (svc, store) = service_with(vec![]);

        let returned = svc.sync_apps().await.expect("sync should succeed");

        assert!(returned.is_empty());
        assert!(store.fetch_all(BLOB_TYPE_APP.to_string()).is_empty());
    }
}

/// The `sync_store_*` methods end to end over a fake store, plus the golden
/// blob JSON of every Stores type (the contract the host decodes).
#[cfg(test)]
mod stores_tests {
    use std::collections::HashMap;

    use async_trait::async_trait;
    use serde_json::json;

    use super::*;
    use crate::domain::stores::{
        blob_type, AppAccess, BuildState, MemberState, ReleaseChannel, ReleaseStatus, Rollout,
        StoreAppDetails, StoreBuildDetails, StoreCapability, StoreListingDetails, StorePlatform,
        StoreProvider, StoreRecordOrigin, StoreReleaseDetails, TeamMemberDetails, TeamRole,
        TesterGroupDetails, TestingLevel, STORES_SCHEMA_VERSION,
    };
    use crate::domain::{CountryTargetingInfo, PlayGrantInfo};
    use crate::service::capabilities::stores::StoresImpl;
    use crate::service::kind::ServiceKind;
    use crate::service::provider::{Capability, ProviderImpl};
    use crate::service::stores_sync::tests::MemoryStore;

    const ACCT: &str = "6F1C2A4E-0000-4000-8000-000000000001";

    fn origin(provider: StoreProvider, external_id: &str) -> StoreRecordOrigin {
        StoreRecordOrigin::new(ACCT, provider, external_id)
    }

    fn store_app() -> StoreApp {
        let origin = origin(StoreProvider::Apple, "1234567890");
        StoreApp {
            id: origin.record_id(),
            origin,
            schema_version: STORES_SCHEMA_VERSION,
            name: "Acme".into(),
            identifier: "com.acme.app".into(),
            platforms: vec![],
            details: Some(StoreAppDetails::AppStore { raw_platform: None }),
        }
    }

    fn store_release() -> StoreRelease {
        let origin = origin(StoreProvider::GooglePlay, "com.acme.app/production/41,42");
        StoreRelease {
            id: origin.record_id(),
            origin,
            schema_version: STORES_SCHEMA_VERSION,
            app_external_id: "com.acme.app".into(),
            version_name: Some("2.6.0".into()),
            build_numbers: vec!["41".into(), "42".into()],
            channel: ReleaseChannel::Production,
            status: ReleaseStatus::RollingOut,
            rollout: Some(Rollout {
                fraction: Some(0.2),
                is_paused: false,
                phase: None,
            }),
            release_notes: HashMap::from([
                ("pt-BR".to_string(), "Correções".to_string()),
                ("en-US".to_string(), "Fixes".to_string()),
            ]),
            platform: Some(StorePlatform::Android),
            created_at: None,
            details: Some(StoreReleaseDetails::GooglePlay {
                track: "production".into(),
                raw_status: Some("inProgress".into()),
                raw_lifecycle_state: Some("RELEASE_LIFECYCLE_STATE_PUBLISHED".into()),
                in_app_update_priority: Some(3),
                country_targeting: Some(CountryTargetingInfo {
                    countries: vec!["BR".into()],
                    include_rest_of_world: false,
                }),
            }),
        }
    }

    fn store_build() -> StoreBuild {
        let origin = origin(StoreProvider::Apple, "b-1");
        StoreBuild {
            id: origin.record_id(),
            origin,
            schema_version: STORES_SCHEMA_VERSION,
            app_external_id: "1234567890".into(),
            build_number: "42".into(),
            version_name: Some("2.6.0".into()),
            platform: Some(StorePlatform::Ios),
            uploaded_at: Some("2026-12-01T10:00:00Z".into()),
            expires_at: Some("2027-03-01T10:00:00Z".into()),
            state: BuildState::Valid,
            icon_url: Some("https://example.com/icon.png".into()),
            details: Some(StoreBuildDetails::AppStore {
                raw_processing_state: Some("VALID".into()),
                expired: Some(false),
                min_os_version: Some("17.0".into()),
                external_build_state: Some("READY_FOR_BETA_TESTING".into()),
                internal_build_state: Some("IN_BETA_TESTING".into()),
                beta_review_state: None,
                build_audience_type: Some("APP_STORE_ELIGIBLE".into()),
                uses_non_exempt_encryption: Some(false),
            }),
        }
    }

    fn team_member() -> TeamMember {
        let origin = origin(StoreProvider::GooglePlay, "dev@acme.com");
        TeamMember {
            id: origin.record_id(),
            origin,
            schema_version: STORES_SCHEMA_VERSION,
            email: Some("dev@acme.com".into()),
            name: None,
            roles: vec![TeamRole::Developer, TeamRole::Support],
            app_access: AppAccess::Apps {
                app_external_ids: vec!["com.acme.app".into()],
            },
            state: MemberState::Active,
            expires_at: None,
            details: Some(TeamMemberDetails::GooglePlay {
                raw_access_state: Some("ACCESS_GRANTED".into()),
                developer_account_permissions: vec![],
                grants: vec![PlayGrantInfo {
                    package_name: "com.acme.app".into(),
                    app_level_permissions: vec![
                        "CAN_MANAGE_TRACK_APKS".into(),
                        "CAN_REPLY_TO_REVIEWS".into(),
                    ],
                }],
                partial: false,
            }),
        }
    }

    fn tester_group() -> TesterGroup {
        let origin = origin(StoreProvider::Apple, "g-1");
        TesterGroup {
            id: origin.record_id(),
            origin,
            schema_version: STORES_SCHEMA_VERSION,
            app_external_id: "1234567890".into(),
            name: "Public beta".into(),
            level: TestingLevel::Open,
            tester_count: None,
            public_link: Some("https://testflight.apple.com/join/abc".into()),
            created_at: Some("2026-11-01T00:00:00Z".into()),
            details: Some(TesterGroupDetails::AppStore {
                is_internal_group: Some(false),
                has_access_to_all_builds: None,
                public_link_enabled: Some(true),
                feedback_enabled: Some(true),
            }),
        }
    }

    fn store_listing() -> StoreListing {
        let origin = origin(StoreProvider::Apple, "1234567890/v-1/en-US");
        StoreListing {
            id: origin.record_id(),
            origin,
            schema_version: STORES_SCHEMA_VERSION,
            app_external_id: "1234567890".into(),
            release_external_id: Some("v-1".into()),
            locale: "en-US".into(),
            title: Some("Acme".into()),
            subtitle: Some("Ship faster".into()),
            description: Some("The app.".into()),
            keywords: Some("ship,store".into()),
            whats_new: Some("Fixes".into()),
            promotional_text: Some("New!".into()),
            marketing_url: Some("https://acme.com".into()),
            support_url: Some("https://acme.com/help".into()),
            details: Some(StoreListingDetails::AppStore {
                version_localization_id: Some("vl-1".into()),
                app_info_localization_id: Some("ail-1".into()),
                privacy_policy_url: Some("https://acme.com/privacy".into()),
            }),
        }
    }

    /// A [`StoresImpl`] that returns the canned records above (re-stamped
    /// with the caller's account id) and filters per-app ones by app.
    #[derive(Clone, Default)]
    struct FakeStores {
        apps: Vec<StoreApp>,
        releases: Vec<StoreRelease>,
        builds: Vec<StoreBuild>,
        team: Vec<TeamMember>,
        groups: Vec<TesterGroup>,
        listings: Vec<StoreListing>,
    }

    #[async_trait]
    impl StoresImpl for FakeStores {
        fn provider(&self) -> StoreProvider {
            StoreProvider::Apple
        }

        fn capabilities(&self) -> Vec<StoreCapability> {
            vec![StoreCapability::Apps]
        }

        async fn apps(&self, _account_id: &str) -> Result<Vec<StoreApp>, StackError> {
            Ok(self.apps.clone())
        }

        async fn releases(
            &self,
            _account_id: &str,
            app: &str,
        ) -> Result<Vec<StoreRelease>, StackError> {
            if app == "missing" {
                return Err(StackError::Http {
                    status: 404,
                    message: "no app".into(),
                });
            }
            Ok(self
                .releases
                .iter()
                .filter(|r| r.app_external_id == app)
                .cloned()
                .collect())
        }

        async fn builds(
            &self,
            _account_id: &str,
            app: &str,
        ) -> Result<Vec<StoreBuild>, StackError> {
            Ok(self
                .builds
                .iter()
                .filter(|r| r.app_external_id == app)
                .cloned()
                .collect())
        }

        async fn team(
            &self,
            _account_id: &str,
            _developer_id: Option<&str>,
        ) -> Result<Vec<TeamMember>, StackError> {
            Ok(self.team.clone())
        }

        async fn tester_groups(
            &self,
            _account_id: &str,
            app: &str,
        ) -> Result<Vec<TesterGroup>, StackError> {
            Ok(self
                .groups
                .iter()
                .filter(|r| r.app_external_id == app)
                .cloned()
                .collect())
        }

        async fn listings(
            &self,
            _account_id: &str,
            app: &str,
            _release: Option<&str>,
        ) -> Result<Vec<StoreListing>, StackError> {
            Ok(self
                .listings
                .iter()
                .filter(|r| r.app_external_id == app)
                .cloned()
                .collect())
        }
    }

    struct StoreProviderFake {
        stores: Option<FakeStores>,
    }

    #[async_trait]
    impl ProviderImpl for StoreProviderFake {
        fn kind(&self) -> ServiceKind {
            ServiceKind::AppStoreConnect
        }

        fn capabilities(&self) -> Vec<Capability> {
            vec![Capability::Apps]
        }

        async fn validate(&self) -> Result<(), StackError> {
            Ok(())
        }

        async fn fetch_apps(&self) -> Result<Vec<AppInfo>, StackError> {
            Ok(vec![])
        }

        fn stores(&self) -> Option<Box<dyn StoresImpl>> {
            self.stores
                .clone()
                .map(|s| Box::new(s) as Box<dyn StoresImpl>)
        }
    }

    fn service(stores: Option<FakeStores>, store: Arc<MemoryStore>) -> Arc<SyncService> {
        let provider = Provider::new(Box::new(StoreProviderFake { stores }), ACCT);
        SyncService::new(provider, store, ACCT.to_string())
    }

    fn blob(store: &MemoryStore, type_name: &str, id: &str) -> serde_json::Value {
        serde_json::from_str(&store.get(type_name, id).expect("blob saved")).unwrap()
    }

    fn everything() -> FakeStores {
        FakeStores {
            apps: vec![store_app()],
            releases: vec![store_release()],
            builds: vec![store_build()],
            team: vec![team_member()],
            groups: vec![tester_group()],
            listings: vec![store_listing()],
        }
    }

    async fn sync_everything(store: &Arc<MemoryStore>) {
        let svc = service(Some(everything()), store.clone());
        svc.sync_store_apps().await.unwrap();
        svc.sync_store_releases(vec!["com.acme.app".into()])
            .await
            .unwrap();
        svc.sync_store_builds(vec!["1234567890".into()])
            .await
            .unwrap();
        svc.sync_store_team(None).await.unwrap();
        svc.sync_store_tester_groups(vec!["1234567890".into()])
            .await
            .unwrap();
        svc.sync_store_listings(vec!["1234567890".into()])
            .await
            .unwrap();
    }

    // --- Golden JSON, one per blob type. ---

    #[tokio::test]
    async fn golden_store_app() {
        let store = Arc::new(MemoryStore::default());
        sync_everything(&store).await;
        assert_eq!(
            blob(&store, blob_type::APP, &format!("{ACCT}.1234567890")),
            json!({
                "id": "6F1C2A4E-0000-4000-8000-000000000001.1234567890",
                "origin": {
                    "accountId": "6F1C2A4E-0000-4000-8000-000000000001",
                    "provider": "apple",
                    "externalId": "1234567890"
                },
                "schemaVersion": 1,
                "name": "Acme",
                "identifier": "com.acme.app",
                "platforms": [],
                "details": {"appStore": {"rawPlatform": null}}
            })
        );
    }

    #[tokio::test]
    async fn golden_store_release() {
        let store = Arc::new(MemoryStore::default());
        sync_everything(&store).await;
        let id = format!("{ACCT}.com.acme.app/production/41,42");
        assert_eq!(
            blob(&store, blob_type::RELEASE, &id),
            json!({
                "id": id,
                "origin": {
                    "accountId": ACCT,
                    "provider": "googlePlay",
                    "externalId": "com.acme.app/production/41,42"
                },
                "schemaVersion": 1,
                "appExternalId": "com.acme.app",
                "versionName": "2.6.0",
                "buildNumbers": ["41", "42"],
                "channel": {"kind": "production"},
                "status": "rollingOut",
                "rollout": {"fraction": 0.2, "isPaused": false, "phase": null},
                "releaseNotes": {"en-US": "Fixes", "pt-BR": "Correções"},
                "platform": "android",
                "createdAt": null,
                "details": {"googlePlay": {
                    "track": "production",
                    "rawStatus": "inProgress",
                    "rawLifecycleState": "RELEASE_LIFECYCLE_STATE_PUBLISHED",
                    "inAppUpdatePriority": 3,
                    "countryTargeting": {"countries": ["BR"], "includeRestOfWorld": false}
                }}
            })
        );
        // Keys of the notes map are written sorted.
        let raw = store.get(blob_type::RELEASE, &id).unwrap();
        assert!(raw.contains(r#""releaseNotes":{"en-US":"Fixes","pt-BR":"Correções"}"#));
    }

    #[tokio::test]
    async fn golden_testing_channel() {
        let mut release = store_release();
        release.channel = ReleaseChannel::Testing {
            level: TestingLevel::Internal,
            name: "internal".into(),
        };
        let value = serde_json::to_value(&release).unwrap();
        assert_eq!(
            value["channel"],
            json!({"kind": "testing", "level": "internal", "name": "internal"})
        );
    }

    #[tokio::test]
    async fn golden_store_build() {
        let store = Arc::new(MemoryStore::default());
        sync_everything(&store).await;
        assert_eq!(
            blob(&store, blob_type::BUILD, &format!("{ACCT}.b-1")),
            json!({
                "id": format!("{ACCT}.b-1"),
                "origin": {"accountId": ACCT, "provider": "apple", "externalId": "b-1"},
                "schemaVersion": 1,
                "appExternalId": "1234567890",
                "buildNumber": "42",
                "versionName": "2.6.0",
                "platform": "ios",
                "uploadedAt": "2026-12-01T10:00:00Z",
                "expiresAt": "2027-03-01T10:00:00Z",
                "state": "valid",
                "iconUrl": "https://example.com/icon.png",
                "details": {"appStore": {
                    "rawProcessingState": "VALID",
                    "expired": false,
                    "minOsVersion": "17.0",
                    "externalBuildState": "READY_FOR_BETA_TESTING",
                    "internalBuildState": "IN_BETA_TESTING",
                    "betaReviewState": null,
                    "buildAudienceType": "APP_STORE_ELIGIBLE",
                    "usesNonExemptEncryption": false
                }}
            })
        );
    }

    #[tokio::test]
    async fn golden_team_member() {
        let store = Arc::new(MemoryStore::default());
        sync_everything(&store).await;
        assert_eq!(
            blob(
                &store,
                blob_type::TEAM_MEMBER,
                &format!("{ACCT}.dev@acme.com")
            ),
            json!({
                "id": format!("{ACCT}.dev@acme.com"),
                "origin": {"accountId": ACCT, "provider": "googlePlay", "externalId": "dev@acme.com"},
                "schemaVersion": 1,
                "email": "dev@acme.com",
                "name": null,
                "roles": ["developer", "support"],
                "appAccess": {"kind": "apps", "appExternalIds": ["com.acme.app"]},
                "state": "active",
                "expiresAt": null,
                "details": {"googlePlay": {
                    "rawAccessState": "ACCESS_GRANTED",
                    "developerAccountPermissions": [],
                    "grants": [{
                        "packageName": "com.acme.app",
                        "appLevelPermissions": ["CAN_MANAGE_TRACK_APKS", "CAN_REPLY_TO_REVIEWS"]
                    }],
                    "partial": false
                }}
            })
        );
    }

    #[tokio::test]
    async fn golden_tester_group() {
        let store = Arc::new(MemoryStore::default());
        sync_everything(&store).await;
        assert_eq!(
            blob(&store, blob_type::TESTER_GROUP, &format!("{ACCT}.g-1")),
            json!({
                "id": format!("{ACCT}.g-1"),
                "origin": {"accountId": ACCT, "provider": "apple", "externalId": "g-1"},
                "schemaVersion": 1,
                "appExternalId": "1234567890",
                "name": "Public beta",
                "level": "open",
                "testerCount": null,
                "publicLink": "https://testflight.apple.com/join/abc",
                "createdAt": "2026-11-01T00:00:00Z",
                "details": {"appStore": {
                    "isInternalGroup": false,
                    "hasAccessToAllBuilds": null,
                    "publicLinkEnabled": true,
                    "feedbackEnabled": true
                }}
            })
        );
    }

    #[tokio::test]
    async fn golden_store_listing() {
        let store = Arc::new(MemoryStore::default());
        sync_everything(&store).await;
        assert_eq!(
            blob(
                &store,
                blob_type::LISTING,
                &format!("{ACCT}.1234567890/v-1/en-US")
            ),
            json!({
                "id": format!("{ACCT}.1234567890/v-1/en-US"),
                "origin": {"accountId": ACCT, "provider": "apple", "externalId": "1234567890/v-1/en-US"},
                "schemaVersion": 1,
                "appExternalId": "1234567890",
                "releaseExternalId": "v-1",
                "locale": "en-US",
                "title": "Acme",
                "subtitle": "Ship faster",
                "description": "The app.",
                "keywords": "ship,store",
                "whatsNew": "Fixes",
                "promotionalText": "New!",
                "marketingUrl": "https://acme.com",
                "supportUrl": "https://acme.com/help",
                "details": {"appStore": {
                    "versionLocalizationId": "vl-1",
                    "appInfoLocalizationId": "ail-1",
                    "privacyPolicyUrl": "https://acme.com/privacy"
                }}
            })
        );
    }

    #[tokio::test]
    async fn every_blob_round_trips_into_its_record() {
        let store = Arc::new(MemoryStore::default());
        sync_everything(&store).await;
        let raw = |t: &str| store.fetch_all(t.to_string()).pop().unwrap();
        assert_eq!(
            serde_json::from_str::<StoreApp>(&raw(blob_type::APP)).unwrap(),
            store_app()
        );
        assert_eq!(
            serde_json::from_str::<StoreRelease>(&raw(blob_type::RELEASE)).unwrap(),
            store_release()
        );
        assert_eq!(
            serde_json::from_str::<StoreBuild>(&raw(blob_type::BUILD)).unwrap(),
            store_build()
        );
        assert_eq!(
            serde_json::from_str::<TeamMember>(&raw(blob_type::TEAM_MEMBER)).unwrap(),
            team_member()
        );
        assert_eq!(
            serde_json::from_str::<TesterGroup>(&raw(blob_type::TESTER_GROUP)).unwrap(),
            tester_group()
        );
        assert_eq!(
            serde_json::from_str::<StoreListing>(&raw(blob_type::LISTING)).unwrap(),
            store_listing()
        );
    }

    // --- Sync behaviour ---

    #[tokio::test]
    async fn store_sync_leaves_the_legacy_app_blob_alone() {
        let store = Arc::new(MemoryStore::default());
        store.save(BLOB_TYPE_APP.into(), "1".into(), "{}".into());
        sync_everything(&store).await;
        assert_eq!(store.ids(BLOB_TYPE_APP), ["1"]);
    }

    #[tokio::test]
    async fn stale_store_apps_are_deleted_for_this_account_only() {
        let store = Arc::new(MemoryStore::default());
        let mut other_account = store_app();
        other_account.origin.account_id = "other".into();
        other_account.id = other_account.origin.record_id();
        let mut stale = store_app();
        stale.origin.external_id = "999".into();
        stale.id = stale.origin.record_id();
        for app in [&other_account, &stale] {
            store.save(
                blob_type::APP.into(),
                app.id.clone(),
                serde_json::to_string(app).unwrap(),
            );
        }

        let returned = service(Some(everything()), store.clone())
            .sync_store_apps()
            .await
            .unwrap();

        assert_eq!(returned, [store_app()]);
        assert_eq!(
            store.ids(blob_type::APP),
            [format!("{ACCT}.1234567890"), "other.1234567890".to_string()]
        );
    }

    #[tokio::test]
    async fn per_app_sync_prunes_only_the_synced_apps() {
        let store = Arc::new(MemoryStore::default());
        let mut release_b = store_release();
        release_b.app_external_id = "com.other".into();
        release_b.origin.external_id = "com.other/production/1".into();
        release_b.id = release_b.origin.record_id();
        let svc = service(
            Some(FakeStores {
                releases: vec![store_release(), release_b.clone()],
                ..Default::default()
            }),
            store.clone(),
        );
        svc.sync_store_releases(vec!["com.acme.app".into(), "com.other".into()])
            .await
            .unwrap();
        assert_eq!(store.ids(blob_type::RELEASE).len(), 2);

        // A run for com.acme.app alone, whose release is gone, keeps com.other.
        let svc = service(
            Some(FakeStores {
                releases: vec![release_b.clone()],
                ..Default::default()
            }),
            store.clone(),
        );
        let returned = svc
            .sync_store_releases(vec!["com.acme.app".into()])
            .await
            .unwrap();
        assert!(returned.is_empty());
        assert_eq!(store.ids(blob_type::RELEASE), [release_b.id]);
    }

    /// The combined sync writes both types (each pruned per app, per type)
    /// and returns the same records as the two separate syncs.
    #[tokio::test]
    async fn releases_and_tester_groups_sync_persists_both_types() {
        let store = Arc::new(MemoryStore::default());
        let mut stale_group = tester_group();
        stale_group.origin.external_id = "g-stale".into();
        stale_group.id = stale_group.origin.record_id();
        stale_group.app_external_id = "com.acme.app".into();
        let mut group = tester_group();
        group.app_external_id = "com.acme.app".into();
        store.save(
            blob_type::TESTER_GROUP.into(),
            stale_group.id.clone(),
            serde_json::to_string(&stale_group).unwrap(),
        );
        let svc = service(
            Some(FakeStores {
                releases: vec![store_release()],
                groups: vec![group.clone()],
                ..Default::default()
            }),
            store.clone(),
        );

        let both = svc
            .sync_store_releases_and_tester_groups(vec!["com.acme.app".into()])
            .await
            .unwrap();

        assert_eq!(both.releases, [store_release()]);
        assert_eq!(both.tester_groups, [group.clone()]);
        assert_eq!(store.ids(blob_type::RELEASE), [store_release().id]);
        assert_eq!(store.ids(blob_type::TESTER_GROUP), [group.id]);
        assert_eq!(
            *store.deleted.lock().unwrap(),
            [(blob_type::TESTER_GROUP.to_string(), stale_group.id)]
        );
    }

    #[tokio::test]
    async fn failing_app_stops_the_run_after_the_apps_before_it() {
        let store = Arc::new(MemoryStore::default());
        let svc = service(Some(everything()), store.clone());
        let err = svc
            .sync_store_releases(vec!["com.acme.app".into(), "missing".into()])
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
        assert_eq!(store.ids(blob_type::RELEASE).len(), 1);
    }

    #[tokio::test]
    async fn provider_without_stores_is_unsupported() {
        let store = Arc::new(MemoryStore::default());
        let svc = service(None, store.clone());
        assert!(matches!(
            svc.sync_store_apps().await,
            Err(StackError::Unsupported { .. })
        ));
        assert!(matches!(
            svc.sync_store_builds(vec!["x".into()]).await,
            Err(StackError::Unsupported { .. })
        ));
        assert!(store.ids(blob_type::APP).is_empty());
    }

    #[tokio::test]
    async fn provider_stores_handle_carries_the_account_id() {
        let provider = Provider::new(
            Box::new(StoreProviderFake {
                stores: Some(FakeStores::default()),
            }),
            ACCT,
        );
        let stores = provider.stores().expect("stores facet");
        assert_eq!(stores.account_id(), ACCT);
        assert_eq!(stores.provider(), StoreProvider::Apple);
        assert_eq!(stores.capabilities(), [StoreCapability::Apps]);
    }
}
