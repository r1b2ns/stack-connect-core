//! Shared **Stores** records: one shape per capability, filled by both App
//! Store Connect and Google Play (see `docs/plans/unified-account-categories.md`
//! in the app repository).
//!
//! Every record carries:
//! - `id`: the blob id the sync persists it under,
//!   `"{origin.accountId}.{origin.externalId}"` (see [`StoreRecordOrigin::record_id`]);
//! - an [`StoreRecordOrigin`] saying which account and store it came from and
//!   the store's own key for it;
//! - `schema_version` ([`STORES_SCHEMA_VERSION`]);
//! - the normalized fields every shared screen reads;
//! - a typed `details` enum with the store-only extras, raw state strings
//!   included, so nothing the store said is lost.
//!
//! The records serialize to the camelCase blob JSON the host decodes (the
//! contract is `docs/plans/stores-records-contract.md` in the app repository).
//! **Both bindings encode enum variants by position, so variants are only ever
//! appended**, and the JSON raw values never change.

use std::collections::{BTreeMap, HashMap};

use crate::domain::{CountryTargetingInfo, PlayGrantInfo};

/// Version of the Stores blob JSON shape. Bumped only on a breaking change, so
/// the host can drop and re-sync its cache instead of migrating it.
pub(crate) const STORES_SCHEMA_VERSION: u32 = 1;

/// The stable [`crate::ports::BlobStore`] `type_name` of each Stores record.
/// The host routes these to its normalized store; never change them.
pub(crate) mod blob_type {
    pub(crate) const APP: &str = "stores.app";
    pub(crate) const RELEASE: &str = "stores.release";
    pub(crate) const BUILD: &str = "stores.build";
    pub(crate) const TEAM_MEMBER: &str = "stores.team_member";
    pub(crate) const TESTER_GROUP: &str = "stores.tester_group";
    pub(crate) const LISTING: &str = "stores.listing";
}

/// The store a record came from. Serializes as the iOS `ProviderType` raw
/// value: exactly `"apple"` or `"googlePlay"`.
///
/// Append only (both bindings encode variants by position).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, uniffi::Enum,
)]
#[serde(rename_all = "camelCase")]
pub enum StoreProvider {
    /// App Store Connect (`"apple"`).
    Apple,
    /// Google Play Console (`"googlePlay"`).
    GooglePlay,
}

/// Where a Stores record came from: the account, the store, and the store's
/// own key to find it again (`external_id`, see the contract for each record).
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, uniffi::Record,
)]
#[serde(rename_all = "camelCase")]
pub struct StoreRecordOrigin {
    pub account_id: String,
    pub provider: StoreProvider,
    pub external_id: String,
}

impl StoreRecordOrigin {
    pub(crate) fn new(
        account_id: &str,
        provider: StoreProvider,
        external_id: impl Into<String>,
    ) -> Self {
        Self {
            account_id: account_id.to_string(),
            provider,
            external_id: external_id.into(),
        }
    }

    /// The record's blob id: `"{account_id}.{external_id}"`. Unique across
    /// accounts because the host's account ids are unique (UUIDs, no dot) and
    /// every `external_id` is unique within its account and record type.
    pub(crate) fn record_id(&self) -> String {
        format!("{}.{}", self.account_id, self.external_id)
    }
}

/// A platform an app or a release targets, normalized across stores.
///
/// Append only (both bindings encode variants by position).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, uniffi::Enum,
)]
pub enum StorePlatform {
    /// iOS / iPadOS (ASC `IOS`).
    #[serde(rename = "ios")]
    Ios,
    /// macOS (ASC `MAC_OS`).
    #[serde(rename = "macOS")]
    MacOs,
    /// tvOS (ASC `TV_OS`).
    #[serde(rename = "tvOS")]
    TvOs,
    /// visionOS (ASC `VISION_OS`).
    #[serde(rename = "visionOS")]
    VisionOs,
    /// Android phones and tablets (Google Play, and Play form-factor tracks
    /// other than Wear OS and Android TV, e.g. `automotive:`).
    #[serde(rename = "android")]
    Android,
    /// Wear OS (Play `wear:` tracks).
    #[serde(rename = "wearOS")]
    WearOs,
    /// Android TV (Play `tv:` tracks).
    #[serde(rename = "androidTv")]
    AndroidTv,
}

/// What a store supports in the Stores category; the host hides the rest.
///
/// Append only (both bindings encode variants by position).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum StoreCapability {
    Apps,
    Releases,
    Builds,
    Team,
    TesterGroups,
    Listings,
}

// ---------------------------------------------------------------------------
// StoreApp
// ---------------------------------------------------------------------------

