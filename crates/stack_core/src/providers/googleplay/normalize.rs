//! Google Play → shared Stores records (`domain::stores`). Pure mapping
//! functions over the existing Play facet types; no I/O.
//!
//! A Play release is read from two places and joined here: the track in an
//! edit ([`TrackReleaseInfo`]: status, rollout fraction, notes) and the
//! edit-free release summaries ([`ReleaseSummaryInfo`]: the review /
//! lifecycle state). The release status follows the plan's mapping table
//! (`docs/plans/unified-account-categories.md`); raw values stay in `details`.

use std::collections::{HashMap, HashSet};

use crate::domain::stores::{
    AppAccess, BuildState, MemberState, ReleaseChannel, ReleaseStatus, Rollout, StoreApp,
    StoreAppDetails, StoreBuild, StoreBuildDetails, StoreListing, StoreListingDetails,
    StorePlatform, StoreProvider, StoreRecordOrigin, StoreRelease, StoreReleaseDetails, TeamMember,
    TeamMemberDetails, TeamRole, TesterGroup, TesterGroupDetails, TestingLevel,
    STORES_SCHEMA_VERSION,
};
use crate::domain::{
    AppInfo, BundleInfo, PlayUserInfo, ReleaseSummaryInfo, StoreListingInfo, TrackInfo,
    TrackReleaseInfo,
};

const PROVIDER: StoreProvider = StoreProvider::GooglePlay;

/// Google's prefix on every `releaseLifecycleState` value.
const LIFECYCLE_PREFIX: &str = "RELEASE_LIFECYCLE_STATE_";

fn origin(account_id: &str, external_id: &str) -> StoreRecordOrigin {
    StoreRecordOrigin::new(account_id, PROVIDER, external_id)
}

/// A Play app (always Android; form factors are per track).
pub(crate) fn app(account_id: &str, app: &AppInfo) -> StoreApp {
    let origin = origin(account_id, &app.id);
    StoreApp {
        id: origin.record_id(),
        origin,
        schema_version: STORES_SCHEMA_VERSION,
        name: app.name.clone(),
        identifier: app.bundle_id.clone(),
        platforms: vec![StorePlatform::Android],
        details: Some(StoreAppDetails::GooglePlay {
            raw_platform: app.platform.clone(),
        }),
    }
}

/// The channel and platform of a Play track. A form-factor prefix
/// (`wear:`, `tv:`) picks Wear OS / Android TV; any other prefix
/// (`automotive:`, …) stays Android. The base name decides the channel:
/// `production` → production, `beta` → open testing, `internal` → internal
/// testing, `alpha` and custom tracks → closed testing. `name` is the full
/// raw track name.
pub(crate) fn track_channel(track: &str) -> (ReleaseChannel, StorePlatform) {
    let (platform, base) = match track.split_once(':') {
        Some(("wear", base)) => (StorePlatform::WearOs, base),
        Some(("tv", base)) => (StorePlatform::AndroidTv, base),
        Some((_, base)) => (StorePlatform::Android, base),
        None => (StorePlatform::Android, track),
    };
    let level = match base {
        "production" => return (ReleaseChannel::Production, platform),
        "beta" => TestingLevel::Open,
        "internal" => TestingLevel::Internal,
        _ => TestingLevel::Closed,
    };
    (
        ReleaseChannel::Testing {
            level,
            name: track.to_string(),
        },
        platform,
    )
}

/// The release status mapping table, Google Play column.
///
/// - `lifecycle`: the raw `releaseLifecycleState` (with or without Google's
///   `RELEASE_LIFECYCLE_STATE_` prefix);
/// - `status`: the release `status` on the track (`draft`, `inProgress`,
///   `halted`, `completed`);
/// - `on_track`: whether the release is on the track the edit read. A
///   published release that is only in the release summaries is an older
///   one the track no longer serves: `replaced`.
///
/// A review state other than published wins over the track status (a rollout
/// waiting for review is `inReview`). `PUBLISHED` (or no lifecycle at all)
/// lets the track status decide among `rollingOut` / `halted` / `live`; a
/// `draft` track status maps to `draft` only without a lifecycle. Everything
/// else, `RELEASE_LIFECYCLE_STATE_UNSPECIFIED` (Google's "not set", not "no
/// lifecycle") and `PUBLISHED` + `draft` included, is
/// [`ReleaseStatus::Unknown`].
pub(crate) fn release_status(
    lifecycle: Option<&str>,
    status: Option<&str>,
    on_track: bool,
) -> ReleaseStatus {
    let lifecycle = lifecycle.map(|l| l.strip_prefix(LIFECYCLE_PREFIX).unwrap_or(l));
    let published = match lifecycle {
        None => false,
        Some("PUBLISHED") if !on_track => return ReleaseStatus::Replaced,
        Some("PUBLISHED") => true,
        Some("DRAFT" | "NOT_SENT_FOR_REVIEW") => return ReleaseStatus::Draft,
        Some("IN_REVIEW") => return ReleaseStatus::InReview,
        Some("NOT_APPROVED") => return ReleaseStatus::Rejected,
        Some("APPROVED_NOT_PUBLISHED") => return ReleaseStatus::ApprovedNotLive,
        Some(_) => return ReleaseStatus::Unknown,
    };
    match status {
        Some("halted") => ReleaseStatus::Halted,
        Some("inProgress") => ReleaseStatus::RollingOut,
        Some("completed") => ReleaseStatus::Live,
        Some("draft") if !published => ReleaseStatus::Draft,
        _ => ReleaseStatus::Unknown,
    }
}

