//! App Store Connect implementation of the Stores category facet
//! ([`StoresImpl`]): reads through a narrow [`AppStoreSource`] and normalizes
//! with [`super::normalize`].

use std::sync::Arc;

use async_trait::async_trait;

use super::client::{AppInfoListing, AppStoreClient};
use super::normalize;
use crate::domain::stores::{
    StoreApp, StoreBuild, StoreCapability, StoreListing, StoreProvider, StoreRelease, TeamMember,
    TesterGroup,
};
use crate::domain::{
    AppInfo, AppStoreLocalizationInfo, AppStoreVersionInfo, BetaGroupInfo, BuildInfo,
    PhasedReleaseInfo, UserInfo,
};
use crate::error::StackError;
use crate::service::capabilities::stores::StoresImpl;

/// The page size of the Stores reads per app. Versions: ONE page of 50
/// (sorted locally, newest first). Builds: ONE page of 50, newest first by
/// upload date (`links.next` is not followed). Beta groups: pages of 50,
/// every page followed.
const PAGE_LIMIT: u32 = 50;

/// The App Store Connect reads the Stores facet needs. Kept narrow so the
/// orchestration in [`AppStoreStores`] is testable without HTTP.
#[async_trait]
pub(crate) trait AppStoreSource: Send + Sync {
    async fn apps(&self) -> Result<Vec<AppInfo>, StackError>;
    async fn versions(&self, app_id: &str) -> Result<Vec<AppStoreVersionInfo>, StackError>;
    async fn phased_release(
        &self,
        version_id: &str,
    ) -> Result<Option<PhasedReleaseInfo>, StackError>;
    async fn version_localizations(
        &self,
        version_id: &str,
    ) -> Result<Vec<AppStoreLocalizationInfo>, StackError>;
    /// Every app info (live / editable) with its localizations, one request.
    async fn app_infos(&self, app_id: &str) -> Result<Vec<AppInfoListing>, StackError>;
    /// One page: the newest [`PAGE_LIMIT`] builds.
    async fn builds(&self, app_id: &str) -> Result<Vec<BuildInfo>, StackError>;
    /// Every page.
    async fn users(&self) -> Result<Vec<UserInfo>, StackError>;
    async fn visible_apps(&self, user_id: &str) -> Result<Vec<String>, StackError>;
    async fn beta_groups(&self, app_id: &str) -> Result<Vec<BetaGroupInfo>, StackError>;
}

#[async_trait]
impl AppStoreSource for AppStoreClient {
    async fn apps(&self) -> Result<Vec<AppInfo>, StackError> {
        self.fetch_apps().await
    }

    async fn versions(&self, app_id: &str) -> Result<Vec<AppStoreVersionInfo>, StackError> {
        self.fetch_versions(app_id, PAGE_LIMIT).await
    }

    async fn phased_release(
        &self,
        version_id: &str,
    ) -> Result<Option<PhasedReleaseInfo>, StackError> {
        self.fetch_phased_release(version_id).await
    }

    async fn version_localizations(
        &self,
        version_id: &str,
    ) -> Result<Vec<AppStoreLocalizationInfo>, StackError> {
        self.fetch_localizations(version_id).await
    }

    async fn app_infos(&self, app_id: &str) -> Result<Vec<AppInfoListing>, StackError> {
        self.fetch_app_info_listings(app_id).await
    }

    async fn builds(&self, app_id: &str) -> Result<Vec<BuildInfo>, StackError> {
        Ok(self
            .fetch_builds_page(app_id, None, &[], PAGE_LIMIT, None)
            .await?
            .builds)
    }

    async fn users(&self) -> Result<Vec<UserInfo>, StackError> {
        self.fetch_users().await
    }

    async fn visible_apps(&self, user_id: &str) -> Result<Vec<String>, StackError> {
        self.fetch_user_visible_apps(user_id).await
    }

    async fn beta_groups(&self, app_id: &str) -> Result<Vec<BetaGroupInfo>, StackError> {
        self.fetch_beta_groups(app_id, PAGE_LIMIT).await
    }
}

/// The App Store Connect Stores facet over any [`AppStoreSource`] (the real
/// [`AppStoreClient`] in production).
pub(crate) struct AppStoreStores<S: ?Sized> {
    source: Arc<S>,
}

impl<S: AppStoreSource + ?Sized> AppStoreStores<S> {
    pub(crate) fn new(source: Arc<S>) -> Self {
        Self { source }
    }
}

