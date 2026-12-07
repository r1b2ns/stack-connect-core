//! Google Play implementation of the Stores category facet ([`StoresImpl`]):
//! reads through a narrow [`GooglePlaySource`] and normalizes with
//! [`super::normalize`].

use std::sync::Arc;

use async_trait::async_trait;

use super::client::GooglePlayClient;
use super::normalize;
use crate::domain::stores::{
    StoreApp, StoreBuild, StoreCapability, StoreListing, StoreProvider, StoreRelease, TeamMember,
    TesterGroup,
};
use crate::domain::{
    AppInfo, BundleInfo, PlayUserInfo, ReleaseSummaryInfo, StoreListingInfo, TrackInfo,
};
use crate::error::StackError;
use crate::service::capabilities::stores::StoresImpl;

/// The Google Play reads the Stores facet needs. Kept narrow so the
/// orchestration in [`GooglePlayStores`] is testable without HTTP.
#[async_trait]
pub(crate) trait GooglePlaySource: Send + Sync {
    async fn apps(&self) -> Result<Vec<AppInfo>, StackError>;
    /// Through a throwaway edit.
    async fn tracks(&self, package: &str) -> Result<Vec<TrackInfo>, StackError>;
    /// Edit-free. `None` when Google answers 404 (the review state of the
    /// track cannot be read), `Some` otherwise (empty for no releases).
    async fn release_summaries(
        &self,
        package: &str,
        track: &str,
    ) -> Result<Option<Vec<ReleaseSummaryInfo>>, StackError>;
    /// Through a throwaway edit.
    async fn bundles(&self, package: &str) -> Result<Vec<BundleInfo>, StackError>;
    async fn users(&self, developer_id: &str) -> Result<Vec<PlayUserInfo>, StackError>;
    /// Through a throwaway edit.
    async fn listings(&self, package: &str) -> Result<Vec<StoreListingInfo>, StackError>;
}

#[async_trait]
impl GooglePlaySource for GooglePlayClient {
    async fn apps(&self) -> Result<Vec<AppInfo>, StackError> {
        self.fetch_apps().await
    }

    async fn tracks(&self, package: &str) -> Result<Vec<TrackInfo>, StackError> {
        self.fetch_tracks(package).await
    }

    async fn release_summaries(
        &self,
        package: &str,
        track: &str,
    ) -> Result<Option<Vec<ReleaseSummaryInfo>>, StackError> {
        self.fetch_release_summaries_or_missing(package, track)
            .await
    }

    async fn bundles(&self, package: &str) -> Result<Vec<BundleInfo>, StackError> {
        self.fetch_bundles(package).await
    }

    async fn users(&self, developer_id: &str) -> Result<Vec<PlayUserInfo>, StackError> {
        self.fetch_users(developer_id).await
    }

    async fn listings(&self, package: &str) -> Result<Vec<StoreListingInfo>, StackError> {
        self.fetch_store_listings(package).await
    }
}

/// The Google Play Stores facet over any [`GooglePlaySource`] (the real
/// [`GooglePlayClient`] in production).
pub(crate) struct GooglePlayStores<S: ?Sized> {
    source: Arc<S>,
}

impl<S: GooglePlaySource + ?Sized> GooglePlayStores<S> {
    pub(crate) fn new(source: Arc<S>) -> Self {
        Self { source }
    }

    /// The releases of `tracks` (already read through one edit): the release
    /// summaries of every track that has a release (edit-free, one call per
    /// track), joined per track. A 404 from the summaries of such a track
    /// leaves its releases `unknown` (see [`normalize::track_releases`]).
    async fn releases_of(
        &self,
        account_id: &str,
        app_external_id: &str,
        tracks: &[TrackInfo],
    ) -> Result<Vec<StoreRelease>, StackError> {
        let mut releases = Vec::new();
        for track in tracks.iter().filter(|t| !t.releases.is_empty()) {
            let summaries = self
                .source
                .release_summaries(app_external_id, &track.track)
                .await?;
            releases.extend(normalize::track_releases(
                account_id,
                app_external_id,
                track,
                summaries.as_deref(),
            ));
        }
        Ok(releases)
    }

    /// The testing tracks of `tracks`, production tracks left out.
    fn tester_groups_of(
        account_id: &str,
        app_external_id: &str,
        tracks: &[TrackInfo],
    ) -> Vec<TesterGroup> {
        tracks
            .iter()
            .filter_map(|track| normalize::tester_group(account_id, app_external_id, track))
            .collect()
    }
}