/// Version codes sorted numerically (codes that are not numbers last, as
/// text), so the same set always gives the same order.
pub(crate) fn sorted_codes(codes: &[String]) -> Vec<String> {
    let mut sorted = codes.to_vec();
    sorted.sort_by_key(|code| code.parse::<u64>().map_err(|_| code.clone()));
    sorted
}

/// A release's `external_id`: `"{package}/{track}/{codes}"` with the sorted
/// version codes joined by `,`, or `"{package}/{track}/name:{name}"` for a
/// release without version codes.
pub(crate) fn release_external_id(
    package: &str,
    track: &str,
    codes: &[String],
    name: Option<&str>,
) -> String {
    if codes.is_empty() {
        format!("{package}/{track}/name:{}", name.unwrap_or_default())
    } else {
        format!("{package}/{track}/{}", sorted_codes(codes).join(","))
    }
}

/// The rollout of a staged (`inProgress`) or halted release.
pub(crate) fn rollout(release: &TrackReleaseInfo) -> Option<Rollout> {
    let halted = release.status.as_deref() == Some("halted");
    (halted || release.user_fraction.is_some()).then_some(Rollout {
        fraction: release.user_fraction,
        is_paused: halted,
        phase: None,
    })
}

/// One Play release from its track entry and/or its release summary (at
/// least one is `Some`; without a track entry the release is not on the
/// track any more, see [`release_status`]).
///
/// `review_read` is `false` when the track's release summaries could not be
/// read (Google answered 404 for a track the edit listed with releases): the
/// review state is then unknown, so the status is [`ReleaseStatus::Unknown`]
/// rather than what the track status alone would say (an in-review rollout
/// must not look live). The raw track status is still kept in `details`.
pub(crate) fn release(
    account_id: &str,
    package: &str,
    track: &str,
    on_track: Option<&TrackReleaseInfo>,
    summary: Option<&ReleaseSummaryInfo>,
    review_read: bool,
) -> StoreRelease {
    let codes = on_track
        .map(|r| r.version_codes.as_slice())
        .or(summary.map(|s| s.version_codes.as_slice()))
        .unwrap_or_default();
    let name = on_track
        .and_then(|r| r.name.as_deref())
        .or(summary.and_then(|s| s.name.as_deref()));
    let origin = origin(
        account_id,
        &release_external_id(package, track, codes, name),
    );
    let (channel, platform) = track_channel(track);
    let lifecycle = summary.and_then(|s| s.lifecycle_state.as_deref());
    let status = on_track.and_then(|r| r.status.as_deref());
    let release_notes: HashMap<String, String> = on_track
        .map(|r| {
            r.release_notes
                .iter()
                .map(|n| (n.language.clone(), n.text.clone()))
                .collect()
        })
        .unwrap_or_default();
    StoreRelease {
        id: origin.record_id(),
        origin,
        schema_version: STORES_SCHEMA_VERSION,
        app_external_id: package.to_string(),
        version_name: name.map(str::to_string),
        build_numbers: sorted_codes(codes),
        channel,
        status: if review_read {
            release_status(lifecycle, status, on_track.is_some())
        } else {
            ReleaseStatus::Unknown
        },
        rollout: on_track.and_then(rollout),
        release_notes,
        platform: Some(platform),
        created_at: None,
        details: Some(StoreReleaseDetails::GooglePlay {
            track: track.to_string(),
            raw_status: status.map(str::to_string),
            raw_lifecycle_state: lifecycle.map(str::to_string),
            in_app_update_priority: on_track.and_then(|r| r.in_app_update_priority),
            country_targeting: on_track.and_then(|r| r.country_targeting.clone()),
        }),
    }
}