/// An app on a store. Blob type `stores.app`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct StoreApp {
    pub id: String,
    pub origin: StoreRecordOrigin,
    pub schema_version: u32,
    pub name: String,
    /// The bundle ID (App Store) or package name (Google Play).
    pub identifier: String,
    /// Empty when the store does not say (App Store Connect's app list does
    /// not; read the platforms of its releases instead).
    pub platforms: Vec<StorePlatform>,
    pub details: Option<StoreAppDetails>,
}

/// Store-only extras of a [`StoreApp`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Enum)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StoreAppDetails {
    AppStore { raw_platform: Option<String> },
    GooglePlay { raw_platform: Option<String> },
}

// ---------------------------------------------------------------------------
// StoreRelease
// ---------------------------------------------------------------------------

/// How far a testing channel reaches.
///
/// Append only (both bindings encode variants by position).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, uniffi::Enum,
)]
#[serde(rename_all = "camelCase")]
pub enum TestingLevel {
    /// Team members only (Play `internal`, TestFlight internal groups).
    Internal,
    /// Invited testers (Play `alpha` and custom closed tracks, TestFlight
    /// external groups without a public link).
    Closed,
    /// Anyone who opts in (Play `beta`, TestFlight external groups with a
    /// public link).
    Open,
}

/// Where a release ships. JSON: `{"kind":"production"}` or
/// `{"kind":"testing","level":"closed","name":"alpha"}`.
///
/// Append only (both bindings encode variants by position).
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, uniffi::Enum)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ReleaseChannel {
    /// The public store (every App Store version; Play `production` tracks).
    Production,
    /// A testing track; `name` is the store's own track name.
    Testing { level: TestingLevel, name: String },
}

/// The normalized state of a release (the plan's status mapping table).
///
/// Append only (both bindings encode variants by position).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, uniffi::Enum,
)]
#[serde(rename_all = "camelCase")]
pub enum ReleaseStatus {
    Draft,
    ReadyToSubmit,
    InReview,
    Rejected,
    ApprovedNotLive,
    RollingOut,
    Halted,
    Live,
    Replaced,
    Removed,
    /// A raw state the core does not know yet (the raw value is in
    /// `details`). Never guessed into another status.
    Unknown,
}

/// A staged rollout. `fraction` is `0..=1` (`None` when the store does not
/// say); `phase` is the App Store phased-release day (`1..=7`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct Rollout {
    pub fraction: Option<f64>,
    pub is_paused: bool,
    pub phase: Option<i32>,
}

/// A release of an app: an App Store version, or a release on a Google Play
/// track. Blob type `stores.release`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct StoreRelease {
    pub id: String,
    pub origin: StoreRecordOrigin,
    pub schema_version: u32,
    /// `origin.externalId` of the owning [`StoreApp`].
    pub app_external_id: String,
    /// The version string (App Store) or release name (Google Play).
    pub version_name: Option<String>,
    /// Build numbers (App Store) or version codes (Google Play), as strings.
    pub build_numbers: Vec<String>,
    pub channel: ReleaseChannel,
    pub status: ReleaseStatus,
    pub rollout: Option<Rollout>,
    /// Locale → "What's new" text. Serialized with sorted keys.
    #[serde(serialize_with = "sorted_map")]
    pub release_notes: HashMap<String, String>,
    pub platform: Option<StorePlatform>,
    /// Raw ISO 8601 creation date, when the store has one.
    pub created_at: Option<String>,
    pub details: Option<StoreReleaseDetails>,
}

/// Store-only extras of a [`StoreRelease`]; the raw states are kept verbatim.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Enum)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StoreReleaseDetails {
    AppStore {
        /// ASC `appStoreState` (the column the status table maps).
        raw_state: Option<String>,
        /// ASC `appVersionState` (used when `appStoreState` is absent).
        app_version_state: Option<String>,
        copyright: Option<String>,
        release_type: Option<String>,
        raw_platform: Option<String>,
        phased_release_id: Option<String>,
        /// ASC `phasedReleaseState` (`INACTIVE`/`ACTIVE`/`PAUSED`/`COMPLETE`).
        phased_release_state: Option<String>,
        phased_release_start_date: Option<String>,
        phased_release_total_pause_duration: Option<i32>,
    },
    GooglePlay {
        /// The raw track name (`production`, `beta`, `wear:alpha`, …).
        track: String,
        /// The release `status` (`draft`, `inProgress`, `halted`,
        /// `completed`); `None` for a release only the release summaries list.
        raw_status: Option<String>,
        /// The raw `releaseLifecycleState`.
        raw_lifecycle_state: Option<String>,
        in_app_update_priority: Option<i32>,
        country_targeting: Option<CountryTargetingInfo>,
    },
}