#[async_trait]
impl<S: AppStoreSource + ?Sized + 'static> StoresImpl for AppStoreStores<S> {
    fn provider(&self) -> StoreProvider {
        StoreProvider::Apple
    }

    fn capabilities(&self) -> Vec<StoreCapability> {
        vec![
            StoreCapability::Apps,
            StoreCapability::Releases,
            StoreCapability::Builds,
            StoreCapability::Team,
            StoreCapability::TesterGroups,
            StoreCapability::Listings,
        ]
    }

    async fn apps(&self, account_id: &str) -> Result<Vec<StoreApp>, StackError> {
        Ok(self
            .source
            .apps()
            .await?
            .iter()
            .map(|app| normalize::app(account_id, app))
            .collect())
    }

    /// Every version of the app (one page, newest first); the phased
    /// release is read only for an on-sale version, where it decides `live` /
    /// `rollingOut` / `halted`.
    async fn releases(
        &self,
        account_id: &str,
        app_external_id: &str,
    ) -> Result<Vec<StoreRelease>, StackError> {
        let versions = self.sorted_versions(app_external_id).await?;
        let mut releases = Vec::with_capacity(versions.len());
        for version in &versions {
            let phased = if normalize::needs_phased_release(version) {
                self.source.phased_release(&version.id).await?
            } else {
                None
            };
            releases.push(normalize::release(account_id, version, phased.as_ref()));
        }
        Ok(releases)
    }

    async fn builds(
        &self,
        account_id: &str,
        app_external_id: &str,
    ) -> Result<Vec<StoreBuild>, StackError> {
        Ok(self
            .source
            .builds(app_external_id)
            .await?
            .iter()
            .map(|build| normalize::build(account_id, app_external_id, build))
            .collect())
    }

    /// Members and invitations; a member limited to some apps costs one more
    /// read for its visible apps.
    async fn team(
        &self,
        account_id: &str,
        _developer_id: Option<&str>,
    ) -> Result<Vec<TeamMember>, StackError> {
        let users = self.source.users().await?;
        let mut members = Vec::with_capacity(users.len());
        for user in &users {
            let visible = if normalize::needs_visible_apps(user) {
                Some(self.source.visible_apps(&user.id).await?)
            } else {
                None
            };
            members.push(normalize::team_member(account_id, user, visible));
        }
        Ok(members)
    }

    async fn tester_groups(
        &self,
        account_id: &str,
        app_external_id: &str,
    ) -> Result<Vec<TesterGroup>, StackError> {
        Ok(self
            .source
            .beta_groups(app_external_id)
            .await?
            .iter()
            .map(|group| normalize::tester_group(account_id, group))
            .collect())
    }

    /// The versions (one page): with `release_external_id` the text of that
    /// version, else of one version per platform
    /// ([`normalize::listing_versions`]); each merged with the localizations
    /// of the app info matching the version's state
    /// ([`normalize::listing_app_info`], one `appInfos` read for all). An app
    /// without versions has app-info listings only (the live app info's, if
    /// any).
    async fn listings(
        &self,
        account_id: &str,
        app_external_id: &str,
        release_external_id: Option<&str>,
    ) -> Result<Vec<StoreListing>, StackError> {
        let versions = self.sorted_versions(app_external_id).await?;
        // `(version id, live)` of every version whose text is written.
        let chosen: Vec<(String, bool)> = match release_external_id {
            // A version outside the page is read as live: its state is not
            // known, and the live app info is what the store shows.
            Some(id) => vec![(
                id.to_string(),
                versions
                    .iter()
                    .find(|v| v.id == id)
                    .is_none_or(normalize::is_live),
            )],
            None => normalize::listing_versions(&versions)
                .into_iter()
                .map(|v| (v.id.clone(), normalize::is_live(v)))
                .collect(),
        };
        let mut version_localizations = Vec::with_capacity(chosen.len());
        for (id, _) in &chosen {
            version_localizations.push(self.source.version_localizations(id).await?);
        }
        let app_infos = self.source.app_infos(app_external_id).await?;
        let app_info_localizations = |live: bool| {
            normalize::listing_app_info(&app_infos, live)
                .map(|info| info.localizations.as_slice())
                .unwrap_or_default()
        };

        if chosen.is_empty() {
            return Ok(normalize::listings(
                account_id,
                app_external_id,
                None,
                &[],
                app_info_localizations(true),
            ));
        }
        Ok(chosen
            .iter()
            .zip(&version_localizations)
            .flat_map(|((id, live), localizations)| {
                normalize::listings(
                    account_id,
                    app_external_id,
                    Some(id),
                    localizations,
                    app_info_localizations(*live),
                )
            })
            .collect())
    }
}