/// The key a track release and a release summary are joined on: the set of
/// version codes (as numbers when they parse), or the name when there are no
/// codes.
fn join_key(codes: &[String], name: Option<&str>) -> String {
    if codes.is_empty() {
        format!("name:{}", name.unwrap_or_default())
    } else {
        sorted_codes(codes).join(",")
    }
}

/// Every release of one track: the track's releases joined with their
/// summaries, then the summaries no track release matched. Duplicate ids
/// (the same version codes twice) keep the first.
///
/// `summaries` is `None` when the release summaries of the track could not be
/// read (a 404 for a track the edit listed with releases): every track
/// release is then `unknown` (see [`release`]).
pub(crate) fn track_releases(
    account_id: &str,
    package: &str,
    track: &TrackInfo,
    summaries: Option<&[ReleaseSummaryInfo]>,
) -> Vec<StoreRelease> {
    let review_read = summaries.is_some();
    let summaries = summaries.unwrap_or_default();
    let mut used = vec![false; summaries.len()];
    let mut releases = Vec::new();
    for on_track in &track.releases {
        let key = join_key(&on_track.version_codes, on_track.name.as_deref());
        let matched = summaries
            .iter()
            .enumerate()
            .position(|(i, s)| !used[i] && join_key(&s.version_codes, s.name.as_deref()) == key);
        if let Some(i) = matched {
            used[i] = true;
        }
        releases.push(release(
            account_id,
            package,
            &track.track,
            Some(on_track),
            matched.map(|i| &summaries[i]),
            review_read,
        ));
    }
    for (summary, _) in summaries.iter().zip(&used).filter(|(_, used)| !**used) {
        releases.push(release(
            account_id,
            package,
            &track.track,
            None,
            Some(summary),
            true,
        ));
    }
    let mut seen = HashSet::new();
    releases.retain(|r| seen.insert(r.id.clone()));
    releases
}

/// An uploaded app bundle (`edits.bundles`): always valid (Play lists only
/// processed bundles) and without dates or a version name.
pub(crate) fn build(account_id: &str, package: &str, bundle: &BundleInfo) -> StoreBuild {
    let origin = origin(account_id, &format!("{package}/{}", bundle.version_code));
    StoreBuild {
        id: origin.record_id(),
        origin,
        schema_version: STORES_SCHEMA_VERSION,
        app_external_id: package.to_string(),
        build_number: bundle.version_code.clone(),
        version_name: None,
        platform: Some(StorePlatform::Android),
        uploaded_at: None,
        expires_at: None,
        state: BuildState::Valid,
        icon_url: None,
        details: Some(StoreBuildDetails::GooglePlay {
            sha256: bundle.sha256.clone(),
        }),
    }
}

/// A Play permission (account-wide `…_GLOBAL` or per app) → [`TeamRole`]:
///
/// | Permission | Role |
/// | --- | --- |
/// | `CAN_MANAGE_PERMISSIONS` | admin |
/// | `CAN_MANAGE_PUBLIC_APKS` | appManager (releases to production) |
/// | `CAN_MANAGE_TRACK_APKS`, `CAN_MANAGE_DRAFT_APPS`, `CAN_MANAGE_TRACK_USERS`, `CAN_MANAGE_APP_CONTENT`, `CAN_MANAGE_DEEPLINKS`, `CAN_EDIT_GAMES`, `CAN_PUBLISH_GAMES` | developer |
/// | `CAN_MANAGE_PUBLIC_LISTING` | marketing |
/// | `CAN_VIEW_FINANCIAL_DATA`, `CAN_MANAGE_ORDERS` | finance |
/// | `CAN_REPLY_TO_REVIEWS` | support |
/// | `CAN_VIEW_NON_FINANCIAL_DATA`, `CAN_VIEW_APP_QUALITY` | reports |
///
/// Others (`CAN_SEE_ALL_APPS`, `CAN_ACCESS_APP`, managed Play, …) have no
/// role and stay in `details`.
pub(crate) fn play_role(permission: &str) -> Option<TeamRole> {
    let base = permission.strip_suffix("_GLOBAL").unwrap_or(permission);
    Some(match base {
        "CAN_MANAGE_PERMISSIONS" => TeamRole::Admin,
        "CAN_MANAGE_PUBLIC_APKS" => TeamRole::AppManager,
        "CAN_MANAGE_TRACK_APKS"
        | "CAN_MANAGE_DRAFT_APPS"
        | "CAN_MANAGE_TRACK_USERS"
        | "CAN_MANAGE_APP_CONTENT"
        | "CAN_MANAGE_DEEPLINKS"
        | "CAN_EDIT_GAMES"
        | "CAN_PUBLISH_GAMES" => TeamRole::Developer,
        "CAN_MANAGE_PUBLIC_LISTING" => TeamRole::Marketing,
        "CAN_VIEW_FINANCIAL_DATA" | "CAN_MANAGE_ORDERS" => TeamRole::Finance,
        "CAN_REPLY_TO_REVIEWS" => TeamRole::Support,
        "CAN_VIEW_NON_FINANCIAL_DATA" | "CAN_VIEW_APP_QUALITY" => TeamRole::Reports,
        _ => return None,
    })
}