// ---------------------------------------------------------------------------
// StoreBuild
// ---------------------------------------------------------------------------

/// The processing state of a build.
///
/// Append only (both bindings encode variants by position).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, uniffi::Enum,
)]
#[serde(rename_all = "camelCase")]
pub enum BuildState {
    Processing,
    Valid,
    Invalid,
    Failed,
    Expired,
    /// A raw state the core does not know yet (raw value in `details`).
    Unknown,
}

/// An uploaded binary: an App Store Connect build, or a Google Play app
/// bundle. Blob type `stores.build`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct StoreBuild {
    pub id: String,
    pub origin: StoreRecordOrigin,
    pub schema_version: u32,
    pub app_external_id: String,
    /// Build number (App Store) or version code (Google Play).
    pub build_number: String,
    /// The marketing version, when the store has one (Play bundles do not).
    pub version_name: Option<String>,
    pub platform: Option<StorePlatform>,
    pub uploaded_at: Option<String>,
    pub expires_at: Option<String>,
    pub state: BuildState,
    pub icon_url: Option<String>,
    pub details: Option<StoreBuildDetails>,
}

/// Store-only extras of a [`StoreBuild`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Enum)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StoreBuildDetails {
    AppStore {
        raw_processing_state: Option<String>,
        expired: Option<bool>,
        min_os_version: Option<String>,
        external_build_state: Option<String>,
        internal_build_state: Option<String>,
        beta_review_state: Option<String>,
        build_audience_type: Option<String>,
        uses_non_exempt_encryption: Option<bool>,
    },
    GooglePlay {
        sha256: Option<String>,
    },
}

// ---------------------------------------------------------------------------
// TeamMember
// ---------------------------------------------------------------------------

/// A normalized team role.
///
/// Append only (both bindings encode variants by position).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
    uniffi::Enum,
)]
#[serde(rename_all = "camelCase")]
pub enum TeamRole {
    AccountHolder,
    Admin,
    AppManager,
    Developer,
    Marketing,
    Finance,
    Sales,
    Support,
    Reports,
}

/// Which apps a member can see. JSON: `{"kind":"all"}` or
/// `{"kind":"apps","appExternalIds":[…]}`.
///
/// Append only (both bindings encode variants by position).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Enum)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AppAccess {
    All,
    Apps { app_external_ids: Vec<String> },
}

/// Whether a member can use their access.
///
/// Append only (both bindings encode variants by position).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, uniffi::Enum,
)]
#[serde(rename_all = "camelCase")]
pub enum MemberState {
    Active,
    Invited,
    Expired,
}

/// A user of the store account. Blob type `stores.team_member`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct TeamMember {
    pub id: String,
    pub origin: StoreRecordOrigin,
    pub schema_version: u32,
    pub email: Option<String>,
    pub name: Option<String>,
    /// Normalized roles, sorted and without duplicates; raw values that have
    /// no normalized role are only in `details`.
    pub roles: Vec<TeamRole>,
    pub app_access: AppAccess,
    pub state: MemberState,
    /// Raw ISO 8601 / RFC 3339 expiry of the invitation or access.
    pub expires_at: Option<String>,
    pub details: Option<TeamMemberDetails>,
}

/// Store-only extras of a [`TeamMember`]; raw roles and permissions are kept.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Enum)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum TeamMemberDetails {
    AppStore {
        raw_roles: Vec<String>,
        provisioning_allowed: bool,
        is_pending: bool,
    },
    GooglePlay {
        raw_access_state: Option<String>,
        developer_account_permissions: Vec<String>,
        grants: Vec<PlayGrantInfo>,
        partial: bool,
    },
}

// ---------------------------------------------------------------------------
// TesterGroup
// ---------------------------------------------------------------------------

/// A group of testers: a TestFlight beta group, or a Google Play testing
/// track. Blob type `stores.tester_group`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct TesterGroup {
    pub id: String,
    pub origin: StoreRecordOrigin,
    pub schema_version: u32,
    pub app_external_id: String,
    pub name: String,
    pub level: TestingLevel,
    /// `None` when the store's list call does not say.
    pub tester_count: Option<u32>,
    pub public_link: Option<String>,
    pub created_at: Option<String>,
    pub details: Option<TesterGroupDetails>,
}

/// Store-only extras of a [`TesterGroup`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Enum)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum TesterGroupDetails {
    AppStore {
        is_internal_group: Option<bool>,
        has_access_to_all_builds: Option<bool>,
        public_link_enabled: Option<bool>,
        feedback_enabled: Option<bool>,
    },
    GooglePlay {
        track: String,
        release_count: u32,
    },
}

