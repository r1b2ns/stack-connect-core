//! App Store Connect → shared Stores records (`domain::stores`). Pure mapping
//! functions over the existing App Store facet types; no I/O.
//!
//! The release status follows the plan's mapping table
//! (`docs/plans/unified-account-categories.md`); every raw ASC value stays in
//! the record's `details`.

use std::collections::{BTreeMap, HashMap};

use super::client::AppInfoListing;
use crate::domain::stores::{
    AppAccess, BuildState, MemberState, ReleaseChannel, ReleaseStatus, Rollout, StoreApp,
    StoreAppDetails, StoreBuild, StoreBuildDetails, StoreListing, StoreListingDetails,
    StorePlatform, StoreProvider, StoreRecordOrigin, StoreRelease, StoreReleaseDetails, TeamMember,
    TeamMemberDetails, TeamRole, TesterGroup, TesterGroupDetails, TestingLevel,
    STORES_SCHEMA_VERSION,
};
use crate::domain::{
    AppInfo, AppInfoLocalizationInfo, AppStoreLocalizationInfo, AppStoreVersionInfo, BetaGroupInfo,
    BuildInfo, PhasedReleaseInfo, UserInfo,
};

const PROVIDER: StoreProvider = StoreProvider::Apple;

/// Share of users an App Store phased release reaches on each day (Apple's
/// fixed 7-day schedule: 1%, 2%, 5%, 10%, 20%, 50%, 100%).
const PHASED_RELEASE_SCHEDULE: [f64; 7] = [0.01, 0.02, 0.05, 0.10, 0.20, 0.50, 1.0];

fn origin(account_id: &str, external_id: &str) -> StoreRecordOrigin {
    StoreRecordOrigin::new(account_id, PROVIDER, external_id)
}

/// ASC platform (`IOS`, `MAC_OS`, `TV_OS`, `VISION_OS`) → [`StorePlatform`];
/// `None` for anything else.
pub(crate) fn platform(raw: Option<&str>) -> Option<StorePlatform> {
    match raw? {
        "IOS" => Some(StorePlatform::Ios),
        "MAC_OS" => Some(StorePlatform::MacOs),
        "TV_OS" => Some(StorePlatform::TvOs),
        "VISION_OS" => Some(StorePlatform::VisionOs),
        _ => None,
    }
}

/// An app of the account. ASC's app list carries no platform, so
/// `platforms` is empty.
pub(crate) fn app(account_id: &str, app: &AppInfo) -> StoreApp {
    let origin = origin(account_id, &app.id);
    StoreApp {
        id: origin.record_id(),
        origin,
        schema_version: STORES_SCHEMA_VERSION,
        name: app.name.clone(),
        identifier: app.bundle_id.clone(),
        platforms: platform(app.platform.as_deref()).into_iter().collect(),
        details: Some(StoreAppDetails::AppStore {
            raw_platform: app.platform.clone(),
        }),
    }
}

/// The ASC states in which a version is on sale, so its phased release
/// decides between `live`, `rollingOut` and `halted`.
const ON_SALE_STATES: [&str; 3] = [
    "READY_FOR_SALE",
    "PREORDER_READY_FOR_SALE",
    "READY_FOR_DISTRIBUTION",
];

/// The raw state the status table maps: `appStoreState`, else
/// `appVersionState` (ASC's newer attribute).
fn raw_state(version: &AppStoreVersionInfo) -> Option<&str> {
    version
        .app_store_state
        .as_deref()
        .or(version.app_version_state.as_deref())
}

/// Whether the version's phased release must be read to decide its status
/// (it is on sale).
pub(crate) fn needs_phased_release(version: &AppStoreVersionInfo) -> bool {
    raw_state(version).is_some_and(|state| ON_SALE_STATES.contains(&state))
}

/// The release status mapping table, App Store column. `state` is
/// `appStoreState` (or `appVersionState`), `phased_state` the
/// `phasedReleaseState` of an on-sale version's phased release.
///
/// `appVersionState` spellings that differ from `appStoreState` are mapped to
/// the same row (`PROCESSING_FOR_DISTRIBUTION` = `PROCESSING_FOR_APP_STORE`,
/// `READY_FOR_DISTRIBUTION` = `READY_FOR_SALE`). Unknown states are
/// [`ReleaseStatus::Unknown`].
pub(crate) fn release_status(state: Option<&str>, phased_state: Option<&str>) -> ReleaseStatus {
    match state {
        Some("PREPARE_FOR_SUBMISSION" | "DEVELOPER_REJECTED") => ReleaseStatus::Draft,
        Some("READY_FOR_REVIEW" | "WAITING_FOR_EXPORT_COMPLIANCE") => ReleaseStatus::ReadyToSubmit,
        Some(
            "WAITING_FOR_REVIEW"
            | "IN_REVIEW"
            | "PROCESSING_FOR_APP_STORE"
            | "PROCESSING_FOR_DISTRIBUTION",
        ) => ReleaseStatus::InReview,
        Some("REJECTED" | "METADATA_REJECTED" | "INVALID_BINARY") => ReleaseStatus::Rejected,
        Some(
            "PENDING_DEVELOPER_RELEASE" | "PENDING_APPLE_RELEASE" | "ACCEPTED" | "PENDING_CONTRACT",
        ) => ReleaseStatus::ApprovedNotLive,
        Some(s) if ON_SALE_STATES.contains(&s) => match phased_state {
            Some("ACTIVE") => ReleaseStatus::RollingOut,
            Some("PAUSED") => ReleaseStatus::Halted,
            _ => ReleaseStatus::Live,
        },
        Some("REPLACED_WITH_NEW_VERSION") => ReleaseStatus::Replaced,
        Some("REMOVED_FROM_SALE" | "DEVELOPER_REMOVED_FROM_SALE") => ReleaseStatus::Removed,
        _ => ReleaseStatus::Unknown,
    }
}