/// A Play access state → [`MemberState`]: `INVITED` → invited,
/// `INVITATION_EXPIRED` / `ACCESS_EXPIRED` → expired, anything else
/// (`ACCESS_GRANTED`, unspecified, absent) → active.
pub(crate) fn member_state(access_state: Option<&str>) -> MemberState {
    match access_state {
        Some("INVITED") => MemberState::Invited,
        Some("INVITATION_EXPIRED" | "ACCESS_EXPIRED") => MemberState::Expired,
        _ => MemberState::Active,
    }
}

/// A user of the developer account. `external_id` is the e-mail. Roles are
/// the union of the account-wide and per-app permissions ([`play_role`]).
/// Account-wide permissions apply to every app, so a user with any is
/// `all`; otherwise the apps of their grants.
pub(crate) fn team_member(account_id: &str, user: &PlayUserInfo) -> TeamMember {
    let origin = origin(account_id, &user.email);
    let mut roles: Vec<TeamRole> = user
        .developer_account_permissions
        .iter()
        .chain(user.grants.iter().flat_map(|g| &g.app_level_permissions))
        .filter_map(|p| play_role(p))
        .collect();
    roles.sort_unstable();
    roles.dedup();
    let app_access = if user.developer_account_permissions.is_empty() {
        AppAccess::Apps {
            app_external_ids: user.grants.iter().map(|g| g.package_name.clone()).collect(),
        }
    } else {
        AppAccess::All
    };
    TeamMember {
        id: origin.record_id(),
        origin,
        schema_version: STORES_SCHEMA_VERSION,
        email: Some(user.email.clone()),
        name: None,
        roles,
        app_access,
        state: member_state(user.access_state.as_deref()),
        expires_at: user.expiration_time.clone(),
        details: Some(TeamMemberDetails::GooglePlay {
            raw_access_state: user.access_state.clone(),
            developer_account_permissions: user.developer_account_permissions.clone(),
            grants: user.grants.clone(),
            partial: user.partial,
        }),
    }
}

/// A testing track as a tester group; `None` for a production track. The
/// tester lists themselves are not read (`tester_count` is `None`).
/// `external_id` is `"{package}/{track}"`.
pub(crate) fn tester_group(
    account_id: &str,
    package: &str,
    track: &TrackInfo,
) -> Option<TesterGroup> {
    let (ReleaseChannel::Testing { level, name }, _) = track_channel(&track.track) else {
        return None;
    };
    let origin = origin(account_id, &format!("{package}/{}", track.track));
    Some(TesterGroup {
        id: origin.record_id(),
        origin,
        schema_version: STORES_SCHEMA_VERSION,
        app_external_id: package.to_string(),
        name,
        level,
        tester_count: None,
        public_link: None,
        created_at: None,
        details: Some(TesterGroupDetails::GooglePlay {
            track: track.track.clone(),
            release_count: u32::try_from(track.releases.len()).unwrap_or(u32::MAX),
        }),
    })
}