// ---------------------------------------------------------------------------
// StoreListing
// ---------------------------------------------------------------------------

/// The store page text of an app in one locale. Blob type `stores.listing`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct StoreListing {
    pub id: String,
    pub origin: StoreRecordOrigin,
    pub schema_version: u32,
    pub app_external_id: String,
    /// `origin.externalId` of the [`StoreRelease`] the text belongs to (App
    /// Store version text); `None` for Google Play, whose listings are not
    /// per release.
    pub release_external_id: Option<String>,
    pub locale: String,
    /// App name (App Store) or listing title (Google Play).
    pub title: Option<String>,
    /// Subtitle (App Store) or short description (Google Play).
    pub subtitle: Option<String>,
    pub description: Option<String>,
    pub keywords: Option<String>,
    pub whats_new: Option<String>,
    pub promotional_text: Option<String>,
    pub marketing_url: Option<String>,
    pub support_url: Option<String>,
    pub details: Option<StoreListingDetails>,
}

/// Store-only extras of a [`StoreListing`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Enum)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StoreListingDetails {
    AppStore {
        version_localization_id: Option<String>,
        app_info_localization_id: Option<String>,
        privacy_policy_url: Option<String>,
    },
    GooglePlay {
        video_url: Option<String>,
    },
}

// ---------------------------------------------------------------------------
// Combined reads
// ---------------------------------------------------------------------------

/// The releases and tester groups of one or more apps, read together
/// (`Stores::releases_and_tester_groups`,
/// `SyncService::sync_store_releases_and_tester_groups`). Not a blob: each
/// record is persisted under its own type.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct StoreReleasesAndTesterGroups {
    pub releases: Vec<StoreRelease>,
    pub tester_groups: Vec<TesterGroup>,
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Serializes a map with its keys sorted, so the blob JSON is deterministic.
fn sorted_map<S: serde::Serializer>(
    map: &HashMap<String, String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let ordered: BTreeMap<&String, &String> = map.iter().collect();
    serde::Serialize::serialize(&ordered, serializer)
}

/// What the sync needs to know about every Stores record to persist it and
/// prune stale ones.
pub(crate) trait StoreRecord: serde::Serialize + serde::de::DeserializeOwned {
    /// The [`blob_type`] the record is stored under.
    const BLOB_TYPE: &'static str;
    /// The blob id (`id`).
    fn record_id(&self) -> &str;
    /// Where the record came from.
    fn origin(&self) -> &StoreRecordOrigin;
    /// The owning app (`appExternalId`) of a per-app record; `None` for the
    /// per-account types (apps, team members).
    fn app_external_id(&self) -> Option<&str>;
}

macro_rules! store_record {
    ($ty:ty, $blob:expr, account) => {
        store_record!(@impl $ty, $blob, self, None);
    };
    ($ty:ty, $blob:expr, per_app) => {
        store_record!(@impl $ty, $blob, self, Some(self.app_external_id.as_str()));
    };
    (@impl $ty:ty, $blob:expr, $self:ident, $app:expr) => {
        impl StoreRecord for $ty {
            const BLOB_TYPE: &'static str = $blob;
            fn record_id(&self) -> &str {
                &self.id
            }
            fn origin(&self) -> &StoreRecordOrigin {
                &self.origin
            }
            fn app_external_id(&$self) -> Option<&str> {
                $app
            }
        }
    };
}

store_record!(StoreApp, blob_type::APP, account);
store_record!(StoreRelease, blob_type::RELEASE, per_app);
store_record!(StoreBuild, blob_type::BUILD, per_app);
store_record!(TeamMember, blob_type::TEAM_MEMBER, account);
store_record!(TesterGroup, blob_type::TESTER_GROUP, per_app);
store_record!(StoreListing, blob_type::LISTING, per_app);

#[cfg(test)]
mod tests {
    use super::*;

    fn json<T: serde::Serialize>(value: &T) -> serde_json::Value {
        serde_json::to_value(value).unwrap()
    }

    #[test]
    fn provider_serializes_as_ios_provider_type_raw_values() {
        assert_eq!(json(&StoreProvider::Apple), "apple");
        assert_eq!(json(&StoreProvider::GooglePlay), "googlePlay");
    }

    #[test]
    fn platform_raw_values() {
        let cases = [
            (StorePlatform::Ios, "ios"),
            (StorePlatform::MacOs, "macOS"),
            (StorePlatform::TvOs, "tvOS"),
            (StorePlatform::VisionOs, "visionOS"),
            (StorePlatform::Android, "android"),
            (StorePlatform::WearOs, "wearOS"),
            (StorePlatform::AndroidTv, "androidTv"),
        ];
        for (platform, raw) in cases {
            assert_eq!(json(&platform), raw);
        }
    }