/// The rollout of an active or paused phased release: `phase` is the current
/// day, `fraction` the share of Apple's 7-day schedule for that day (`None`
/// before day 1). `None` for an inactive or completed phased release.
pub(crate) fn rollout(phased: &PhasedReleaseInfo) -> Option<Rollout> {
    let is_paused = match phased.state.as_deref() {
        Some("ACTIVE") => false,
        Some("PAUSED") => true,
        _ => return None,
    };
    let fraction = phased
        .current_day_number
        .and_then(|day| usize::try_from(day).ok())
        .and_then(|day| day.checked_sub(1))
        .map(|index| PHASED_RELEASE_SCHEDULE[index.min(PHASED_RELEASE_SCHEDULE.len() - 1)]);
    Some(Rollout {
        fraction,
        is_paused,
        phase: phased.current_day_number,
    })
}

/// An App Store version as a production release. `phased` is the version's
/// phased release, read only for on-sale versions
/// ([`needs_phased_release`]). Release notes and the build number are not in
/// the version list: `release_notes` and `build_numbers` are empty (the notes
/// are the listings' `whatsNew`).
pub(crate) fn release(
    account_id: &str,
    version: &AppStoreVersionInfo,
    phased: Option<&PhasedReleaseInfo>,
) -> StoreRelease {
    let origin = origin(account_id, &version.id);
    let phased_state = phased.and_then(|p| p.state.as_deref());
    StoreRelease {
        id: origin.record_id(),
        origin,
        schema_version: STORES_SCHEMA_VERSION,
        app_external_id: version.app_id.clone(),
        version_name: version.version_string.clone(),
        build_numbers: Vec::new(),
        channel: ReleaseChannel::Production,
        status: release_status(raw_state(version), phased_state),
        rollout: phased.and_then(rollout),
        release_notes: HashMap::new(),
        platform: platform(version.platform.as_deref()),
        created_at: version.created_date.clone(),
        details: Some(StoreReleaseDetails::AppStore {
            raw_state: version.app_store_state.clone(),
            app_version_state: version.app_version_state.clone(),
            copyright: version.copyright.clone(),
            release_type: version.release_type.clone(),
            raw_platform: version.platform.clone(),
            phased_release_id: phased.map(|p| p.id.clone()),
            phased_release_state: phased.and_then(|p| p.state.clone()),
            phased_release_start_date: phased.and_then(|p| p.start_date.clone()),
            phased_release_total_pause_duration: phased.and_then(|p| p.total_pause_duration),
        }),
    }
}

/// A build's normalized state: `expired` wins, then `processingState`.
pub(crate) fn build_state(expired: Option<bool>, processing_state: Option<&str>) -> BuildState {
    if expired == Some(true) {
        return BuildState::Expired;
    }
    match processing_state {
        Some("PROCESSING") => BuildState::Processing,
        Some("VALID") => BuildState::Valid,
        Some("INVALID") => BuildState::Invalid,
        Some("FAILED") => BuildState::Failed,
        _ => BuildState::Unknown,
    }
}

/// An App Store Connect build. `build_number` is the build `version`
/// attribute (empty when absent).
pub(crate) fn build(account_id: &str, app_external_id: &str, build: &BuildInfo) -> StoreBuild {
    let origin = origin(account_id, &build.id);
    StoreBuild {
        id: origin.record_id(),
        origin,
        schema_version: STORES_SCHEMA_VERSION,
        app_external_id: app_external_id.to_string(),
        build_number: build.version.clone().unwrap_or_default(),
        version_name: build.marketing_version.clone(),
        platform: platform(build.platform.as_deref()),
        uploaded_at: build.uploaded_date.clone(),
        expires_at: build.expiration_date.clone(),
        state: build_state(build.expired, build.processing_state.as_deref()),
        icon_url: build.icon_url.clone(),
        details: Some(StoreBuildDetails::AppStore {
            raw_processing_state: build.processing_state.clone(),
            expired: build.expired,
            min_os_version: build.min_os_version.clone(),
            external_build_state: build.external_build_state.clone(),
            internal_build_state: build.internal_build_state.clone(),
            beta_review_state: build.beta_review_state.clone(),
            build_audience_type: build.build_audience_type.clone(),
            uses_non_exempt_encryption: build.uses_non_exempt_encryption,
        }),
    }
}

/// ASC role → [`TeamRole`]; `None` for roles without a normalized
/// counterpart (`CREATE_APPS`, `CLOUD_MANAGED_*`, `GENERATE_INDIVIDUAL_KEYS`,
/// …), which stay in `details.rawRoles`.
pub(crate) fn team_role(raw: &str) -> Option<TeamRole> {
    Some(match raw {
        "ACCOUNT_HOLDER" => TeamRole::AccountHolder,
        "ADMIN" => TeamRole::Admin,
        "APP_MANAGER" => TeamRole::AppManager,
        "DEVELOPER" => TeamRole::Developer,
        "MARKETING" => TeamRole::Marketing,
        "FINANCE" => TeamRole::Finance,
        "SALES" => TeamRole::Sales,
        "CUSTOMER_SUPPORT" => TeamRole::Support,
        "ACCESS_TO_REPORTS" => TeamRole::Reports,
        _ => return None,
    })
}