impl<S: AppStoreSource + ?Sized> AppStoreStores<S> {
    /// The app's versions (one page), sorted newest first
    /// ([`normalize::sort_newest_first`]).
    async fn sorted_versions(
        &self,
        app_external_id: &str,
    ) -> Result<Vec<AppStoreVersionInfo>, StackError> {
        let mut versions = self.source.versions(app_external_id).await?;
        normalize::sort_newest_first(&mut versions);
        Ok(versions)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;
    use crate::domain::stores::{AppAccess, ReleaseStatus};

    /// Canned [`AppStoreSource`] that records every call.
    #[derive(Default)]
    pub(crate) struct FakeAppStore {
        pub(crate) apps: Vec<AppInfo>,
        pub(crate) versions: Vec<AppStoreVersionInfo>,
        pub(crate) phased: HashMap<String, PhasedReleaseInfo>,
        pub(crate) localizations: HashMap<String, Vec<AppStoreLocalizationInfo>>,
        pub(crate) builds: Vec<BuildInfo>,
        pub(crate) users: Vec<UserInfo>,
        pub(crate) visible: HashMap<String, Vec<String>>,
        pub(crate) groups: Vec<BetaGroupInfo>,
        pub(crate) app_infos: Vec<AppInfoListing>,
        pub(crate) calls: Mutex<Vec<String>>,
    }

    impl FakeAppStore {
        fn record(&self, call: String) {
            self.calls.lock().unwrap().push(call);
        }

        pub(crate) fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl AppStoreSource for FakeAppStore {
        async fn apps(&self) -> Result<Vec<AppInfo>, StackError> {
            self.record("apps".into());
            Ok(self.apps.clone())
        }

        async fn versions(&self, app_id: &str) -> Result<Vec<AppStoreVersionInfo>, StackError> {
            self.record(format!("versions {app_id}"));
            Ok(self
                .versions
                .iter()
                .filter(|v| v.app_id == app_id)
                .cloned()
                .collect())
        }

        async fn phased_release(
            &self,
            version_id: &str,
        ) -> Result<Option<PhasedReleaseInfo>, StackError> {
            self.record(format!("phased {version_id}"));
            Ok(self.phased.get(version_id).cloned())
        }

        async fn version_localizations(
            &self,
            version_id: &str,
        ) -> Result<Vec<AppStoreLocalizationInfo>, StackError> {
            self.record(format!("localizations {version_id}"));
            Ok(self
                .localizations
                .get(version_id)
                .cloned()
                .unwrap_or_default())
        }

        async fn app_infos(&self, app_id: &str) -> Result<Vec<AppInfoListing>, StackError> {
            self.record(format!("app_infos {app_id}"));
            Ok(self.app_infos.clone())
        }

        async fn builds(&self, app_id: &str) -> Result<Vec<BuildInfo>, StackError> {
            self.record(format!("builds {app_id}"));
            Ok(self.builds.clone())
        }

        async fn users(&self) -> Result<Vec<UserInfo>, StackError> {
            self.record("users".into());
            Ok(self.users.clone())
        }

        async fn visible_apps(&self, user_id: &str) -> Result<Vec<String>, StackError> {
            self.record(format!("visible {user_id}"));
            Ok(self.visible.get(user_id).cloned().unwrap_or_default())
        }

        async fn beta_groups(&self, app_id: &str) -> Result<Vec<BetaGroupInfo>, StackError> {
            self.record(format!("groups {app_id}"));
            Ok(self.groups.clone())
        }
    }

    pub(crate) fn version(id: &str, app_id: &str, state: &str) -> AppStoreVersionInfo {
        AppStoreVersionInfo {
            id: id.into(),
            app_id: app_id.into(),
            platform: Some("IOS".into()),
            app_store_state: Some(state.into()),
            app_version_state: None,
            version_string: Some("1.0".into()),
            copyright: None,
            release_type: None,
            created_date: None,
            earliest_release_date: None,
        }
    }

    fn user(id: &str, all: bool, pending: bool) -> UserInfo {
        UserInfo {
            id: id.into(),
            first_name: None,
            last_name: None,
            email: Some(format!("{id}@example.com")),
            roles: vec!["DEVELOPER".into()],
            all_apps_visible: all,
            provisioning_allowed: false,
            is_pending: pending,
            expiration_date: None,
        }
    }

    #[tokio::test]
    async fn releases_read_the_phased_release_of_on_sale_versions_only() {
        let fake = Arc::new(FakeAppStore {
            versions: vec![
                version("v2", "app", "PREPARE_FOR_SUBMISSION"),
                version("v1", "app", "READY_FOR_SALE"),
                version("v0", "app", "REPLACED_WITH_NEW_VERSION"),
            ],
            phased: HashMap::from([(
                "v1".to_string(),
                PhasedReleaseInfo {
                    id: "p".into(),
                    state: Some("PAUSED".into()),
                    start_date: None,
                    total_pause_duration: None,
                    current_day_number: Some(4),
                },
            )]),
            ..Default::default()
        });
        let stores = AppStoreStores::new(fake.clone());

        let releases = stores.releases("acct", "app").await.unwrap();

        let statuses: Vec<_> = releases.iter().map(|r| r.status).collect();
        assert_eq!(
            statuses,
            [
                ReleaseStatus::Draft,
                ReleaseStatus::Halted,
                ReleaseStatus::Replaced
            ]
        );
        assert_eq!(fake.calls(), ["versions app", "phased v1"]);
        assert!(releases.iter().all(|r| r.origin.account_id == "acct"));
    }

    #[tokio::test]
    async fn team_reads_visible_apps_only_for_limited_members() {
        let fake = Arc::new(FakeAppStore {
            users: vec![
                user("all", true, false),
                user("limited", false, false),
                user("invite", false, true),
            ],
            visible: HashMap::from([("limited".to_string(), vec!["app-9".to_string()])]),
            ..Default::default()
        });
        let stores = AppStoreStores::new(fake.clone());

        let team = stores.team("acct", Some("ignored")).await.unwrap();

        assert_eq!(fake.calls(), ["users", "visible limited"]);
        assert_eq!(team[0].app_access, AppAccess::All);
        assert_eq!(
            team[1].app_access,
            AppAccess::Apps {
                app_external_ids: vec!["app-9".into()]
            }
        );
        assert_eq!(team.len(), 3);
    }

    #[tokio::test]
    async fn listings_default_to_the_live_version() {
        let fake = Arc::new(FakeAppStore {
            versions: vec![
                version("v2", "app", "PREPARE_FOR_SUBMISSION"),
                version("v1", "app", "READY_FOR_SALE"),
            ],
            localizations: HashMap::from([(
                "v1".to_string(),
                vec![AppStoreLocalizationInfo {
                    id: "l".into(),
                    locale: Some("en-US".into()),
                    description: Some("D".into()),
                    keywords: None,
                    promotional_text: None,
                    support_url: None,
                    marketing_url: None,
                    whats_new: None,
                }],
            )]),
            ..Default::default()
        });
        let stores = AppStoreStores::new(fake.clone());

        let listings = stores.listings("acct", "app", None).await.unwrap();
        assert_eq!(
            fake.calls(),
            ["versions app", "localizations v1", "app_infos app"]
        );
        assert_eq!(listings.len(), 1);
        assert_eq!(listings[0].release_external_id.as_deref(), Some("v1"));

        let fake = Arc::new(FakeAppStore::default());
        let stores = AppStoreStores::new(fake.clone());
        stores.listings("acct", "app", Some("v7")).await.unwrap();
        assert_eq!(
            fake.calls(),
            ["versions app", "localizations v7", "app_infos app"]
        );
    }

    fn app_info_listing(id: &str, state: &str, name: &str) -> AppInfoListing {
        AppInfoListing {
            id: id.into(),
            state: Some(state.into()),
            app_store_state: None,
            localizations: vec![crate::domain::AppInfoLocalizationInfo {
                id: format!("{id}-en"),
                locale: "en-US".into(),
                name: Some(name.into()),
                subtitle: None,
                privacy_policy_url: None,
                privacy_choices_url: None,
                privacy_policy_text: None,
            }],
        }
    }

    fn platform_version(
        id: &str,
        platform: &str,
        state: &str,
        created: &str,
    ) -> AppStoreVersionInfo {
        let mut v = version(id, "app", state);
        v.platform = Some(platform.into());
        v.created_date = Some(created.into());
        v
    }

    /// Findings: listings mixed live and draft text (an arbitrary app info),
    /// and a multi-platform app got one listing set for all platforms. Now
    /// each platform gets its version's text with the matching app info, from
    /// one `appInfos` read.
    #[tokio::test]
    async fn listings_are_per_platform_with_the_matching_app_info() {
        let fake = Arc::new(FakeAppStore {
            // Deliberately not newest first.
            versions: vec![
                platform_version(
                    "mac-1",
                    "MAC_OS",
                    "PREPARE_FOR_SUBMISSION",
                    "2026-11-01T00:00:00Z",
                ),
                platform_version("ios-old", "IOS", "READY_FOR_SALE", "2025-01-01T00:00:00Z"),
                platform_version("ios-2", "IOS", "READY_FOR_SALE", "2026-10-01T00:00:00Z"),
                platform_version(
                    "ios-3",
                    "IOS",
                    "PREPARE_FOR_SUBMISSION",
                    "2026-12-01T00:00:00Z",
                ),
            ],
            app_infos: vec![
                app_info_listing("ai-draft", "PREPARE_FOR_SUBMISSION", "Draft name"),
                app_info_listing("ai-live", "READY_FOR_DISTRIBUTION", "Live name"),
            ],
            ..Default::default()
        });
        let stores = AppStoreStores::new(fake.clone());

        let listings = stores.listings("acct", "app", None).await.unwrap();

        assert_eq!(
            fake.calls(),
            [
                "versions app",
                "localizations ios-2",
                "localizations mac-1",
                "app_infos app"
            ]
        );
        let got: Vec<_> = listings
            .iter()
            .map(|l| {
                (
                    l.origin.external_id.as_str(),
                    l.release_external_id.as_deref(),
                    l.title.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("app/ios-2/en-US", Some("ios-2"), Some("Live name")),
                ("app/mac-1/en-US", Some("mac-1"), Some("Draft name")),
            ]
        );

        // An explicit draft version gets the editable app info.
        let draft = stores.listings("acct", "app", Some("ios-3")).await.unwrap();
        assert_eq!(draft[0].title.as_deref(), Some("Draft name"));
        // An app without versions keeps the live app-level text.
        let fake = Arc::new(FakeAppStore {
            app_infos: vec![
                app_info_listing("ai-draft", "PREPARE_FOR_SUBMISSION", "Draft name"),
                app_info_listing("ai-live", "READY_FOR_DISTRIBUTION", "Live name"),
            ],
            ..Default::default()
        });
        let none = AppStoreStores::new(fake)
            .listings("acct", "app", None)
            .await
            .unwrap();
        assert_eq!(none[0].origin.external_id, "app/-/en-US");
        assert_eq!(none[0].title.as_deref(), Some("Live name"));
    }

    /// Releases come out newest first whatever order the page had.
    #[tokio::test]
    async fn releases_are_sorted_newest_first() {
        let fake = Arc::new(FakeAppStore {
            versions: vec![
                platform_version(
                    "b",
                    "IOS",
                    "REPLACED_WITH_NEW_VERSION",
                    "2026-01-01T00:00:00Z",
                ),
                platform_version("c", "IOS", "PREPARE_FOR_SUBMISSION", "2026-12-01T00:00:00Z"),
                platform_version(
                    "a",
                    "IOS",
                    "REPLACED_WITH_NEW_VERSION",
                    "2025-01-01T00:00:00Z",
                ),
            ],
            ..Default::default()
        });
        let releases = AppStoreStores::new(fake)
            .releases("acct", "app")
            .await
            .unwrap();
        let ids: Vec<_> = releases
            .iter()
            .map(|r| r.origin.external_id.as_str())
            .collect();
        assert_eq!(ids, ["c", "b", "a"]);
    }

    #[tokio::test]
    async fn apps_builds_and_groups_are_mapped() {
        let fake = Arc::new(FakeAppStore {
            apps: vec![AppInfo {
                id: "1".into(),
                name: "A".into(),
                bundle_id: "com.a".into(),
                platform: None,
            }],
            groups: vec![BetaGroupInfo {
                id: "g".into(),
                app_id: "1".into(),
                name: Some("G".into()),
                created_date: None,
                is_internal_group: Some(true),
                has_access_to_all_builds: None,
                public_link_enabled: None,
                public_link: None,
                feedback_enabled: None,
            }],
            ..Default::default()
        });
        let stores = AppStoreStores::new(fake.clone());
        assert_eq!(stores.apps("acct").await.unwrap()[0].id, "acct.1");
        assert_eq!(
            stores.tester_groups("acct", "1").await.unwrap()[0].id,
            "acct.g"
        );
        assert!(stores.builds("acct", "1").await.unwrap().is_empty());
        assert_eq!(stores.provider(), StoreProvider::Apple);
        assert_eq!(stores.capabilities().len(), 6);
    }
}