#[async_trait]
impl<S: GooglePlaySource + ?Sized + 'static> StoresImpl for GooglePlayStores<S> {
    fn provider(&self) -> StoreProvider {
        StoreProvider::GooglePlay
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

    /// The tracks (one edit), then the release summaries of every track that
    /// has a release (edit-free, one call per track), joined per track.
    async fn releases(
        &self,
        account_id: &str,
        app_external_id: &str,
    ) -> Result<Vec<StoreRelease>, StackError> {
        let tracks = self.source.tracks(app_external_id).await?;
        self.releases_of(account_id, app_external_id, &tracks).await
    }

    async fn builds(
        &self,
        account_id: &str,
        app_external_id: &str,
    ) -> Result<Vec<StoreBuild>, StackError> {
        Ok(self
            .source
            .bundles(app_external_id)
            .await?
            .iter()
            .map(|bundle| normalize::build(account_id, app_external_id, bundle))
            .collect())
    }

    /// The users of `developer_id`, which Google Play requires.
    async fn team(
        &self,
        account_id: &str,
        developer_id: Option<&str>,
    ) -> Result<Vec<TeamMember>, StackError> {
        let developer_id = developer_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| StackError::Http {
                status: 400,
                message: "local validation failed: the Google Play team needs the developer \
                          account id; request not sent to Google"
                    .into(),
            })?;
        Ok(self
            .source
            .users(developer_id)
            .await?
            .iter()
            .map(|user| normalize::team_member(account_id, user))
            .collect())
    }

    /// The testing tracks (one edit), production tracks left out.
    async fn tester_groups(
        &self,
        account_id: &str,
        app_external_id: &str,
    ) -> Result<Vec<TesterGroup>, StackError> {
        let tracks = self.source.tracks(app_external_id).await?;
        Ok(Self::tester_groups_of(account_id, app_external_id, &tracks))
    }

    /// Both from ONE tracks read (one edit instead of two).
    async fn releases_and_tester_groups(
        &self,
        account_id: &str,
        app_external_id: &str,
    ) -> Result<(Vec<StoreRelease>, Vec<TesterGroup>), StackError> {
        let tracks = self.source.tracks(app_external_id).await?;
        let releases = self
            .releases_of(account_id, app_external_id, &tracks)
            .await?;
        let groups = Self::tester_groups_of(account_id, app_external_id, &tracks);
        Ok((releases, groups))
    }

    /// The store listings (one edit). Play listings are not per release, so
    /// `release_external_id` is ignored.
    async fn listings(
        &self,
        account_id: &str,
        app_external_id: &str,
        _release_external_id: Option<&str>,
    ) -> Result<Vec<StoreListing>, StackError> {
        Ok(self
            .source
            .listings(app_external_id)
            .await?
            .iter()
            .map(|listing| normalize::listing(account_id, app_external_id, listing))
            .collect())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;
    use crate::domain::stores::ReleaseStatus;
    use crate::domain::TrackReleaseInfo;

    /// Canned [`GooglePlaySource`] that records every call.
    #[derive(Default)]
    pub(crate) struct FakePlay {
        pub(crate) apps: Vec<AppInfo>,
        pub(crate) tracks: Vec<TrackInfo>,
        pub(crate) summaries: HashMap<String, Vec<ReleaseSummaryInfo>>,
        /// Tracks whose release summaries answer 404 (`None`).
        pub(crate) missing_summaries: Vec<String>,
        pub(crate) bundles: Vec<BundleInfo>,
        pub(crate) users: Vec<PlayUserInfo>,
        pub(crate) listings: Vec<StoreListingInfo>,
        pub(crate) calls: Mutex<Vec<String>>,
    }

    impl FakePlay {
        fn record(&self, call: String) {
            self.calls.lock().unwrap().push(call);
        }

        pub(crate) fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl GooglePlaySource for FakePlay {
        async fn apps(&self) -> Result<Vec<AppInfo>, StackError> {
            self.record("apps".into());
            Ok(self.apps.clone())
        }

        async fn tracks(&self, package: &str) -> Result<Vec<TrackInfo>, StackError> {
            self.record(format!("tracks {package}"));
            Ok(self.tracks.clone())
        }

        async fn release_summaries(
            &self,
            package: &str,
            track: &str,
        ) -> Result<Option<Vec<ReleaseSummaryInfo>>, StackError> {
            self.record(format!("summaries {package} {track}"));
            if self.missing_summaries.iter().any(|t| t == track) {
                return Ok(None);
            }
            Ok(Some(self.summaries.get(track).cloned().unwrap_or_default()))
        }

        async fn bundles(&self, package: &str) -> Result<Vec<BundleInfo>, StackError> {
            self.record(format!("bundles {package}"));
            Ok(self.bundles.clone())
        }

        async fn users(&self, developer_id: &str) -> Result<Vec<PlayUserInfo>, StackError> {
            self.record(format!("users {developer_id}"));
            Ok(self.users.clone())
        }

        async fn listings(&self, package: &str) -> Result<Vec<StoreListingInfo>, StackError> {
            self.record(format!("listings {package}"));
            Ok(self.listings.clone())
        }
    }

    fn release(status: &str, codes: &[&str]) -> TrackReleaseInfo {
        TrackReleaseInfo {
            name: None,
            status: Some(status.into()),
            version_codes: codes.iter().map(|c| c.to_string()).collect(),
            user_fraction: None,
            release_notes: vec![],
            in_app_update_priority: None,
            country_targeting: None,
        }
    }

    pub(crate) fn tracks() -> Vec<TrackInfo> {
        vec![
            TrackInfo {
                track: "production".into(),
                releases: vec![release("completed", &["10"])],
            },
            TrackInfo {
                track: "beta".into(),
                releases: vec![release("inProgress", &["11"])],
            },
            TrackInfo {
                track: "alpha".into(),
                releases: vec![],
            },
        ]
    }

    #[tokio::test]
    async fn releases_read_summaries_only_for_tracks_with_releases() {
        let fake = Arc::new(FakePlay {
            tracks: tracks(),
            summaries: HashMap::from([(
                "beta".to_string(),
                vec![ReleaseSummaryInfo {
                    track: "beta".into(),
                    name: None,
                    lifecycle_state: Some("RELEASE_LIFECYCLE_STATE_IN_REVIEW".into()),
                    version_codes: vec!["11".into()],
                }],
            )]),
            ..Default::default()
        });
        let stores = GooglePlayStores::new(fake.clone());

        let releases = stores.releases("acct", "com.app").await.unwrap();

        assert_eq!(
            fake.calls(),
            [
                "tracks com.app",
                "summaries com.app production",
                "summaries com.app beta"
            ]
        );
        let statuses: Vec<_> = releases.iter().map(|r| r.status).collect();
        assert_eq!(statuses, [ReleaseStatus::Live, ReleaseStatus::InReview]);
    }

    /// Finding: a 404 from `tracks.releases.list` for a track the edit
    /// listed with releases made an in-review rollout look live.
    #[tokio::test]
    async fn summaries_404_leaves_the_track_releases_unknown() {
        let fake = Arc::new(FakePlay {
            tracks: tracks(),
            missing_summaries: vec!["beta".into()],
            ..Default::default()
        });
        let stores = GooglePlayStores::new(fake.clone());

        let releases = stores.releases("acct", "com.app").await.unwrap();

        let statuses: Vec<_> = releases.iter().map(|r| r.status).collect();
        assert_eq!(statuses, [ReleaseStatus::Live, ReleaseStatus::Unknown]);
    }

    /// One tracks read (one edit insert) feeds both normalizers, with the
    /// same records as the two separate calls.
    #[tokio::test]
    async fn releases_and_tester_groups_read_the_tracks_once() {
        let fake = Arc::new(FakePlay {
            tracks: tracks(),
            ..Default::default()
        });
        let stores = GooglePlayStores::new(fake.clone());

        let (releases, groups) = stores
            .releases_and_tester_groups("acct", "com.app")
            .await
            .unwrap();

        assert_eq!(
            fake.calls(),
            [
                "tracks com.app",
                "summaries com.app production",
                "summaries com.app beta"
            ]
        );
        assert_eq!(releases, stores.releases("acct", "com.app").await.unwrap());
        assert_eq!(
            groups,
            stores.tester_groups("acct", "com.app").await.unwrap()
        );
        let tracks_reads = fake
            .calls()
            .iter()
            .filter(|c| c.starts_with("tracks "))
            .count();
        assert_eq!(tracks_reads, 3, "1 combined + 1 per separate call");
    }

    #[tokio::test]
    async fn team_needs_a_developer_id_and_sends_nothing_without_one() {
        let fake = Arc::new(FakePlay::default());
        let stores = GooglePlayStores::new(fake.clone());

        for missing in [None, Some(""), Some("  ")] {
            match stores.team("acct", missing).await {
                Err(StackError::Http {
                    status: 400,
                    message,
                }) => {
                    assert!(message.contains("developer account id"), "{message}");
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(fake.calls().is_empty());

        stores.team("acct", Some(" 42 ")).await.unwrap();
        assert_eq!(fake.calls(), ["users 42"]);
    }

    #[tokio::test]
    async fn tester_groups_are_the_testing_tracks() {
        let fake = Arc::new(FakePlay {
            tracks: tracks(),
            ..Default::default()
        });
        let stores = GooglePlayStores::new(fake.clone());

        let groups = stores.tester_groups("acct", "com.app").await.unwrap();
        let names: Vec<_> = groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["beta", "alpha"]);
    }

    #[tokio::test]
    async fn apps_builds_and_listings_are_mapped() {
        let fake = Arc::new(FakePlay {
            apps: vec![AppInfo {
                id: "com.app".into(),
                name: "App".into(),
                bundle_id: "com.app".into(),
                platform: Some("ANDROID".into()),
            }],
            bundles: vec![BundleInfo {
                version_code: "3".into(),
                sha256: None,
            }],
            listings: vec![StoreListingInfo {
                language: "en-US".into(),
                title: Some("App".into()),
                short_description: None,
                full_description: None,
                video: None,
            }],
            ..Default::default()
        });
        let stores = GooglePlayStores::new(fake.clone());
        assert_eq!(stores.apps("acct").await.unwrap()[0].id, "acct.com.app");
        assert_eq!(
            stores.builds("acct", "com.app").await.unwrap()[0].build_number,
            "3"
        );
        let listings = stores
            .listings("acct", "com.app", Some("ignored"))
            .await
            .unwrap();
        assert_eq!(listings[0].locale, "en-US");
        assert_eq!(stores.provider(), StoreProvider::GooglePlay);
        assert_eq!(stores.capabilities().len(), 6);
    }
}