/// Normalized roles, sorted, without duplicates.
fn team_roles<'a>(raw: impl IntoIterator<Item = &'a String>) -> Vec<TeamRole> {
    let mut roles: Vec<TeamRole> = raw.into_iter().filter_map(|r| team_role(r)).collect();
    roles.sort_unstable();
    roles.dedup();
    roles
}

/// Whether the member's visible apps must be read: an active member limited
/// to some apps. (Pending invitations are not read; see [`team_member`].)
pub(crate) fn needs_visible_apps(user: &UserInfo) -> bool {
    !user.all_apps_visible && !user.is_pending
}

/// An ASC member or pending invitation. `visible_apps` are the ids read for a
/// member limited to some apps ([`needs_visible_apps`]); a pending
/// invitation limited to some apps gets an empty list (the invitation's
/// visible apps are not read).
pub(crate) fn team_member(
    account_id: &str,
    user: &UserInfo,
    visible_apps: Option<Vec<String>>,
) -> TeamMember {
    let origin = origin(account_id, &user.id);
    let name = match (user.first_name.as_deref(), user.last_name.as_deref()) {
        (None, None) => None,
        (first, last) => Some(
            [first, last]
                .into_iter()
                .flatten()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" "),
        )
        .filter(|name| !name.is_empty()),
    };
    let app_access = if user.all_apps_visible {
        AppAccess::All
    } else {
        AppAccess::Apps {
            app_external_ids: visible_apps.unwrap_or_default(),
        }
    };
    TeamMember {
        id: origin.record_id(),
        origin,
        schema_version: STORES_SCHEMA_VERSION,
        email: user.email.clone(),
        name,
        roles: team_roles(&user.roles),
        app_access,
        state: if user.is_pending {
            MemberState::Invited
        } else {
            MemberState::Active
        },
        expires_at: user.expiration_date.clone(),
        details: Some(TeamMemberDetails::AppStore {
            raw_roles: user.roles.clone(),
            provisioning_allowed: user.provisioning_allowed,
            is_pending: user.is_pending,
        }),
    }
}

/// A TestFlight beta group. Internal groups are `internal`; external groups
/// are `open` with the public link enabled, else `closed`. `tester_count` is
/// not in the group list (`None`).
pub(crate) fn tester_group(account_id: &str, group: &BetaGroupInfo) -> TesterGroup {
    let origin = origin(account_id, &group.id);
    let level = if group.is_internal_group == Some(true) {
        TestingLevel::Internal
    } else if group.public_link_enabled == Some(true) {
        TestingLevel::Open
    } else {
        TestingLevel::Closed
    };
    TesterGroup {
        id: origin.record_id(),
        origin,
        schema_version: STORES_SCHEMA_VERSION,
        app_external_id: group.app_id.clone(),
        name: group.name.clone().unwrap_or_default(),
        level,
        tester_count: None,
        public_link: group.public_link.clone(),
        created_at: group.created_date.clone(),
        details: Some(TesterGroupDetails::AppStore {
            is_internal_group: group.is_internal_group,
            has_access_to_all_builds: group.has_access_to_all_builds,
            public_link_enabled: group.public_link_enabled,
            feedback_enabled: group.feedback_enabled,
        }),
    }
}