    #[test]
    fn release_status_raw_values() {
        let cases = [
            (ReleaseStatus::Draft, "draft"),
            (ReleaseStatus::ReadyToSubmit, "readyToSubmit"),
            (ReleaseStatus::InReview, "inReview"),
            (ReleaseStatus::Rejected, "rejected"),
            (ReleaseStatus::ApprovedNotLive, "approvedNotLive"),
            (ReleaseStatus::RollingOut, "rollingOut"),
            (ReleaseStatus::Halted, "halted"),
            (ReleaseStatus::Live, "live"),
            (ReleaseStatus::Replaced, "replaced"),
            (ReleaseStatus::Removed, "removed"),
            (ReleaseStatus::Unknown, "unknown"),
        ];
        for (status, raw) in cases {
            assert_eq!(json(&status), raw);
        }
    }

    #[test]
    fn other_enum_raw_values() {
        assert_eq!(json(&TestingLevel::Internal), "internal");
        assert_eq!(json(&TestingLevel::Closed), "closed");
        assert_eq!(json(&TestingLevel::Open), "open");
        assert_eq!(json(&BuildState::Processing), "processing");
        assert_eq!(json(&BuildState::Valid), "valid");
        assert_eq!(json(&BuildState::Invalid), "invalid");
        assert_eq!(json(&BuildState::Failed), "failed");
        assert_eq!(json(&BuildState::Expired), "expired");
        assert_eq!(json(&BuildState::Unknown), "unknown");
        assert_eq!(json(&MemberState::Active), "active");
        assert_eq!(json(&MemberState::Invited), "invited");
        assert_eq!(json(&MemberState::Expired), "expired");
        let roles = [
            (TeamRole::AccountHolder, "accountHolder"),
            (TeamRole::Admin, "admin"),
            (TeamRole::AppManager, "appManager"),
            (TeamRole::Developer, "developer"),
            (TeamRole::Marketing, "marketing"),
            (TeamRole::Finance, "finance"),
            (TeamRole::Sales, "sales"),
            (TeamRole::Support, "support"),
            (TeamRole::Reports, "reports"),
        ];
        for (role, raw) in roles {
            assert_eq!(json(&role), raw);
        }
    }

    #[test]
    fn channel_and_access_are_kind_tagged() {
        assert_eq!(
            json(&ReleaseChannel::Production),
            serde_json::json!({"kind": "production"})
        );
        assert_eq!(
            json(&ReleaseChannel::Testing {
                level: TestingLevel::Closed,
                name: "alpha".into()
            }),
            serde_json::json!({"kind": "testing", "level": "closed", "name": "alpha"})
        );
        assert_eq!(json(&AppAccess::All), serde_json::json!({"kind": "all"}));
        assert_eq!(
            json(&AppAccess::Apps {
                app_external_ids: vec!["1".into()]
            }),
            serde_json::json!({"kind": "apps", "appExternalIds": ["1"]})
        );
    }

    #[test]
    fn details_are_keyed_by_store() {
        let details = StoreAppDetails::GooglePlay {
            raw_platform: Some("ANDROID".into()),
        };
        assert_eq!(
            json(&details),
            serde_json::json!({"googlePlay": {"rawPlatform": "ANDROID"}})
        );
        let details = StoreListingDetails::AppStore {
            version_localization_id: None,
            app_info_localization_id: Some("ail".into()),
            privacy_policy_url: None,
        };
        assert_eq!(
            json(&details),
            serde_json::json!({"appStore": {
                "versionLocalizationId": null,
                "appInfoLocalizationId": "ail",
                "privacyPolicyUrl": null
            }})
        );
    }

    #[test]
    fn record_id_joins_account_and_external_id() {
        let origin = StoreRecordOrigin::new("acct", StoreProvider::GooglePlay, "com.example");
        assert_eq!(origin.record_id(), "acct.com.example");
    }

    #[test]
    fn release_notes_serialize_with_sorted_keys() {
        let mut notes = HashMap::new();
        for locale in ["pt-BR", "de-DE", "en-US", "ja-JP"] {
            notes.insert(locale.to_string(), locale.to_lowercase());
        }
        let mut out = Vec::new();
        sorted_map(&notes, &mut serde_json::Serializer::new(&mut out)).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            r#"{"de-DE":"de-de","en-US":"en-us","ja-JP":"ja-jp","pt-BR":"pt-br"}"#
        );
    }
}