/// A localized store listing. `external_id` is `"{package}/{language}"`.
pub(crate) fn listing(account_id: &str, package: &str, listing: &StoreListingInfo) -> StoreListing {
    let origin = origin(account_id, &format!("{package}/{}", listing.language));
    StoreListing {
        id: origin.record_id(),
        origin,
        schema_version: STORES_SCHEMA_VERSION,
        app_external_id: package.to_string(),
        release_external_id: None,
        locale: listing.language.clone(),
        title: listing.title.clone(),
        subtitle: listing.short_description.clone(),
        description: listing.full_description.clone(),
        keywords: None,
        whats_new: None,
        promotional_text: None,
        marketing_url: None,
        support_url: None,
        details: Some(StoreListingDetails::GooglePlay {
            video_url: listing.video.clone(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{CountryTargetingInfo, LocalizedTextInfo, PlayGrantInfo};

    const ACCT: &str = "acct-2";
    const PKG: &str = "com.example.app";

    fn on_track(status: &str, codes: &[&str], fraction: Option<f64>) -> TrackReleaseInfo {
        TrackReleaseInfo {
            name: Some("2.6.0".into()),
            status: Some(status.into()),
            version_codes: codes.iter().map(|c| c.to_string()).collect(),
            user_fraction: fraction,
            release_notes: vec![LocalizedTextInfo {
                language: "en-US".into(),
                text: "Fixes".into(),
            }],
            in_app_update_priority: Some(2),
            country_targeting: None,
        }
    }

    fn summary(lifecycle: &str, codes: &[&str]) -> ReleaseSummaryInfo {
        ReleaseSummaryInfo {
            track: "production".into(),
            name: Some("2.6.0".into()),
            lifecycle_state: Some(format!("RELEASE_LIFECYCLE_STATE_{lifecycle}")),
            version_codes: codes.iter().map(|c| c.to_string()).collect(),
        }
    }

    // --- Status mapping table, Google Play column: one test per row. ---

    fn status(lifecycle: &str, status: Option<&str>) -> ReleaseStatus {
        release_status(
            Some(&format!("RELEASE_LIFECYCLE_STATE_{lifecycle}")),
            status,
            true,
        )
    }

    #[test]
    fn row_draft() {
        assert_eq!(status("DRAFT", Some("draft")), ReleaseStatus::Draft);
        assert_eq!(
            status("NOT_SENT_FOR_REVIEW", Some("inProgress")),
            ReleaseStatus::Draft
        );
    }

    #[test]
    fn row_ready_to_submit_has_no_play_state() {
        // The table has no Google Play value for readyToSubmit: no input
        // yields it.
        for lifecycle in [
            "DRAFT",
            "NOT_SENT_FOR_REVIEW",
            "IN_REVIEW",
            "NOT_APPROVED",
            "APPROVED_NOT_PUBLISHED",
            "PUBLISHED",
        ] {
            for s in ["draft", "inProgress", "halted", "completed"] {
                assert_ne!(status(lifecycle, Some(s)), ReleaseStatus::ReadyToSubmit);
            }
        }
    }

    #[test]
    fn row_in_review() {
        assert_eq!(
            status("IN_REVIEW", Some("inProgress")),
            ReleaseStatus::InReview
        );
    }

    #[test]
    fn row_rejected() {
        assert_eq!(
            status("NOT_APPROVED", Some("completed")),
            ReleaseStatus::Rejected
        );
    }

    #[test]
    fn row_approved_not_live() {
        assert_eq!(
            status("APPROVED_NOT_PUBLISHED", Some("completed")),
            ReleaseStatus::ApprovedNotLive
        );
    }

    #[test]
    fn row_rolling_out() {
        assert_eq!(
            status("PUBLISHED", Some("inProgress")),
            ReleaseStatus::RollingOut
        );
    }

    #[test]
    fn row_halted() {
        assert_eq!(status("PUBLISHED", Some("halted")), ReleaseStatus::Halted);
        assert_eq!(
            release_status(None, Some("halted"), true),
            ReleaseStatus::Halted
        );
    }

    #[test]
    fn row_live() {
        assert_eq!(status("PUBLISHED", Some("completed")), ReleaseStatus::Live);
    }

    #[test]
    fn row_replaced() {
        // A published release the track no longer serves.
        assert_eq!(
            release_status(Some("RELEASE_LIFECYCLE_STATE_PUBLISHED"), None, false),
            ReleaseStatus::Replaced
        );
    }

    #[test]
    fn row_removed_has_no_play_state() {
        for s in ["draft", "inProgress", "halted", "completed"] {
            assert_ne!(status("PUBLISHED", Some(s)), ReleaseStatus::Removed);
        }
    }

    #[test]
    fn lifecycle_prefix_is_optional() {
        assert_eq!(
            release_status(Some("IN_REVIEW"), Some("completed"), true),
            ReleaseStatus::InReview
        );
    }

    #[test]
    fn without_lifecycle_the_track_status_decides() {
        assert_eq!(
            release_status(None, Some("draft"), true),
            ReleaseStatus::Draft
        );
        assert_eq!(
            release_status(None, Some("inProgress"), true),
            ReleaseStatus::RollingOut
        );
        assert_eq!(
            release_status(None, Some("completed"), true),
            ReleaseStatus::Live
        );
    }

    /// `RELEASE_LIFECYCLE_STATE_UNSPECIFIED` is Google's "not set", not "no
    /// lifecycle": the table's last row, whatever the track status says.
    #[test]
    fn row_unknown_unspecified_lifecycle() {
        for s in [
            None,
            Some("draft"),
            Some("inProgress"),
            Some("halted"),
            Some("completed"),
        ] {
            assert_eq!(status("UNSPECIFIED", s), ReleaseStatus::Unknown, "{s:?}");
            assert_eq!(
                release_status(Some("UNSPECIFIED"), s, true),
                ReleaseStatus::Unknown
            );
        }
    }

    /// The draft row is "lifecycle DRAFT / NOT_SENT_FOR_REVIEW; with no
    /// lifecycle, status draft". A published lifecycle with a draft track
    /// status is in no row: unknown, never draft.
    #[test]
    fn row_unknown_published_with_draft_status() {
        assert_eq!(status("PUBLISHED", Some("draft")), ReleaseStatus::Unknown);
        assert_eq!(
            release_status(None, Some("draft"), true),
            ReleaseStatus::Draft
        );
        assert_eq!(status("PUBLISHED", None), ReleaseStatus::Unknown);
    }

    #[test]
    fn unknown_values_are_unknown() {
        assert_eq!(
            release_status(
                Some("RELEASE_LIFECYCLE_STATE_FUTURE"),
                Some("completed"),
                true
            ),
            ReleaseStatus::Unknown
        );
        assert_eq!(
            release_status(None, Some("statusUnspecified"), true),
            ReleaseStatus::Unknown
        );
        assert_eq!(release_status(None, None, true), ReleaseStatus::Unknown);
    }

    // --- Mappers ---

    #[test]
    fn track_channels_and_form_factors() {
        assert_eq!(
            track_channel("production"),
            (ReleaseChannel::Production, StorePlatform::Android)
        );
        assert_eq!(
            track_channel("beta"),
            (
                ReleaseChannel::Testing {
                    level: TestingLevel::Open,
                    name: "beta".into()
                },
                StorePlatform::Android
            )
        );
        assert_eq!(
            track_channel("alpha").0,
            ReleaseChannel::Testing {
                level: TestingLevel::Closed,
                name: "alpha".into()
            }
        );
        assert_eq!(
            track_channel("internal").0,
            ReleaseChannel::Testing {
                level: TestingLevel::Internal,
                name: "internal".into()
            }
        );
        assert_eq!(
            track_channel("qa-team").0,
            ReleaseChannel::Testing {
                level: TestingLevel::Closed,
                name: "qa-team".into()
            }
        );
        assert_eq!(
            track_channel("wear:production"),
            (ReleaseChannel::Production, StorePlatform::WearOs)
        );
        assert_eq!(track_channel("tv:beta").1, StorePlatform::AndroidTv);
        assert_eq!(
            track_channel("automotive:internal"),
            (
                ReleaseChannel::Testing {
                    level: TestingLevel::Internal,
                    name: "automotive:internal".into()
                },
                StorePlatform::Android
            )
        );
    }

    #[test]
    fn codes_sort_numerically_and_build_the_id() {
        let codes = vec!["100".to_string(), "9".to_string(), "x".to_string()];
        assert_eq!(sorted_codes(&codes), ["9", "100", "x"]);
        assert_eq!(
            release_external_id(PKG, "beta", &codes, None),
            "com.example.app/beta/9,100,x"
        );
        assert_eq!(
            release_external_id(PKG, "beta", &[], Some("draft")),
            "com.example.app/beta/name:draft"
        );
    }

    #[test]
    fn app_is_android() {
        let a = app(
            ACCT,
            &AppInfo {
                id: PKG.into(),
                name: "Example".into(),
                bundle_id: PKG.into(),
                platform: Some("ANDROID".into()),
            },
        );
        assert_eq!(a.id, "acct-2.com.example.app");
        assert_eq!(a.platforms, [StorePlatform::Android]);
        assert_eq!(a.origin.provider, StoreProvider::GooglePlay);
    }

    #[test]
    fn rolling_out_release_joins_track_and_summary() {
        let track = TrackInfo {
            track: "production".into(),
            releases: vec![
                on_track("inProgress", &["12", "11"], Some(0.2)),
                on_track("completed", &["10"], None),
            ],
        };
        let summaries = vec![
            summary("PUBLISHED", &["11", "12"]),
            summary("PUBLISHED", &["10"]),
        ];
        let releases = track_releases(ACCT, PKG, &track, Some(&summaries));
        assert_eq!(releases.len(), 2);
        let r = &releases[0];
        assert_eq!(r.status, ReleaseStatus::RollingOut);
        assert_eq!(r.build_numbers, ["11", "12"]);
        assert_eq!(r.origin.external_id, "com.example.app/production/11,12");
        assert_eq!(
            r.rollout,
            Some(Rollout {
                fraction: Some(0.2),
                is_paused: false,
                phase: None
            })
        );
        assert_eq!(
            r.release_notes.get("en-US").map(String::as_str),
            Some("Fixes")
        );
        assert_eq!(r.channel, ReleaseChannel::Production);
        assert_eq!(releases[1].status, ReleaseStatus::Live);
        assert_eq!(releases[1].rollout, None);
    }

    #[test]
    fn summary_only_published_release_is_replaced_and_duplicates_collapse() {
        let track = TrackInfo {
            track: "production".into(),
            releases: vec![on_track("completed", &["10"], None)],
        };
        let summaries = vec![
            summary("PUBLISHED", &["10"]),
            summary("PUBLISHED", &["9"]),
            summary("PUBLISHED", &["10"]),
        ];
        let releases = track_releases(ACCT, PKG, &track, Some(&summaries));
        let statuses: Vec<_> = releases.iter().map(|r| r.status).collect();
        assert_eq!(statuses, [ReleaseStatus::Live, ReleaseStatus::Replaced]);
        match &releases[1].details {
            Some(StoreReleaseDetails::GooglePlay {
                raw_status,
                raw_lifecycle_state,
                ..
            }) => {
                assert_eq!(raw_status, &None);
                assert_eq!(
                    raw_lifecycle_state.as_deref(),
                    Some("RELEASE_LIFECYCLE_STATE_PUBLISHED")
                );
            }
            other => panic!("unexpected details {other:?}"),
        }
    }

    #[test]
    fn halted_release_keeps_fraction_and_details() {
        let mut r = on_track("halted", &["5"], Some(0.1));
        r.country_targeting = Some(CountryTargetingInfo {
            countries: vec!["BR".into()],
            include_rest_of_world: false,
        });
        let out = release(ACCT, PKG, "production", Some(&r), None, true);
        assert_eq!(out.status, ReleaseStatus::Halted);
        assert_eq!(
            out.rollout,
            Some(Rollout {
                fraction: Some(0.1),
                is_paused: true,
                phase: None
            })
        );
        match out.details {
            Some(StoreReleaseDetails::GooglePlay {
                track,
                in_app_update_priority,
                country_targeting,
                ..
            }) => {
                assert_eq!(track, "production");
                assert_eq!(in_app_update_priority, Some(2));
                assert!(country_targeting.is_some());
            }
            other => panic!("unexpected details {other:?}"),
        }
    }

    #[test]
    fn draft_without_codes_joins_by_name() {
        let mut draft = on_track("draft", &[], None);
        draft.name = Some("next".into());
        let mut s = summary("DRAFT", &[]);
        s.name = Some("next".into());
        let track = TrackInfo {
            track: "beta".into(),
            releases: vec![draft],
        };
        let releases = track_releases(ACCT, PKG, &track, Some(&[s]));
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].status, ReleaseStatus::Draft);
        assert_eq!(
            releases[0].origin.external_id,
            "com.example.app/beta/name:next"
        );
    }

    /// Release summaries that answered 404 for a track the edit listed with
    /// releases: the review state is unknown, so an `inProgress` rollout that
    /// may be in review must not read as rolling out / live. Raw track status
    /// kept, no lifecycle invented.
    #[test]
    fn unreadable_summaries_make_track_releases_unknown() {
        let track = TrackInfo {
            track: "production".into(),
            releases: vec![
                on_track("inProgress", &["12"], Some(0.1)),
                on_track("completed", &["11"], None),
            ],
        };
        let releases = track_releases(ACCT, PKG, &track, None);
        assert_eq!(releases.len(), 2);
        let raw: Vec<_> = releases
            .iter()
            .map(|r| match &r.details {
                Some(StoreReleaseDetails::GooglePlay {
                    raw_status,
                    raw_lifecycle_state,
                    ..
                }) => (r.status, raw_status.clone(), raw_lifecycle_state.clone()),
                other => panic!("unexpected details {other:?}"),
            })
            .collect();
        assert_eq!(
            raw,
            [
                (ReleaseStatus::Unknown, Some("inProgress".to_string()), None),
                (ReleaseStatus::Unknown, Some("completed".to_string()), None),
            ]
        );
        // The rollout itself is still what the track says.
        assert_eq!(
            releases[0].rollout.as_ref().and_then(|r| r.fraction),
            Some(0.1)
        );
    }

    #[test]
    fn bundle_is_a_valid_build() {
        let b = build(
            ACCT,
            PKG,
            &BundleInfo {
                version_code: "42".into(),
                sha256: Some("abc".into()),
            },
        );
        assert_eq!(b.id, "acct-2.com.example.app/42");
        assert_eq!(b.build_number, "42");
        assert_eq!(b.state, BuildState::Valid);
        assert_eq!(
            b.details,
            Some(StoreBuildDetails::GooglePlay {
                sha256: Some("abc".into())
            })
        );
    }

    #[test]
    fn play_roles() {
        let cases = [
            ("CAN_MANAGE_PERMISSIONS_GLOBAL", TeamRole::Admin),
            ("CAN_MANAGE_PUBLIC_APKS", TeamRole::AppManager),
            ("CAN_MANAGE_TRACK_APKS_GLOBAL", TeamRole::Developer),
            ("CAN_MANAGE_PUBLIC_LISTING", TeamRole::Marketing),
            ("CAN_VIEW_FINANCIAL_DATA_GLOBAL", TeamRole::Finance),
            ("CAN_MANAGE_ORDERS", TeamRole::Finance),
            ("CAN_REPLY_TO_REVIEWS", TeamRole::Support),
            ("CAN_VIEW_NON_FINANCIAL_DATA_GLOBAL", TeamRole::Reports),
        ];
        for (raw, role) in cases {
            assert_eq!(play_role(raw), Some(role), "{raw}");
        }
        assert_eq!(play_role("CAN_SEE_ALL_APPS"), None);
        assert_eq!(play_role("CAN_FUTURE_THING"), None);
    }

    #[test]
    fn member_states() {
        assert_eq!(member_state(Some("INVITED")), MemberState::Invited);
        assert_eq!(
            member_state(Some("INVITATION_EXPIRED")),
            MemberState::Expired
        );
        assert_eq!(member_state(Some("ACCESS_EXPIRED")), MemberState::Expired);
        assert_eq!(member_state(Some("ACCESS_GRANTED")), MemberState::Active);
        assert_eq!(member_state(None), MemberState::Active);
    }

    #[test]
    fn team_member_access_and_roles() {
        let user = PlayUserInfo {
            email: "dev@example.com".into(),
            name: Some("developers/1/users/dev@example.com".into()),
            access_state: Some("ACCESS_GRANTED".into()),
            expiration_time: None,
            developer_account_permissions: vec![],
            grants: vec![PlayGrantInfo {
                package_name: PKG.into(),
                app_level_permissions: vec![
                    "CAN_REPLY_TO_REVIEWS".into(),
                    "CAN_MANAGE_TRACK_APKS".into(),
                ],
            }],
            partial: false,
        };
        let m = team_member(ACCT, &user);
        assert_eq!(m.id, "acct-2.dev@example.com");
        assert_eq!(m.roles, [TeamRole::Developer, TeamRole::Support]);
        assert_eq!(
            m.app_access,
            AppAccess::Apps {
                app_external_ids: vec![PKG.into()]
            }
        );
        assert_eq!(m.name, None);

        let admin = PlayUserInfo {
            developer_account_permissions: vec!["CAN_MANAGE_PERMISSIONS_GLOBAL".into()],
            access_state: Some("INVITED".into()),
            ..user
        };
        let m = team_member(ACCT, &admin);
        assert_eq!(m.app_access, AppAccess::All);
        assert_eq!(m.state, MemberState::Invited);
        assert_eq!(
            m.roles,
            [TeamRole::Admin, TeamRole::Developer, TeamRole::Support]
        );
    }

    #[test]
    fn testing_tracks_are_tester_groups() {
        let beta = TrackInfo {
            track: "beta".into(),
            releases: vec![on_track("completed", &["1"], None)],
        };
        let g = tester_group(ACCT, PKG, &beta).unwrap();
        assert_eq!(g.id, "acct-2.com.example.app/beta");
        assert_eq!(g.level, TestingLevel::Open);
        assert_eq!(g.name, "beta");
        assert_eq!(
            g.details,
            Some(TesterGroupDetails::GooglePlay {
                track: "beta".into(),
                release_count: 1
            })
        );
        let prod = TrackInfo {
            track: "wear:production".into(),
            releases: vec![],
        };
        assert!(tester_group(ACCT, PKG, &prod).is_none());
    }

    #[test]
    fn listing_maps_short_description_to_subtitle() {
        let l = listing(
            ACCT,
            PKG,
            &StoreListingInfo {
                language: "pt-BR".into(),
                title: Some("Exemplo".into()),
                short_description: Some("Curta".into()),
                full_description: Some("Longa".into()),
                video: Some("https://youtu.be/x".into()),
            },
        );
        assert_eq!(l.id, "acct-2.com.example.app/pt-BR");
        assert_eq!(l.title.as_deref(), Some("Exemplo"));
        assert_eq!(l.subtitle.as_deref(), Some("Curta"));
        assert_eq!(l.description.as_deref(), Some("Longa"));
        assert_eq!(l.release_external_id, None);
        assert_eq!(
            l.details,
            Some(StoreListingDetails::GooglePlay {
                video_url: Some("https://youtu.be/x".into())
            })
        );
    }
}