/// A `createdDate` (`YYYY-MM-DDTHH:MM:SS[.fff](Z|±HH:MM)`) as Unix seconds,
/// so dates with different UTC offsets compare correctly. `None` when it does
/// not parse.
fn created_instant(raw: &str) -> Option<i64> {
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = raw.get(range)?;
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    };
    let bytes = raw.as_bytes();
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Skip the fraction, then read the zone.
    let mut zone = 19;
    if bytes.get(zone) == Some(&b'.') {
        zone += 1;
        while bytes.get(zone).is_some_and(u8::is_ascii_digit) {
            zone += 1;
        }
    }
    let offset = match raw.get(zone..)? {
        "Z" => 0,
        tz if tz.len() == 6 && tz.as_bytes()[3] == b':' => {
            let sign = match tz.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            sign * (num(zone + 1..zone + 3)? * 3600 + num(zone + 4..zone + 6)? * 60)
        }
        _ => return None,
    };
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// Sorts versions newest first by `createdDate` (parsed, so UTC offsets do
/// not matter), versions without a readable date last, ties by id
/// descending: the same page always gives the same order, whatever order
/// App Store Connect served it in.
pub(crate) fn sort_newest_first(versions: &mut [AppStoreVersionInfo]) {
    versions.sort_by(|a, b| {
        let key = |v: &AppStoreVersionInfo| v.created_date.as_deref().and_then(created_instant);
        match (key(a), key(b)) {
            (Some(x), Some(y)) => y.cmp(&x),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
        .then_with(|| b.created_date.cmp(&a.created_date))
        .then_with(|| b.id.cmp(&a.id))
    });
}

/// Whether the version is live (on sale).
pub(crate) fn is_live(version: &AppStoreVersionInfo) -> bool {
    needs_phased_release(version)
}

/// The versions the listings come from when the host names none: one per
/// platform (raw `platform`, a version without one is its own group), the
/// first live version of that platform, else its first version, from
/// `versions` sorted by [`sort_newest_first`]. Ordered by raw platform.
pub(crate) fn listing_versions(versions: &[AppStoreVersionInfo]) -> Vec<&AppStoreVersionInfo> {
    let mut by_platform: BTreeMap<Option<&str>, &AppStoreVersionInfo> = BTreeMap::new();
    for version in versions {
        let platform = version.platform.as_deref();
        match by_platform.get(&platform) {
            Some(chosen) if is_live(chosen) || !is_live(version) => {}
            _ => {
                by_platform.insert(platform, version);
            }
        }
    }
    by_platform.into_values().collect()
}

/// The app info whose name / subtitle belong with a version: for a live
/// version the live app info (`READY_FOR_DISTRIBUTION` / `READY_FOR_SALE`),
/// for any other version the editable one (neither live nor
/// `REPLACED_WITH_NEW_INFO`). Falls back to the other kind, then to any app
/// info, so a version always gets the app-level text when there is some.
pub(crate) fn listing_app_info(
    infos: &[AppInfoListing],
    version_live: bool,
) -> Option<&AppInfoListing> {
    /// Which kind of app info an app info is.
    #[derive(PartialEq)]
    enum Kind {
        Live,
        Editable,
        Replaced,
    }
    let kind = |info: &AppInfoListing| match info
        .state
        .as_deref()
        .or(info.app_store_state.as_deref())
        .unwrap_or_default()
    {
        s if ON_SALE_STATES.contains(&s) => Kind::Live,
        "REPLACED_WITH_NEW_INFO" => Kind::Replaced,
        _ => Kind::Editable,
    };
    let (wanted, fallback) = if version_live {
        (Kind::Live, Kind::Editable)
    } else {
        (Kind::Editable, Kind::Live)
    };
    infos
        .iter()
        .find(|info| kind(info) == wanted)
        .or_else(|| infos.iter().find(|info| kind(info) == fallback))
        .or_else(|| infos.first())
}

/// The listings of one App Store version, one per locale (sorted): the
/// version localizations (description, keywords, what's new, promotional
/// text, URLs) merged with the app-info localizations (name, subtitle,
/// privacy policy URL). A locale present in only one of them is kept.
///
/// `external_id` is `"{appId}/{versionId}/{locale}"` (`"{appId}/-/{locale}"`
/// without a version).
pub(crate) fn listings(
    account_id: &str,
    app_external_id: &str,
    version_id: Option<&str>,
    version_localizations: &[AppStoreLocalizationInfo],
    app_info_localizations: &[AppInfoLocalizationInfo],
) -> Vec<StoreListing> {
    let mut by_locale: BTreeMap<String, StoreListing> = BTreeMap::new();
    let entry = |locale: &str| -> StoreListing {
        let external_id = format!("{app_external_id}/{}/{locale}", version_id.unwrap_or("-"));
        let origin = origin(account_id, &external_id);
        StoreListing {
            id: origin.record_id(),
            origin,
            schema_version: STORES_SCHEMA_VERSION,
            app_external_id: app_external_id.to_string(),
            release_external_id: version_id.map(str::to_string),
            locale: locale.to_string(),
            title: None,
            subtitle: None,
            description: None,
            keywords: None,
            whats_new: None,
            promotional_text: None,
            marketing_url: None,
            support_url: None,
            details: Some(StoreListingDetails::AppStore {
                version_localization_id: None,
                app_info_localization_id: None,
                privacy_policy_url: None,
            }),
        }
    };

    for loc in version_localizations {
        let Some(locale) = loc.locale.as_deref() else {
            continue;
        };
        let listing = by_locale
            .entry(locale.to_string())
            .or_insert_with(|| entry(locale));
        listing.description = loc.description.clone();
        listing.keywords = loc.keywords.clone();
        listing.whats_new = loc.whats_new.clone();
        listing.promotional_text = loc.promotional_text.clone();
        listing.marketing_url = loc.marketing_url.clone();
        listing.support_url = loc.support_url.clone();
        if let Some(StoreListingDetails::AppStore {
            version_localization_id,
            ..
        }) = &mut listing.details
        {
            *version_localization_id = Some(loc.id.clone());
        }
    }

    for loc in app_info_localizations {
        let listing = by_locale
            .entry(loc.locale.clone())
            .or_insert_with(|| entry(&loc.locale));
        listing.title = loc.name.clone();
        listing.subtitle = loc.subtitle.clone();
        if let Some(StoreListingDetails::AppStore {
            app_info_localization_id,
            privacy_policy_url,
            ..
        }) = &mut listing.details
        {
            *app_info_localization_id = Some(loc.id.clone());
            *privacy_policy_url = loc.privacy_policy_url.clone();
        }
    }

    by_locale.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCT: &str = "acct-1";

    fn version(id: &str, state: Option<&str>) -> AppStoreVersionInfo {
        AppStoreVersionInfo {
            id: id.into(),
            app_id: "app-1".into(),
            platform: Some("IOS".into()),
            app_store_state: state.map(str::to_string),
            app_version_state: None,
            version_string: Some("2.6.0".into()),
            copyright: Some("2026 Acme".into()),
            release_type: Some("MANUAL".into()),
            created_date: Some("2026-12-01T10:00:00Z".into()),
            earliest_release_date: None,
        }
    }

    fn phased(state: &str, day: Option<i32>) -> PhasedReleaseInfo {
        PhasedReleaseInfo {
            id: "pr-1".into(),
            state: Some(state.into()),
            start_date: Some("2026-12-02T00:00:00Z".into()),
            total_pause_duration: Some(0),
            current_day_number: day,
        }
    }

    // --- Status mapping table, App Store column: one test per row. ---

    fn status(state: &str) -> ReleaseStatus {
        release_status(Some(state), None)
    }

    #[test]
    fn row_draft() {
        assert_eq!(status("PREPARE_FOR_SUBMISSION"), ReleaseStatus::Draft);
        assert_eq!(status("DEVELOPER_REJECTED"), ReleaseStatus::Draft);
    }

    #[test]
    fn row_ready_to_submit() {
        assert_eq!(status("READY_FOR_REVIEW"), ReleaseStatus::ReadyToSubmit);
        assert_eq!(
            status("WAITING_FOR_EXPORT_COMPLIANCE"),
            ReleaseStatus::ReadyToSubmit
        );
    }

    #[test]
    fn row_in_review() {
        assert_eq!(status("WAITING_FOR_REVIEW"), ReleaseStatus::InReview);
        assert_eq!(status("IN_REVIEW"), ReleaseStatus::InReview);
        assert_eq!(status("PROCESSING_FOR_APP_STORE"), ReleaseStatus::InReview);
        assert_eq!(
            status("PROCESSING_FOR_DISTRIBUTION"),
            ReleaseStatus::InReview
        );
    }

    #[test]
    fn row_rejected() {
        assert_eq!(status("REJECTED"), ReleaseStatus::Rejected);
        assert_eq!(status("METADATA_REJECTED"), ReleaseStatus::Rejected);
        assert_eq!(status("INVALID_BINARY"), ReleaseStatus::Rejected);
    }

    #[test]
    fn row_approved_not_live() {
        for state in [
            "PENDING_DEVELOPER_RELEASE",
            "PENDING_APPLE_RELEASE",
            "ACCEPTED",
            "PENDING_CONTRACT",
        ] {
            assert_eq!(status(state), ReleaseStatus::ApprovedNotLive, "{state}");
        }
    }

    #[test]
    fn row_rolling_out() {
        assert_eq!(
            release_status(Some("READY_FOR_SALE"), Some("ACTIVE")),
            ReleaseStatus::RollingOut
        );
    }

    #[test]
    fn row_halted() {
        assert_eq!(
            release_status(Some("READY_FOR_SALE"), Some("PAUSED")),
            ReleaseStatus::Halted
        );
    }

    #[test]
    fn row_live() {
        assert_eq!(status("READY_FOR_SALE"), ReleaseStatus::Live);
        assert_eq!(status("PREORDER_READY_FOR_SALE"), ReleaseStatus::Live);
        assert_eq!(status("READY_FOR_DISTRIBUTION"), ReleaseStatus::Live);
        assert_eq!(
            release_status(Some("READY_FOR_SALE"), Some("COMPLETE")),
            ReleaseStatus::Live
        );
        assert_eq!(
            release_status(Some("READY_FOR_SALE"), Some("INACTIVE")),
            ReleaseStatus::Live
        );
    }

    #[test]
    fn row_replaced() {
        assert_eq!(status("REPLACED_WITH_NEW_VERSION"), ReleaseStatus::Replaced);
    }

    #[test]
    fn row_removed() {
        assert_eq!(status("REMOVED_FROM_SALE"), ReleaseStatus::Removed);
        assert_eq!(
            status("DEVELOPER_REMOVED_FROM_SALE"),
            ReleaseStatus::Removed
        );
    }

    #[test]
    fn unknown_or_missing_state_is_unknown_never_guessed() {
        assert_eq!(status("SOMETHING_NEW"), ReleaseStatus::Unknown);
        assert_eq!(release_status(None, None), ReleaseStatus::Unknown);
    }

    #[test]
    fn phased_state_only_matters_on_sale() {
        assert_eq!(
            release_status(Some("PENDING_DEVELOPER_RELEASE"), Some("ACTIVE")),
            ReleaseStatus::ApprovedNotLive
        );
    }

    #[test]
    fn app_version_state_is_the_fallback() {
        let mut v = version("v", None);
        v.app_version_state = Some("READY_FOR_DISTRIBUTION".into());
        assert!(needs_phased_release(&v));
        assert_eq!(release(ACCT, &v, None).status, ReleaseStatus::Live);
        v.app_store_state = Some("IN_REVIEW".into());
        assert_eq!(release(ACCT, &v, None).status, ReleaseStatus::InReview);
    }

    // --- Mappers ---

    #[test]
    fn platforms() {
        assert_eq!(platform(Some("IOS")), Some(StorePlatform::Ios));
        assert_eq!(platform(Some("MAC_OS")), Some(StorePlatform::MacOs));
        assert_eq!(platform(Some("TV_OS")), Some(StorePlatform::TvOs));
        assert_eq!(platform(Some("VISION_OS")), Some(StorePlatform::VisionOs));
        assert_eq!(platform(Some("WATCH_OS")), None);
        assert_eq!(platform(None), None);
    }

    #[test]
    fn app_maps_identity_and_origin() {
        let info = AppInfo {
            id: "123".into(),
            name: "Acme".into(),
            bundle_id: "com.acme".into(),
            platform: None,
        };
        let app = app(ACCT, &info);
        assert_eq!(app.id, "acct-1.123");
        assert_eq!(app.origin.external_id, "123");
        assert_eq!(app.origin.provider, StoreProvider::Apple);
        assert_eq!(app.identifier, "com.acme");
        assert!(app.platforms.is_empty());
        assert_eq!(app.schema_version, 1);
    }

    #[test]
    fn live_version_with_active_phased_release_is_rolling_out() {
        let v = version("v1", Some("READY_FOR_SALE"));
        let p = phased("ACTIVE", Some(3));
        let r = release(ACCT, &v, Some(&p));
        assert_eq!(r.status, ReleaseStatus::RollingOut);
        assert_eq!(
            r.rollout,
            Some(Rollout {
                fraction: Some(0.05),
                is_paused: false,
                phase: Some(3)
            })
        );
        assert_eq!(r.channel, ReleaseChannel::Production);
        assert_eq!(r.platform, Some(StorePlatform::Ios));
        assert_eq!(r.app_external_id, "app-1");
        assert_eq!(r.version_name.as_deref(), Some("2.6.0"));
        match r.details {
            Some(StoreReleaseDetails::AppStore {
                raw_state,
                phased_release_state,
                ..
            }) => {
                assert_eq!(raw_state.as_deref(), Some("READY_FOR_SALE"));
                assert_eq!(phased_release_state.as_deref(), Some("ACTIVE"));
            }
            other => panic!("unexpected details {other:?}"),
        }
    }

    #[test]
    fn rollout_follows_apples_schedule_and_pauses() {
        assert_eq!(
            rollout(&phased("ACTIVE", Some(1))).unwrap().fraction,
            Some(0.01)
        );
        assert_eq!(
            rollout(&phased("ACTIVE", Some(7))).unwrap().fraction,
            Some(1.0)
        );
        assert_eq!(
            rollout(&phased("ACTIVE", Some(9))).unwrap().fraction,
            Some(1.0)
        );
        assert_eq!(rollout(&phased("ACTIVE", Some(0))).unwrap().fraction, None);
        assert_eq!(rollout(&phased("ACTIVE", None)).unwrap().fraction, None);
        assert!(rollout(&phased("PAUSED", Some(2))).unwrap().is_paused);
        assert_eq!(rollout(&phased("COMPLETE", Some(7))), None);
        assert_eq!(rollout(&phased("INACTIVE", None)), None);
    }

    #[test]
    fn build_maps_states() {
        assert_eq!(build_state(Some(true), Some("VALID")), BuildState::Expired);
        assert_eq!(
            build_state(None, Some("PROCESSING")),
            BuildState::Processing
        );
        assert_eq!(build_state(Some(false), Some("VALID")), BuildState::Valid);
        assert_eq!(build_state(None, Some("INVALID")), BuildState::Invalid);
        assert_eq!(build_state(None, Some("FAILED")), BuildState::Failed);
        assert_eq!(build_state(None, Some("NEW")), BuildState::Unknown);
    }

    #[test]
    fn build_maps_fields() {
        let info = BuildInfo {
            id: "b1".into(),
            app_id: "app-1".into(),
            version: Some("42".into()),
            uploaded_date: Some("2026-12-01T00:00:00Z".into()),
            expired: Some(false),
            processing_state: Some("VALID".into()),
            min_os_version: Some("17.0".into()),
            expiration_date: Some("2027-03-01T00:00:00Z".into()),
            marketing_version: Some("2.6.0".into()),
            platform: Some("IOS".into()),
            external_build_state: None,
            internal_build_state: Some("IN_BETA_TESTING".into()),
            auto_notify_enabled: None,
            beta_review_state: None,
            submitted_date: None,
            computed_min_mac_os_version: None,
            computed_min_vision_os_version: None,
            build_audience_type: Some("APP_STORE_ELIGIBLE".into()),
            uses_non_exempt_encryption: Some(false),
            icon_url: Some("https://x/icon.png".into()),
        };
        let b = build(ACCT, "app-1", &info);
        assert_eq!(b.id, "acct-1.b1");
        assert_eq!(b.build_number, "42");
        assert_eq!(b.version_name.as_deref(), Some("2.6.0"));
        assert_eq!(b.state, BuildState::Valid);
        assert_eq!(b.platform, Some(StorePlatform::Ios));
        assert_eq!(b.icon_url.as_deref(), Some("https://x/icon.png"));
    }

    fn user(id: &str, roles: &[&str], all: bool, pending: bool) -> UserInfo {
        UserInfo {
            id: id.into(),
            first_name: Some("Ada".into()),
            last_name: Some("Lovelace".into()),
            email: Some("ada@example.com".into()),
            roles: roles.iter().map(|r| r.to_string()).collect(),
            all_apps_visible: all,
            provisioning_allowed: true,
            is_pending: pending,
            expiration_date: pending.then(|| "2026-12-31T00:00:00Z".to_string()),
        }
    }

    #[test]
    fn team_member_normalizes_roles_and_access() {
        let u = user(
            "u1",
            &["DEVELOPER", "ADMIN", "CREATE_APPS", "ADMIN"],
            true,
            false,
        );
        let m = team_member(ACCT, &u, None);
        assert_eq!(m.roles, vec![TeamRole::Admin, TeamRole::Developer]);
        assert_eq!(m.app_access, AppAccess::All);
        assert_eq!(m.state, MemberState::Active);
        assert_eq!(m.name.as_deref(), Some("Ada Lovelace"));
        match m.details {
            Some(TeamMemberDetails::AppStore { raw_roles, .. }) => {
                assert_eq!(raw_roles, ["DEVELOPER", "ADMIN", "CREATE_APPS", "ADMIN"]);
            }
            other => panic!("unexpected details {other:?}"),
        }
    }

    #[test]
    fn every_asc_role_maps() {
        let cases = [
            ("ACCOUNT_HOLDER", TeamRole::AccountHolder),
            ("ADMIN", TeamRole::Admin),
            ("APP_MANAGER", TeamRole::AppManager),
            ("DEVELOPER", TeamRole::Developer),
            ("MARKETING", TeamRole::Marketing),
            ("FINANCE", TeamRole::Finance),
            ("SALES", TeamRole::Sales),
            ("CUSTOMER_SUPPORT", TeamRole::Support),
            ("ACCESS_TO_REPORTS", TeamRole::Reports),
        ];
        for (raw, role) in cases {
            assert_eq!(team_role(raw), Some(role), "{raw}");
        }
        assert_eq!(team_role("GENERATE_INDIVIDUAL_KEYS"), None);
    }

    #[test]
    fn limited_member_and_invitation() {
        let member = user("u2", &["MARKETING"], false, false);
        assert!(needs_visible_apps(&member));
        let m = team_member(ACCT, &member, Some(vec!["app-1".into()]));
        assert_eq!(
            m.app_access,
            AppAccess::Apps {
                app_external_ids: vec!["app-1".into()]
            }
        );

        let invite = user("inv", &["DEVELOPER"], false, true);
        assert!(!needs_visible_apps(&invite));
        let m = team_member(ACCT, &invite, None);
        assert_eq!(m.state, MemberState::Invited);
        assert_eq!(m.expires_at.as_deref(), Some("2026-12-31T00:00:00Z"));
        assert_eq!(
            m.app_access,
            AppAccess::Apps {
                app_external_ids: vec![]
            }
        );
    }

    #[test]
    fn member_without_names_has_no_name() {
        let mut u = user("u3", &[], true, false);
        u.first_name = None;
        u.last_name = None;
        assert_eq!(team_member(ACCT, &u, None).name, None);
        u.first_name = Some("Ada".into());
        assert_eq!(team_member(ACCT, &u, None).name.as_deref(), Some("Ada"));
    }

    fn group(internal: Option<bool>, public: Option<bool>) -> BetaGroupInfo {
        BetaGroupInfo {
            id: "g1".into(),
            app_id: "app-1".into(),
            name: Some("QA".into()),
            created_date: None,
            is_internal_group: internal,
            has_access_to_all_builds: None,
            public_link_enabled: public,
            public_link: public
                .filter(|p| *p)
                .map(|_| "https://testflight.apple.com/join/x".into()),
            feedback_enabled: None,
        }
    }

    #[test]
    fn tester_group_levels() {
        assert_eq!(
            tester_group(ACCT, &group(Some(true), None)).level,
            TestingLevel::Internal
        );
        assert_eq!(
            tester_group(ACCT, &group(Some(false), Some(true))).level,
            TestingLevel::Open
        );
        assert_eq!(
            tester_group(ACCT, &group(Some(false), Some(false))).level,
            TestingLevel::Closed
        );
        let g = tester_group(ACCT, &group(None, None));
        assert_eq!(g.level, TestingLevel::Closed);
        assert_eq!(g.name, "QA");
        assert_eq!(g.app_external_id, "app-1");
        assert_eq!(g.tester_count, None);
    }

    fn ids(versions: &[&AppStoreVersionInfo]) -> Vec<String> {
        versions.iter().map(|v| v.id.clone()).collect()
    }

    fn dated(id: &str, platform: &str, state: &str, created: Option<&str>) -> AppStoreVersionInfo {
        let mut v = version(id, Some(state));
        v.platform = Some(platform.into());
        v.created_date = created.map(str::to_string);
        v
    }

    #[test]
    fn listing_versions_prefer_live_per_platform() {
        let versions = vec![
            version("new", Some("PREPARE_FOR_SUBMISSION")),
            version("live", Some("READY_FOR_SALE")),
        ];
        assert_eq!(ids(&listing_versions(&versions)), ["live"]);
        assert_eq!(ids(&listing_versions(&versions[..1])), ["new"]);
        assert!(listing_versions(&[]).is_empty());
    }

    /// Finding: one unsorted page and one listing version for every platform
    /// made a multi-platform app's listing flip between syncs. Whatever order
    /// the page comes in, each platform gets its own stable version.
    #[test]
    fn listing_versions_are_stable_per_platform_whatever_the_page_order() {
        let page = vec![
            dated(
                "ios-old-live",
                "IOS",
                "READY_FOR_SALE",
                Some("2025-01-01T00:00:00-08:00"),
            ),
            dated(
                "mac-draft",
                "MAC_OS",
                "PREPARE_FOR_SUBMISSION",
                Some("2026-11-01T00:00:00Z"),
            ),
            dated(
                "ios-live",
                "IOS",
                "READY_FOR_SALE",
                Some("2026-06-01T00:00:00-07:00"),
            ),
            dated(
                "ios-draft",
                "IOS",
                "PREPARE_FOR_SUBMISSION",
                Some("2026-12-01T00:00:00Z"),
            ),
            dated(
                "mac-older",
                "MAC_OS",
                "REPLACED_WITH_NEW_VERSION",
                Some("2026-01-01T00:00:00Z"),
            ),
            dated("tv-undated", "TV_OS", "PREPARE_FOR_SUBMISSION", None),
        ];
        let mut expected = None;
        // Every rotation of the page gives the same choice.
        for shift in 0..page.len() {
            let mut rotated = page.clone();
            rotated.rotate_left(shift);
            sort_newest_first(&mut rotated);
            let chosen = ids(&listing_versions(&rotated));
            assert_eq!(chosen, ["ios-live", "mac-draft", "tv-undated"]);
            let order: Vec<_> = rotated.iter().map(|v| v.id.clone()).collect();
            match &expected {
                None => expected = Some(order),
                Some(first) => assert_eq!(&order, first),
            }
        }
    }

    #[test]
    fn sort_newest_first_reads_utc_offsets_and_puts_undated_last() {
        let mut versions = vec![
            dated("undated", "IOS", "READY_FOR_SALE", None),
            // 08:30Z
            dated(
                "a",
                "IOS",
                "READY_FOR_SALE",
                Some("2026-12-01T01:30:00.000-07:00"),
            ),
            // 09:00Z: newest although its text sorts first.
            dated(
                "b",
                "IOS",
                "READY_FOR_SALE",
                Some("2026-12-01T00:00:00-09:00"),
            ),
            dated("junk", "IOS", "READY_FOR_SALE", Some("yesterday")),
        ];
        sort_newest_first(&mut versions);
        let order: Vec<_> = versions.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(order, ["b", "a", "junk", "undated"]);
    }

    #[test]
    fn created_instant_parses_rfc3339() {
        assert_eq!(created_instant("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(created_instant("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(
            created_instant("2000-03-01T00:00:00.123Z"),
            Some(951_868_800)
        );
        assert_eq!(
            created_instant("2026-12-01T10:00:00-08:00"),
            Some(1_796_148_000)
        );
        assert_eq!(created_instant("2026-13-01T10:00:00Z"), None);
        assert_eq!(created_instant("2026-12-01 10:00:00Z"), None);
        assert_eq!(created_instant("2026-12-01T10:00:00"), None);
        assert_eq!(created_instant(""), None);
    }

    fn info(id: &str, state: Option<&str>, app_store_state: Option<&str>) -> AppInfoListing {
        AppInfoListing {
            id: id.into(),
            state: state.map(str::to_string),
            app_store_state: app_store_state.map(str::to_string),
            localizations: vec![],
        }
    }

    /// Finding: `appInfos?limit=1` took an arbitrary app info, so a live
    /// version could show the draft name / subtitle (and the reverse).
    #[test]
    fn listing_app_info_matches_the_version_state() {
        let infos = vec![
            info("editable", Some("PREPARE_FOR_SUBMISSION"), None),
            info("old", Some("REPLACED_WITH_NEW_INFO"), None),
            info("live", Some("READY_FOR_DISTRIBUTION"), None),
        ];
        assert_eq!(listing_app_info(&infos, true).unwrap().id, "live");
        assert_eq!(listing_app_info(&infos, false).unwrap().id, "editable");

        // The deprecated `appStoreState` alone also tells live apart.
        let legacy = vec![
            info("live", None, Some("READY_FOR_SALE")),
            info("editable", None, Some("PREPARE_FOR_SUBMISSION")),
        ];
        assert_eq!(listing_app_info(&legacy, true).unwrap().id, "live");
        assert_eq!(listing_app_info(&legacy, false).unwrap().id, "editable");

        // Only one kind: it is used for both.
        let only_live = vec![info("live", Some("READY_FOR_DISTRIBUTION"), None)];
        assert_eq!(listing_app_info(&only_live, false).unwrap().id, "live");
        let only_new = vec![info("new", Some("PREPARE_FOR_SUBMISSION"), None)];
        assert_eq!(listing_app_info(&only_new, true).unwrap().id, "new");
        let only_replaced = vec![info("old", Some("REPLACED_WITH_NEW_INFO"), None)];
        assert_eq!(listing_app_info(&only_replaced, true).unwrap().id, "old");
        assert!(listing_app_info(&[], true).is_none());
    }

    #[test]
    fn listings_merge_version_and_app_info_by_locale() {
        let version_locs = vec![AppStoreLocalizationInfo {
            id: "vl-en".into(),
            locale: Some("en-US".into()),
            description: Some("Desc".into()),
            keywords: Some("a,b".into()),
            promotional_text: Some("Promo".into()),
            support_url: Some("https://s".into()),
            marketing_url: Some("https://m".into()),
            whats_new: Some("Fixes".into()),
        }];
        let app_info_localizations = vec![
            AppInfoLocalizationInfo {
                id: "ail-en".into(),
                locale: "en-US".into(),
                name: Some("Acme".into()),
                subtitle: Some("Best".into()),
                privacy_policy_url: Some("https://p".into()),
                privacy_choices_url: None,
                privacy_policy_text: None,
            },
            AppInfoLocalizationInfo {
                id: "ail-de".into(),
                locale: "de-DE".into(),
                name: Some("Acme DE".into()),
                subtitle: None,
                privacy_policy_url: None,
                privacy_choices_url: None,
                privacy_policy_text: None,
            },
        ];
        let out = listings(
            ACCT,
            "app-1",
            Some("v1"),
            &version_locs,
            &app_info_localizations,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].locale, "de-DE");
        assert_eq!(out[0].title.as_deref(), Some("Acme DE"));
        assert_eq!(out[0].description, None);
        let en = &out[1];
        assert_eq!(en.id, "acct-1.app-1/v1/en-US");
        assert_eq!(en.release_external_id.as_deref(), Some("v1"));
        assert_eq!(en.title.as_deref(), Some("Acme"));
        assert_eq!(en.subtitle.as_deref(), Some("Best"));
        assert_eq!(en.description.as_deref(), Some("Desc"));
        assert_eq!(en.keywords.as_deref(), Some("a,b"));
        assert_eq!(en.whats_new.as_deref(), Some("Fixes"));
        assert_eq!(en.promotional_text.as_deref(), Some("Promo"));
        assert_eq!(
            en.details,
            Some(StoreListingDetails::AppStore {
                version_localization_id: Some("vl-en".into()),
                app_info_localization_id: Some("ail-en".into()),
                privacy_policy_url: Some("https://p".into()),
            })
        );
    }

    #[test]
    fn listings_without_version_use_a_dash() {
        let out = listings(
            ACCT,
            "app-1",
            None,
            &[AppStoreLocalizationInfo {
                id: "vl".into(),
                locale: Some("en-US".into()),
                description: None,
                keywords: None,
                promotional_text: None,
                support_url: None,
                marketing_url: None,
                whats_new: None,
            }],
            &[],
        );
        assert_eq!(out[0].origin.external_id, "app-1/-/en-US");
        assert_eq!(out[0].release_external_id, None);
    }
}
