use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;

use flate2::read::GzDecoder;
use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::json;

use super::auth::{
    ApiKeyOnly, AppStoreAuth, Authorize, PortalCall, RequestAuth, SessionAuth, SessionHost,
    API_KEY_BASE_URL,
};
use super::beta_feedback::{self, FeedbackKind, FeedbackPage};
use super::server_notifications;
use super::webhooks;
use crate::audit::{self, NetworkAuditCredentialKind};
use crate::auth::apple_session::transport::decode_session_body;
use crate::auth::es256::AppStoreAuthenticator;
use crate::domain::localization_updates::{
    AppInfoLocalizationPrivacyUpdate, AppStoreLocalizationUpdate, AttributeChange,
};
use crate::domain::server_notifications::{
    AppServerNotificationUrls, AppServerNotificationUrlsUpdate,
};
use crate::domain::webhooks::{
    BuildUploadInfo, WebhookCreate, WebhookDeliveryInfo, WebhookInfo, WebhookUpdate,
};
use crate::domain::{
    AccessibilityDeclarationInfo, AgeRatingDeclarationInfo, AnalyticsReport, AnalyticsReportData,
    AnalyticsReportInstance, AnalyticsReportInstancesPage, AnalyticsReportRequest,
    AnalyticsReportRequestsPage, AnalyticsReportSegment, AnalyticsReportSegmentsPage,
    AnalyticsReportsPage, AppCategoryInfo, AppInfo, AppInfoDetails, AppInfoLocalizationInfo,
    AppReviewDetailInfo, AppStoreLocalizationInfo, AppStoreVersionInfo, BetaAppLocalizationInfo,
    BetaAppReviewDetailInfo, BetaBuildLocalizationInfo, BetaFeedbackInfo, BetaGroupInfo,
    BetaScreenshotFeedbackInfo, BetaTesterInfo, BuildDetailInfo, BuildInfo, BuildsPage,
    BundleIdCapabilityInfo, BundleIdInfo, CertificateInfo, CustomerReview, CustomerReviewsPage,
    DeviceInfo, PhasedReleaseInfo, ProvisioningProfileInfo, ReviewResponse, ReviewSubmission,
    ScreenshotInfo, ScreenshotSetInfo, TeamMemberInfo, UserInfo,
};
use crate::error::StackError;
use crate::http_debug::{render_response, send_unbuffered, SessionRedactingLogger};
use crate::logging::{self, target};
use crate::ports::DebugLogger;

/// Actionable message for [`StackError::SubmissionNotRemovable`], surfaced when a
/// `READY_FOR_REVIEW` review submission survives an item-removal discard because
/// it never had any items — the `reviewSubmissions` resource has no API path to
/// clear such an empty draft (no `DELETE`, `canceled: true` is rejected in this
/// state, and there are no items to remove).
const EMPTY_DRAFT_NOT_REMOVABLE_MESSAGE: &str =
    "This review submission has no items and can't be removed through the App \
     Store Connect API. Remove it from the App Store Connect website.";

/// The largest `limit` App Store Connect accepts on `GET /v1/builds`.
const MAX_BUILDS_PAGE_SIZE: u32 = 200;

/// A JSON:API document page of `apps` resources.
#[derive(Deserialize)]
struct AppsResponse {
    #[serde(default)]
    data: Vec<AppResource>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize, Default)]
struct Links {
    #[serde(default)]
    next: Option<String>,
}

#[derive(Deserialize)]
struct AppResource {
    id: String,
    #[serde(default)]
    attributes: AppAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppAttributes {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    bundle_id: Option<String>,
}

impl AppResource {
    fn into_app_info(self) -> AppInfo {
        AppInfo {
            id: self.id,
            name: self.attributes.name.unwrap_or_default(),
            bundle_id: self.attributes.bundle_id.unwrap_or_default(),
            platform: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Customer reviews (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `customerReviews`, with `customerReviewResponses`
/// carried in `included[]`.
#[derive(Deserialize)]
struct CustomerReviewsResponse {
    #[serde(default)]
    data: Vec<CustomerReviewResource>,
    #[serde(default)]
    included: Vec<ReviewResponseResource>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize)]
struct CustomerReviewResource {
    id: String,
    #[serde(default)]
    attributes: CustomerReviewAttributes,
    #[serde(default)]
    relationships: CustomerReviewRelationships,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CustomerReviewAttributes {
    #[serde(default)]
    rating: i32,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    reviewer_nickname: Option<String>,
    #[serde(default)]
    created_date: Option<String>,
    #[serde(default)]
    territory: Option<String>,
}

#[derive(Deserialize, Default)]
struct CustomerReviewRelationships {
    #[serde(default)]
    response: ToOneRelationship,
}

/// A JSON:API to-one relationship: `{ "data": { "type": ..., "id": ... } }`.
#[derive(Deserialize, Default)]
struct ToOneRelationship {
    #[serde(default)]
    data: Option<ResourceIdentifier>,
}

#[derive(Deserialize)]
struct ResourceIdentifier {
    id: String,
}

/// A JSON:API single-resource document wrapping one `customerReviewResponses`,
/// as returned by the reply (POST) endpoint: `{ "data": { ... } }`.
#[derive(Deserialize)]
struct ReviewResponseDocument {
    data: ReviewResponseResource,
}

#[derive(Deserialize)]
struct ReviewResponseResource {
    id: String,
    #[serde(default)]
    attributes: ReviewResponseAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ReviewResponseAttributes {
    #[serde(default)]
    response_body: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    last_modified_date: Option<String>,
}

impl ReviewResponseResource {
    fn into_review_response(self) -> ReviewResponse {
        ReviewResponse {
            id: self.id,
            body: self.attributes.response_body,
            state: self.attributes.state,
            last_modified_date: self.attributes.last_modified_date,
        }
    }
}

impl CustomerReviewResource {
    fn into_customer_review(self, response: Option<ReviewResponse>) -> CustomerReview {
        CustomerReview {
            id: self.id,
            rating: self.attributes.rating,
            title: self.attributes.title,
            body: self.attributes.body,
            reviewer_nickname: self.attributes.reviewer_nickname,
            created_date: self.attributes.created_date,
            territory: self.attributes.territory,
            response,
        }
    }
}

// ---------------------------------------------------------------------------
// Review submissions (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `reviewSubmissions`, with `appStoreVersions` and
/// `actors` carried in the heterogeneous `included[]`.
#[derive(Deserialize)]
struct ReviewSubmissionsResponse {
    #[serde(default)]
    data: Vec<ReviewSubmissionResource>,
    #[serde(default)]
    included: Vec<IncludedResource>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize)]
struct ReviewSubmissionResource {
    id: String,
    #[serde(default)]
    attributes: ReviewSubmissionAttributes,
    #[serde(default)]
    relationships: ReviewSubmissionRelationships,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ReviewSubmissionAttributes {
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    submitted_date: Option<String>,
    #[serde(default)]
    state: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ReviewSubmissionRelationships {
    #[serde(default)]
    app_store_version_for_review: ToOneRelationship,
    #[serde(default)]
    submitted_by_actor: ToOneRelationship,
}

/// A JSON:API single-resource document wrapping one `reviewSubmissions`, as
/// returned by `GET /v1/reviewSubmissions/{id}`. Only the resource is needed —
/// its `attributes.state` drives the discard branching.
#[derive(Deserialize)]
struct ReviewSubmissionDocument {
    data: ReviewSubmissionResource,
}

/// A JSON:API document page of `reviewSubmissionItems`, returned by
/// `GET /v1/reviewSubmissions/{id}/items`. Only each item's `id` is needed (to
/// `DELETE` it) plus `links.next` to follow pagination; any `included[]` is
/// ignored.
#[derive(Deserialize, Default)]
struct ReviewSubmissionItemsResponse {
    #[serde(default)]
    data: Vec<ReviewSubmissionItemResource>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize)]
struct ReviewSubmissionItemResource {
    id: String,
}

/// The heterogeneous `included[]` entries, dispatched by their JSON:API `type`.
/// Unknown types deserialize to [`IncludedResource::Other`] and are ignored.
#[derive(Deserialize)]
#[serde(tag = "type")]
enum IncludedResource {
    #[serde(rename = "appStoreVersions")]
    AppStoreVersions {
        id: String,
        #[serde(default)]
        attributes: AppStoreVersionAttributes,
    },
    #[serde(rename = "actors")]
    Actors {
        id: String,
        #[serde(default)]
        attributes: ActorAttributes,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppStoreVersionAttributes {
    #[serde(default)]
    version_string: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ActorAttributes {
    #[serde(default)]
    user_first_name: Option<String>,
    #[serde(default)]
    user_last_name: Option<String>,
    #[serde(default)]
    user_email: Option<String>,
    #[serde(default)]
    api_key_id: Option<String>,
    #[serde(default)]
    actor_type: Option<String>,
}

impl ActorAttributes {
    /// Resolves a display name: "first last" when both name parts are present,
    /// else "API Key (<id>)" for an API key actor, else "Apple" for an Apple
    /// actor, else `None`.
    fn display_name(&self) -> Option<String> {
        match (
            self.user_first_name.as_deref(),
            self.user_last_name.as_deref(),
        ) {
            (Some(first), Some(last)) => Some(format!("{first} {last}")),
            _ => {
                if let Some(api_key_id) = self.api_key_id.as_deref() {
                    Some(format!("API Key ({api_key_id})"))
                } else if self.actor_type.as_deref() == Some("APPLE") {
                    Some("Apple".to_string())
                } else {
                    None
                }
            }
        }
    }
}

impl ReviewSubmissionResource {
    fn into_review_submission(
        self,
        app_id: &str,
        versions: &HashMap<String, Option<String>>,
        actors: &HashMap<String, ActorAttributes>,
    ) -> ReviewSubmission {
        let version_id = self
            .relationships
            .app_store_version_for_review
            .data
            .map(|rel| rel.id);
        let version_string = version_id
            .as_ref()
            .and_then(|id| versions.get(id).cloned())
            .flatten();

        let actor = self
            .relationships
            .submitted_by_actor
            .data
            .and_then(|rel| actors.get(&rel.id));
        let submitted_by_name = actor.and_then(ActorAttributes::display_name);
        let submitted_by_email = actor.and_then(|a| a.user_email.clone());

        ReviewSubmission {
            id: self.id,
            app_id: app_id.to_string(),
            platform: self.attributes.platform,
            submitted_date: self.attributes.submitted_date,
            state: self.attributes.state,
            version_string,
            version_id,
            submitted_by_name,
            submitted_by_email,
        }
    }
}

/// The single-resource document returned by `POST /v1/reviewSubmissions`. Only
/// the created submission's `id` is needed to chain the follow-up requests, so
/// the rest of the resource is ignored.
#[derive(Deserialize)]
struct ReviewSubmissionCreateDocument {
    data: ReviewSubmissionCreateResource,
}

#[derive(Deserialize)]
struct ReviewSubmissionCreateResource {
    id: String,
}

/// A JSON:API single-resource document resolving the singular
/// `appStoreVersionSubmission` relationship of an `appStoreVersion`:
/// `{ "data": { "type": "appStoreVersionSubmissions", "id": "..." } }`. The
/// `data` member may be `null`/absent when the version has no submission, so it
/// is modeled as optional. Only the resource `id` is needed.
#[derive(Deserialize)]
struct AppStoreVersionSubmissionDocument {
    #[serde(default)]
    data: Option<AppStoreVersionSubmissionResource>,
}

#[derive(Deserialize)]
struct AppStoreVersionSubmissionResource {
    id: String,
}

// ---------------------------------------------------------------------------
// App Store versions (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `appStoreVersions` resources.
#[derive(Deserialize)]
struct AppStoreVersionsResponse {
    #[serde(default)]
    data: Vec<AppStoreVersionResource>,
}

/// A JSON:API single-resource document wrapping one `appStoreVersions`, as
/// returned by the create (POST) endpoint: `{ "data": { ... } }`.
#[derive(Deserialize)]
struct AppStoreVersionDocument {
    data: AppStoreVersionResource,
}

#[derive(Deserialize)]
struct AppStoreVersionResource {
    id: String,
    #[serde(default)]
    attributes: AppStoreVersionResourceAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppStoreVersionResourceAttributes {
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    app_store_state: Option<String>,
    #[serde(default)]
    app_version_state: Option<String>,
    #[serde(default)]
    version_string: Option<String>,
    #[serde(default)]
    copyright: Option<String>,
    #[serde(default)]
    release_type: Option<String>,
    #[serde(default)]
    created_date: Option<String>,
    #[serde(default)]
    earliest_release_date: Option<String>,
}

impl AppStoreVersionResource {
    fn into_version_info(self, app_id: &str) -> AppStoreVersionInfo {
        AppStoreVersionInfo {
            id: self.id,
            app_id: app_id.to_string(),
            platform: self.attributes.platform,
            app_store_state: self.attributes.app_store_state,
            app_version_state: self.attributes.app_version_state,
            version_string: self.attributes.version_string,
            copyright: self.attributes.copyright,
            release_type: self.attributes.release_type,
            created_date: self.attributes.created_date,
            earliest_release_date: self.attributes.earliest_release_date,
        }
    }
}

/// A JSON:API single-resource document wrapping one
/// `appStoreVersionPhasedReleases`. `data` may be `null`/absent when the version
/// has no phased release (the singular relationship endpoint), so it is
/// optional. The create/update endpoints always populate it.
#[derive(Deserialize)]
struct PhasedReleaseDocument {
    #[serde(default)]
    data: Option<PhasedReleaseResource>,
}

#[derive(Deserialize)]
struct PhasedReleaseResource {
    id: String,
    #[serde(default)]
    attributes: PhasedReleaseResourceAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PhasedReleaseResourceAttributes {
    // The ASC attribute is `phasedReleaseState`; it maps onto
    // `PhasedReleaseInfo.state`.
    #[serde(default)]
    phased_release_state: Option<String>,
    #[serde(default)]
    start_date: Option<String>,
    #[serde(default)]
    total_pause_duration: Option<i32>,
    #[serde(default)]
    current_day_number: Option<i32>,
}

impl PhasedReleaseResource {
    fn into_phased_release_info(self) -> PhasedReleaseInfo {
        PhasedReleaseInfo {
            id: self.id,
            state: self.attributes.phased_release_state,
            start_date: self.attributes.start_date,
            total_pause_duration: self.attributes.total_pause_duration,
            current_day_number: self.attributes.current_day_number,
        }
    }
}

// ---------------------------------------------------------------------------
// Builds (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `builds` resources, with related resources
/// (`preReleaseVersion`, `buildBetaDetail`, `betaAppReviewSubmission`,
/// `betaGroups`, `betaBuildLocalizations`) carried in the heterogeneous
/// `included[]` when requested via `include`.
#[derive(Deserialize)]
struct BuildsResponse {
    #[serde(default)]
    data: Vec<BuildResource>,
    #[serde(default)]
    included: Vec<BuildIncluded>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document wrapping one `builds`, with related
/// resources carried in `included[]`. Used by the build-detail and
/// current-build paths.
#[derive(Deserialize)]
struct BuildDocument {
    #[serde(default)]
    data: Option<BuildResource>,
    #[serde(default)]
    included: Vec<BuildIncluded>,
}

#[derive(Deserialize)]
struct BuildResource {
    id: String,
    #[serde(default)]
    attributes: BuildAttributes,
    #[serde(default)]
    relationships: BuildRelationships,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BuildAttributes {
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    uploaded_date: Option<String>,
    #[serde(default)]
    expired: Option<bool>,
    #[serde(default)]
    processing_state: Option<String>,
    #[serde(default)]
    min_os_version: Option<String>,
    #[serde(default)]
    expiration_date: Option<String>,
    #[serde(default)]
    computed_min_mac_os_version: Option<String>,
    #[serde(default)]
    computed_min_vision_os_version: Option<String>,
    #[serde(default)]
    build_audience_type: Option<String>,
    #[serde(default)]
    uses_non_exempt_encryption: Option<bool>,
    #[serde(default)]
    icon_asset_token: Option<IconAssetToken>,
}

/// The build's `iconAssetToken` template object. The icon URL is computed by
/// substituting `{w}`/`{h}`/`{f}` placeholders in `template_url`.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct IconAssetToken {
    #[serde(default)]
    template_url: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
}

impl IconAssetToken {
    /// Computes the concrete icon URL by substituting the `{w}`, `{h}`, and `{f}`
    /// placeholders in `template_url` (defaults: width/height `512`, format
    /// `png`). Returns `None` when no template URL is present. Mirrors the iOS
    /// `toIconUrl()` helper.
    fn to_icon_url(&self) -> Option<String> {
        let template = self.template_url.as_deref()?;
        let width = self.width.unwrap_or(512);
        let height = self.height.unwrap_or(512);
        Some(
            template
                .replace("{w}", &width.to_string())
                .replace("{h}", &height.to_string())
                .replace("{f}", "png"),
        )
    }
}

/// The `builds` to-one and to-many relationships we resolve against `included`.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BuildRelationships {
    #[serde(default)]
    pre_release_version: ToOneRelationship,
    #[serde(default)]
    build_beta_detail: ToOneRelationship,
    #[serde(default)]
    beta_app_review_submission: ToOneRelationship,
    #[serde(default)]
    beta_groups: ToManyRelationship,
    #[serde(default)]
    beta_build_localizations: ToManyRelationship,
}

/// A JSON:API to-many relationship: `{ "data": [{ "type": ..., "id": ... }, ...] }`.
#[derive(Deserialize, Default)]
struct ToManyRelationship {
    #[serde(default)]
    data: Vec<ResourceIdentifier>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PreReleaseVersionAttributes {
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    platform: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BuildBetaDetailAttributes {
    #[serde(default)]
    external_build_state: Option<String>,
    #[serde(default)]
    internal_build_state: Option<String>,
    #[serde(default)]
    auto_notify_enabled: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BetaAppReviewSubmissionAttributes {
    #[serde(default)]
    beta_review_state: Option<String>,
    #[serde(default)]
    submitted_date: Option<String>,
}

/// The heterogeneous `included[]` entries of a build document, dispatched by
/// their JSON:API `type`. Unknown types deserialize to [`BuildIncluded::Other`]
/// and are ignored.
#[derive(Deserialize)]
#[serde(tag = "type")]
enum BuildIncluded {
    #[serde(rename = "preReleaseVersions")]
    PreReleaseVersions {
        id: String,
        #[serde(default)]
        attributes: PreReleaseVersionAttributes,
    },
    #[serde(rename = "buildBetaDetails")]
    BuildBetaDetails {
        id: String,
        #[serde(default)]
        attributes: BuildBetaDetailAttributes,
    },
    #[serde(rename = "betaAppReviewSubmissions")]
    BetaAppReviewSubmissions {
        id: String,
        #[serde(default)]
        attributes: BetaAppReviewSubmissionAttributes,
    },
    #[serde(rename = "betaGroups")]
    BetaGroups(BetaGroupResource),
    #[serde(rename = "betaBuildLocalizations")]
    BetaBuildLocalizations(BetaBuildLocalizationResource),
    #[serde(other)]
    Other,
}

/// Typed index of a build document's `included[]`, keyed by resource id, so each
/// of a build's relationship ids can be resolved into the enrichment it carries.
#[derive(Default)]
struct IncludedIndex {
    pre_release_versions: HashMap<String, PreReleaseVersionAttributes>,
    build_beta_details: HashMap<String, BuildBetaDetailAttributes>,
    beta_app_review_submissions: HashMap<String, BetaAppReviewSubmissionAttributes>,
    beta_groups: HashMap<String, BetaGroupResource>,
    beta_build_localizations: HashMap<String, BetaBuildLocalizationResource>,
}

impl IncludedIndex {
    /// Builds the index by consuming the heterogeneous `included[]`, routing each
    /// entry into its per-type map and discarding unknown types.
    fn from_included(included: Vec<BuildIncluded>) -> Self {
        let mut index = Self::default();
        for resource in included {
            match resource {
                BuildIncluded::PreReleaseVersions { id, attributes } => {
                    index.pre_release_versions.insert(id, attributes);
                }
                BuildIncluded::BuildBetaDetails { id, attributes } => {
                    index.build_beta_details.insert(id, attributes);
                }
                BuildIncluded::BetaAppReviewSubmissions { id, attributes } => {
                    index.beta_app_review_submissions.insert(id, attributes);
                }
                BuildIncluded::BetaGroups(resource) => {
                    index.beta_groups.insert(resource.id.clone(), resource);
                }
                BuildIncluded::BetaBuildLocalizations(resource) => {
                    index
                        .beta_build_localizations
                        .insert(resource.id.clone(), resource);
                }
                BuildIncluded::Other => {}
            }
        }
        index
    }
}

/// Maps a build resource into an enriched [`BuildInfo`], resolving each
/// relationship id against `included`. `app_id` is the owning app id, which may
/// be `""` when not known at the call site (the group / detail / current paths).
fn build_info_from(resource: &BuildResource, app_id: &str, included: &IncludedIndex) -> BuildInfo {
    let attributes = &resource.attributes;
    let relationships = &resource.relationships;

    let pre_release = relationships
        .pre_release_version
        .data
        .as_ref()
        .and_then(|rel| included.pre_release_versions.get(&rel.id));
    let beta_detail = relationships
        .build_beta_detail
        .data
        .as_ref()
        .and_then(|rel| included.build_beta_details.get(&rel.id));
    let review_submission = relationships
        .beta_app_review_submission
        .data
        .as_ref()
        .and_then(|rel| included.beta_app_review_submissions.get(&rel.id));

    BuildInfo {
        id: resource.id.clone(),
        app_id: app_id.to_string(),
        version: attributes.version.clone(),
        uploaded_date: attributes.uploaded_date.clone(),
        expired: attributes.expired,
        processing_state: attributes.processing_state.clone(),
        min_os_version: attributes.min_os_version.clone(),
        expiration_date: attributes.expiration_date.clone(),
        marketing_version: pre_release.and_then(|p| p.version.clone()),
        platform: pre_release.and_then(|p| p.platform.clone()),
        external_build_state: beta_detail.and_then(|d| d.external_build_state.clone()),
        internal_build_state: beta_detail.and_then(|d| d.internal_build_state.clone()),
        auto_notify_enabled: beta_detail.and_then(|d| d.auto_notify_enabled),
        beta_review_state: review_submission.and_then(|s| s.beta_review_state.clone()),
        submitted_date: review_submission.and_then(|s| s.submitted_date.clone()),
        computed_min_mac_os_version: attributes.computed_min_mac_os_version.clone(),
        computed_min_vision_os_version: attributes.computed_min_vision_os_version.clone(),
        build_audience_type: attributes.build_audience_type.clone(),
        uses_non_exempt_encryption: attributes.uses_non_exempt_encryption,
        icon_url: attributes
            .icon_asset_token
            .as_ref()
            .and_then(IconAssetToken::to_icon_url),
    }
}

// ---------------------------------------------------------------------------
// Beta groups (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `betaGroups` resources.
#[derive(Deserialize)]
struct BetaGroupsResponse {
    #[serde(default)]
    data: Vec<BetaGroupResource>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document wrapping one `betaGroups`, as returned by
/// the create (POST) and update (PATCH) endpoints: `{ "data": { ... } }`.
#[derive(Deserialize)]
struct BetaGroupDocument {
    data: BetaGroupResource,
}

#[derive(Deserialize)]
struct BetaGroupResource {
    id: String,
    #[serde(default)]
    attributes: BetaGroupAttributes,
    #[serde(default)]
    relationships: BetaGroupRelationships,
}

/// The `betaGroups` relationships we care about. Only `app` is read, and only to
/// recover the owning app id when it is not otherwise known (the update path).
#[derive(Deserialize, Default)]
struct BetaGroupRelationships {
    #[serde(default)]
    app: ToOneRelationship,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BetaGroupAttributes {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    created_date: Option<String>,
    #[serde(default)]
    is_internal_group: Option<bool>,
    #[serde(default)]
    has_access_to_all_builds: Option<bool>,
    #[serde(default)]
    public_link_enabled: Option<bool>,
    #[serde(default)]
    public_link: Option<String>,
    #[serde(default)]
    feedback_enabled: Option<bool>,
}

impl BetaGroupResource {
    fn into_beta_group_info(self, app_id: &str) -> BetaGroupInfo {
        BetaGroupInfo {
            id: self.id,
            app_id: app_id.to_string(),
            name: self.attributes.name,
            created_date: self.attributes.created_date,
            is_internal_group: self.attributes.is_internal_group,
            has_access_to_all_builds: self.attributes.has_access_to_all_builds,
            public_link_enabled: self.attributes.public_link_enabled,
            public_link: self.attributes.public_link,
            feedback_enabled: self.attributes.feedback_enabled,
        }
    }

    /// Borrowing variant of [`Self::into_beta_group_info`] for resources held in
    /// an [`IncludedIndex`] (which cannot be consumed by value).
    fn to_beta_group_info(&self, app_id: &str) -> BetaGroupInfo {
        BetaGroupInfo {
            id: self.id.clone(),
            app_id: app_id.to_string(),
            name: self.attributes.name.clone(),
            created_date: self.attributes.created_date.clone(),
            is_internal_group: self.attributes.is_internal_group,
            has_access_to_all_builds: self.attributes.has_access_to_all_builds,
            public_link_enabled: self.attributes.public_link_enabled,
            public_link: self.attributes.public_link.clone(),
            feedback_enabled: self.attributes.feedback_enabled,
        }
    }

    /// Maps a resource whose owning app id is not known from the call site (the
    /// update path), recovering `app_id` from the JSON:API `relationships.app`
    /// when present and falling back to an empty string otherwise — the ASC
    /// PATCH response carries no app relationship, so this is the simplest
    /// correct behavior without a second round-trip.
    fn into_beta_group_info_inferring_app(self) -> BetaGroupInfo {
        let app_id = self
            .relationships
            .app
            .data
            .as_ref()
            .map(|rel| rel.id.clone())
            .unwrap_or_default();
        self.into_beta_group_info(&app_id)
    }
}

// ---------------------------------------------------------------------------
// Beta testers (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `betaTesters` resources.
#[derive(Deserialize)]
struct BetaTestersResponse {
    #[serde(default)]
    data: Vec<BetaTesterResource>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document wrapping one `betaTesters`, as returned
/// by the create (POST) endpoint: `{ "data": { ... } }`.
#[derive(Deserialize)]
struct BetaTesterDocument {
    data: BetaTesterResource,
}

/// Minimal projection of a JSON:API collection used solely to read the total
/// item count from `meta.paging.total`. The full resource list is ignored, so a
/// `limit=1` request can report the count without materializing every tester.
#[derive(Deserialize, Default)]
struct BetaTestersCountResponse {
    #[serde(default)]
    meta: Option<Meta>,
}

/// JSON:API top-level `meta` object, narrowed to the paging block we read.
#[derive(Deserialize, Default)]
struct Meta {
    #[serde(default)]
    paging: Option<Paging>,
}

/// JSON:API `meta.paging` object, narrowed to the `total` count.
#[derive(Deserialize, Default)]
struct Paging {
    #[serde(default)]
    total: u32,
}

impl BetaTestersCountResponse {
    /// The reported total, defaulting to `0` when `meta`/`paging`/`total` is
    /// absent.
    fn total(&self) -> u32 {
        self.meta
            .as_ref()
            .and_then(|m| m.paging.as_ref())
            .map(|p| p.total)
            .unwrap_or(0)
    }
}

#[derive(Deserialize)]
struct BetaTesterResource {
    id: String,
    #[serde(default)]
    attributes: BetaTesterAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BetaTesterAttributes {
    #[serde(default)]
    first_name: Option<String>,
    #[serde(default)]
    last_name: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    invite_type: Option<String>,
    #[serde(default)]
    state: Option<String>,
}

impl BetaTesterResource {
    fn into_beta_tester_info(self) -> BetaTesterInfo {
        BetaTesterInfo {
            id: self.id,
            first_name: self.attributes.first_name,
            last_name: self.attributes.last_name,
            email: self.attributes.email,
            invite_type: self.attributes.invite_type,
            state: self.attributes.state,
        }
    }
}

// ---------------------------------------------------------------------------
// Beta build localizations (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `betaBuildLocalizations` resources.
#[derive(Deserialize)]
struct BetaBuildLocalizationsResponse {
    #[serde(default)]
    data: Vec<BetaBuildLocalizationResource>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document wrapping one `betaBuildLocalizations`, as
/// returned by the create (POST) and update (PATCH) endpoints: `{ "data": { ... } }`.
#[derive(Deserialize)]
struct BetaBuildLocalizationDocument {
    data: BetaBuildLocalizationResource,
}

#[derive(Deserialize)]
struct BetaBuildLocalizationResource {
    id: String,
    #[serde(default)]
    attributes: BetaBuildLocalizationAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BetaBuildLocalizationAttributes {
    #[serde(default)]
    locale: Option<String>,
    #[serde(default)]
    whats_new: Option<String>,
}

impl BetaBuildLocalizationResource {
    fn into_beta_build_localization_info(self) -> BetaBuildLocalizationInfo {
        BetaBuildLocalizationInfo {
            id: self.id,
            locale: self.attributes.locale.unwrap_or_default(),
            whats_new: self.attributes.whats_new,
        }
    }

    /// Borrowing variant of [`Self::into_beta_build_localization_info`] for
    /// resources held in an [`IncludedIndex`] (which cannot be consumed by value).
    fn to_beta_build_localization_info(&self) -> BetaBuildLocalizationInfo {
        BetaBuildLocalizationInfo {
            id: self.id.clone(),
            locale: self.attributes.locale.clone().unwrap_or_default(),
            whats_new: self.attributes.whats_new.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Beta app localizations (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `betaAppLocalizations` resources.
#[derive(Deserialize)]
struct BetaAppLocalizationsResponse {
    #[serde(default)]
    data: Vec<BetaAppLocalizationResource>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document wrapping one `betaAppLocalizations`, as
/// returned by the create (POST) and update (PATCH) endpoints: `{ "data": { ... } }`.
#[derive(Deserialize)]
struct BetaAppLocalizationDocument {
    data: BetaAppLocalizationResource,
}

#[derive(Deserialize)]
struct BetaAppLocalizationResource {
    id: String,
    #[serde(default)]
    attributes: BetaAppLocalizationAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BetaAppLocalizationAttributes {
    #[serde(default)]
    locale: Option<String>,
    #[serde(default)]
    feedback_email: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

impl BetaAppLocalizationResource {
    fn into_beta_app_localization_info(self) -> BetaAppLocalizationInfo {
        BetaAppLocalizationInfo {
            id: self.id,
            locale: self.attributes.locale.unwrap_or_default(),
            feedback_email: self.attributes.feedback_email,
            description: self.attributes.description,
        }
    }
}

// ---------------------------------------------------------------------------
// Accessibility declarations (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `accessibilityDeclarations` resources.
#[derive(Deserialize)]
struct AccessibilityDeclarationsResponse {
    #[serde(default)]
    data: Vec<AccessibilityDeclarationResource>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document wrapping one `accessibilityDeclarations`,
/// as returned by the create (POST) and update (PATCH) endpoints:
/// `{ "data": { ... } }`.
#[derive(Deserialize)]
struct AccessibilityDeclarationDocument {
    data: AccessibilityDeclarationResource,
}

#[derive(Deserialize)]
struct AccessibilityDeclarationResource {
    id: String,
    #[serde(default)]
    attributes: AccessibilityDeclarationAttributes,
}

/// App Store Connect `accessibilityDeclarations` attributes.
///
/// Note the wire key for the host's `supports_differentiate_without_color` is
/// `supportsDifferentiateWithoutColorAlone` (with an `Alone` suffix), mapped
/// explicitly below; the other eight `supports*` keys are 1:1.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AccessibilityDeclarationAttributes {
    #[serde(default)]
    device_family: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    supports_audio_descriptions: Option<bool>,
    #[serde(default)]
    supports_captions: Option<bool>,
    #[serde(default)]
    supports_dark_interface: Option<bool>,
    #[serde(default, rename = "supportsDifferentiateWithoutColorAlone")]
    supports_differentiate_without_color: Option<bool>,
    #[serde(default)]
    supports_larger_text: Option<bool>,
    #[serde(default)]
    supports_reduced_motion: Option<bool>,
    #[serde(default)]
    supports_sufficient_contrast: Option<bool>,
    #[serde(default)]
    supports_voice_control: Option<bool>,
    #[serde(default)]
    supports_voiceover: Option<bool>,
}

impl AccessibilityDeclarationResource {
    fn into_accessibility_declaration_info(self) -> AccessibilityDeclarationInfo {
        let a = self.attributes;
        AccessibilityDeclarationInfo {
            id: self.id,
            device_family: a.device_family.unwrap_or_default(),
            state: a.state,
            supports_audio_descriptions: a.supports_audio_descriptions.unwrap_or(false),
            supports_captions: a.supports_captions.unwrap_or(false),
            supports_dark_interface: a.supports_dark_interface.unwrap_or(false),
            supports_differentiate_without_color: a
                .supports_differentiate_without_color
                .unwrap_or(false),
            supports_larger_text: a.supports_larger_text.unwrap_or(false),
            supports_reduced_motion: a.supports_reduced_motion.unwrap_or(false),
            supports_sufficient_contrast: a.supports_sufficient_contrast.unwrap_or(false),
            supports_voice_control: a.supports_voice_control.unwrap_or(false),
            supports_voiceover: a.supports_voiceover.unwrap_or(false),
        }
    }
}

// ---------------------------------------------------------------------------
// App info localizations (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `appInfoLocalizations` resources.
#[derive(Deserialize)]
struct AppInfoLocalizationsResponse {
    #[serde(default)]
    data: Vec<AppInfoLocalizationResource>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document wrapping one `appInfoLocalizations`, as
/// returned by the create (POST) and update (PATCH) endpoints: `{ "data": { ... } }`.
#[derive(Deserialize)]
struct AppInfoLocalizationDocument {
    data: AppInfoLocalizationResource,
}

#[derive(Deserialize)]
struct AppInfoLocalizationResource {
    id: String,
    #[serde(default)]
    attributes: AppInfoLocalizationAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppInfoLocalizationAttributes {
    #[serde(default)]
    locale: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default)]
    privacy_policy_url: Option<String>,
    #[serde(default)]
    privacy_choices_url: Option<String>,
    #[serde(default)]
    privacy_policy_text: Option<String>,
}

impl AppInfoLocalizationResource {
    fn into_app_info_localization_info(self) -> AppInfoLocalizationInfo {
        AppInfoLocalizationInfo {
            id: self.id,
            locale: self.attributes.locale.unwrap_or_default(),
            name: self.attributes.name,
            subtitle: self.attributes.subtitle,
            privacy_policy_url: self.attributes.privacy_policy_url,
            privacy_choices_url: self.attributes.privacy_choices_url,
            privacy_policy_text: self.attributes.privacy_policy_text,
        }
    }

    /// Borrowing variant of [`Self::into_app_info_localization_info`] for
    /// resources held in an `included` index (which cannot be consumed by value).
    fn to_app_info_localization_info(&self) -> AppInfoLocalizationInfo {
        AppInfoLocalizationInfo {
            id: self.id.clone(),
            locale: self.attributes.locale.clone().unwrap_or_default(),
            name: self.attributes.name.clone(),
            subtitle: self.attributes.subtitle.clone(),
            privacy_policy_url: self.attributes.privacy_policy_url.clone(),
            privacy_choices_url: self.attributes.privacy_choices_url.clone(),
            privacy_policy_text: self.attributes.privacy_policy_text.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// App Store version localizations (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `appStoreVersionLocalizations` resources.
#[derive(Deserialize)]
struct AppStoreLocalizationsResponse {
    #[serde(default)]
    data: Vec<AppStoreLocalizationResource>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize)]
struct AppStoreLocalizationResource {
    id: String,
    #[serde(default)]
    attributes: AppStoreLocalizationAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppStoreLocalizationAttributes {
    #[serde(default)]
    locale: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    keywords: Option<String>,
    #[serde(default)]
    promotional_text: Option<String>,
    #[serde(default)]
    support_url: Option<String>,
    #[serde(default)]
    marketing_url: Option<String>,
    #[serde(default)]
    whats_new: Option<String>,
}

impl AppStoreLocalizationResource {
    fn into_app_store_localization_info(self) -> AppStoreLocalizationInfo {
        AppStoreLocalizationInfo {
            id: self.id,
            locale: self.attributes.locale,
            description: self.attributes.description,
            keywords: self.attributes.keywords,
            promotional_text: self.attributes.promotional_text,
            support_url: self.attributes.support_url,
            marketing_url: self.attributes.marketing_url,
            whats_new: self.attributes.whats_new,
        }
    }
}

// ---------------------------------------------------------------------------
// App Store screenshots (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `appScreenshotSets` resources, with the related
/// `appScreenshots` carried in `included[]`.
#[derive(Deserialize)]
struct AppScreenshotSetsResponse {
    #[serde(default)]
    data: Vec<AppScreenshotSetResource>,
    #[serde(default)]
    included: Vec<AppScreenshotIncluded>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize)]
struct AppScreenshotSetResource {
    id: String,
    #[serde(default)]
    attributes: AppScreenshotSetAttributes,
    #[serde(default)]
    relationships: AppScreenshotSetRelationships,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppScreenshotSetAttributes {
    #[serde(default)]
    screenshot_display_type: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppScreenshotSetRelationships {
    #[serde(default)]
    app_screenshots: ToManyRelationship,
}

#[derive(Deserialize)]
struct AppScreenshotResource {
    id: String,
    #[serde(default)]
    attributes: AppScreenshotAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppScreenshotAttributes {
    #[serde(default)]
    file_name: Option<String>,
    #[serde(default)]
    file_size: Option<i32>,
    #[serde(default)]
    image_asset: Option<ImageAsset>,
}

/// A screenshot's `imageAsset` template object. The image URL is computed by
/// substituting `{w}`/`{h}`/`{f}` placeholders in `template_url`, reusing the
/// same substitution rules as the build [`IconAssetToken`].
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ImageAsset {
    #[serde(default)]
    template_url: Option<String>,
    #[serde(default)]
    width: Option<i32>,
    #[serde(default)]
    height: Option<i32>,
}

impl ImageAsset {
    /// Computes the concrete image URL by substituting the `{w}`, `{h}`, and
    /// `{f}` placeholders in `template_url` (defaults: width/height `512`, format
    /// `png`). Returns `None` when no template URL is present. Mirrors
    /// [`IconAssetToken::to_icon_url`].
    fn to_image_url(&self) -> Option<String> {
        let template = self.template_url.as_deref()?;
        let width = self.width.unwrap_or(512);
        let height = self.height.unwrap_or(512);
        Some(
            template
                .replace("{w}", &width.to_string())
                .replace("{h}", &height.to_string())
                .replace("{f}", "png"),
        )
    }
}

/// The heterogeneous `included[]` entries of an `appScreenshotSets` document.
/// Only `appScreenshots` carry data we resolve; unknown types deserialize to
/// [`AppScreenshotIncluded::Other`] and are ignored.
#[derive(Deserialize)]
#[serde(tag = "type")]
enum AppScreenshotIncluded {
    #[serde(rename = "appScreenshots")]
    AppScreenshots(AppScreenshotResource),
    #[serde(other)]
    Other,
}

impl AppScreenshotResource {
    /// Maps a screenshot resource into a [`ScreenshotInfo`], computing `image_url`
    /// from its `imageAsset` template and pulling `width`/`height` from the same.
    fn to_screenshot_info(&self) -> ScreenshotInfo {
        let image_asset = self.attributes.image_asset.as_ref();
        ScreenshotInfo {
            id: self.id.clone(),
            image_url: image_asset.and_then(ImageAsset::to_image_url),
            file_name: self.attributes.file_name.clone(),
            file_size: self.attributes.file_size,
            width: image_asset.and_then(|asset| asset.width),
            height: image_asset.and_then(|asset| asset.height),
        }
    }
}

/// A JSON:API single-resource document wrapping one `appScreenshotSets`, as
/// returned by the create (POST) endpoint: `{ "data": { ... } }`.
#[derive(Deserialize)]
struct AppScreenshotSetDocument {
    data: AppScreenshotSetResource,
}

/// A JSON:API single-resource document wrapping one `appScreenshots` as returned
/// by the reserve (POST) endpoint: `{ "data": { ... } }`. Uses the reservation
/// shape ([`AppScreenshotReservation`]) so the pre-signed `uploadOperations` are
/// available to the caller.
#[derive(Deserialize)]
struct AppScreenshotDocument {
    data: AppScreenshotReservation,
}

/// A JSON:API single-resource document wrapping one `appScreenshots` as returned
/// by the commit (PATCH) endpoint: `{ "data": { ... } }`. Uses the read shape
/// ([`AppScreenshotResource`]) so the committed screenshot can be mapped straight
/// into a [`ScreenshotInfo`] via [`AppScreenshotResource::to_screenshot_info`].
#[derive(Deserialize)]
struct AppScreenshotDocumentResource {
    data: AppScreenshotResource,
}

/// An `appScreenshots` resource as seen by the reserve step: alongside its `id`
/// it carries the `uploadOperations` describing the pre-signed chunk uploads that
/// must be performed before the commit. Distinct from [`AppScreenshotResource`]
/// (the read/commit shape) because only the reserve response exposes upload
/// operations.
#[derive(Deserialize)]
struct AppScreenshotReservation {
    id: String,
    #[serde(default)]
    attributes: AppScreenshotReservationAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppScreenshotReservationAttributes {
    #[serde(default)]
    upload_operations: Vec<UploadOperation>,
}

/// A single pre-signed chunk upload instruction returned by the reserve step. The
/// image is uploaded in `length`-byte slices at `offset` via `method` to `url`,
/// applying every `request_headers` entry. These URLs are pre-signed, so the
/// bearer token is NOT attached when performing them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadOperation {
    method: String,
    url: String,
    length: i64,
    offset: i64,
    #[serde(default)]
    request_headers: Vec<HttpHeader>,
}

/// A single HTTP header to apply to a pre-signed chunk upload request.
#[derive(Deserialize)]
struct HttpHeader {
    name: String,
    value: String,
}

// ---------------------------------------------------------------------------
// App infos (JSON:API) — full App Info detail (categories + age rating)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `appInfos` resources, with related
/// `appInfoLocalizations` and `ageRatingDeclarations` carried in the
/// heterogeneous `included[]` when requested via `include`. The category
/// relationships are read directly from each app-info resource's
/// `relationships`, so the category resources themselves need not be parsed.
#[derive(Deserialize)]
struct AppInfosResponse {
    #[serde(default)]
    data: Vec<AppInfoResource>,
    #[serde(default)]
    included: Vec<AppInfoIncluded>,
}

#[derive(Deserialize)]
struct AppInfoResource {
    id: String,
    #[serde(default)]
    attributes: AppInfoResourceAttributes,
    #[serde(default)]
    relationships: AppInfoResourceRelationships,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppInfoResourceAttributes {
    #[serde(default)]
    app_store_age_rating: Option<String>,
}

/// The `appInfos` relationships we resolve: the four category to-one links and
/// the age-rating declaration to-one link.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppInfoResourceRelationships {
    #[serde(default)]
    primary_category: ToOneRelationship,
    #[serde(default)]
    primary_subcategory_one: ToOneRelationship,
    #[serde(default)]
    secondary_category: ToOneRelationship,
    #[serde(default)]
    secondary_subcategory_one: ToOneRelationship,
    #[serde(default)]
    age_rating_declaration: ToOneRelationship,
}

/// The light `appInfos` page the Stores listings read
/// ([`AppStoreClient::fetch_app_info_listings`]): each app info's state and
/// the ids of its localizations, which come in `included[]`.
#[derive(Deserialize)]
struct AppInfoListingsResponse {
    #[serde(default)]
    data: Vec<AppInfoListingResource>,
    #[serde(default)]
    included: Vec<AppInfoIncluded>,
}

#[derive(Deserialize)]
struct AppInfoListingResource {
    id: String,
    #[serde(default)]
    attributes: AppInfoListingAttributes,
    #[serde(default)]
    relationships: AppInfoListingRelationships,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppInfoListingAttributes {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    app_store_state: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppInfoListingRelationships {
    #[serde(default)]
    app_info_localizations: ToManyRelationship,
}

/// One app info of an app (an app has a live one and, while a new version is
/// being prepared, an editable one) with its localizations: what the Stores
/// listings need to pick the name / subtitle matching a version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppInfoListing {
    pub(crate) id: String,
    /// ASC `state` (e.g. `READY_FOR_DISTRIBUTION`, `PREPARE_FOR_SUBMISSION`).
    pub(crate) state: Option<String>,
    /// ASC `appStoreState` (deprecated by Apple; e.g. `READY_FOR_SALE`).
    pub(crate) app_store_state: Option<String>,
    pub(crate) localizations: Vec<AppInfoLocalizationInfo>,
}

/// The heterogeneous `included[]` entries of an app-info document, dispatched by
/// their JSON:API `type`. Only `appInfoLocalizations` and `ageRatingDeclarations`
/// are read; unknown types (e.g. `appCategories`) deserialize to
/// [`AppInfoIncluded::Other`] and are ignored.
#[derive(Deserialize)]
#[serde(tag = "type")]
enum AppInfoIncluded {
    #[serde(rename = "appInfoLocalizations")]
    AppInfoLocalizations(AppInfoLocalizationResource),
    #[serde(rename = "ageRatingDeclarations")]
    AgeRatingDeclarations(AgeRatingDeclarationResource),
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct AgeRatingDeclarationResource {
    id: String,
    #[serde(default)]
    attributes: AgeRatingDeclarationAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AgeRatingDeclarationAttributes {
    #[serde(default)]
    alcohol_tobacco_or_drug_use_or_references: Option<String>,
    #[serde(default)]
    contests: Option<String>,
    #[serde(default)]
    gambling_simulated: Option<String>,
    #[serde(default)]
    guns_or_other_weapons: Option<String>,
    #[serde(default)]
    medical_or_treatment_information: Option<String>,
    #[serde(default)]
    profanity_or_crude_humor: Option<String>,
    #[serde(default)]
    sexual_content_graphic_and_nudity: Option<String>,
    #[serde(default)]
    sexual_content_or_nudity: Option<String>,
    #[serde(default)]
    horror_or_fear_themes: Option<String>,
    #[serde(default)]
    mature_or_suggestive_themes: Option<String>,
    #[serde(default)]
    violence_cartoon_or_fantasy: Option<String>,
    #[serde(default)]
    violence_realistic: Option<String>,
    #[serde(default)]
    violence_realistic_prolonged_graphic_or_sadistic: Option<String>,
    #[serde(default)]
    is_advertising: Option<bool>,
    #[serde(default)]
    is_gambling: Option<bool>,
    #[serde(default)]
    is_unrestricted_web_access: Option<bool>,
    #[serde(default)]
    is_user_generated_content: Option<bool>,
    #[serde(default)]
    age_rating_override_v2: Option<String>,
}

impl AgeRatingDeclarationResource {
    fn into_age_rating_declaration_info(self) -> AgeRatingDeclarationInfo {
        let a = self.attributes;
        AgeRatingDeclarationInfo {
            id: self.id,
            alcohol_tobacco_or_drug_use_or_references: a.alcohol_tobacco_or_drug_use_or_references,
            contests: a.contests,
            gambling_simulated: a.gambling_simulated,
            guns_or_other_weapons: a.guns_or_other_weapons,
            medical_or_treatment_information: a.medical_or_treatment_information,
            profanity_or_crude_humor: a.profanity_or_crude_humor,
            sexual_content_graphic_and_nudity: a.sexual_content_graphic_and_nudity,
            sexual_content_or_nudity: a.sexual_content_or_nudity,
            horror_or_fear_themes: a.horror_or_fear_themes,
            mature_or_suggestive_themes: a.mature_or_suggestive_themes,
            violence_cartoon_or_fantasy: a.violence_cartoon_or_fantasy,
            violence_realistic: a.violence_realistic,
            violence_realistic_prolonged_graphic_or_sadistic: a
                .violence_realistic_prolonged_graphic_or_sadistic,
            is_advertising: a.is_advertising,
            is_gambling: a.is_gambling,
            is_unrestricted_web_access: a.is_unrestricted_web_access,
            is_user_generated_content: a.is_user_generated_content,
            age_rating_override_v2: a.age_rating_override_v2,
        }
    }
}

/// A JSON:API single-resource document of one `apps`, narrowed to the
/// `sku`/`primaryLocale`/`contentRightsDeclaration` attributes the App Info
/// detail merges in: `{ "data": { ... } }`.
#[derive(Deserialize)]
struct AppDetailDocument {
    data: AppDetailResource,
}

#[derive(Deserialize)]
struct AppDetailResource {
    #[serde(default)]
    attributes: AppDetailAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppDetailAttributes {
    #[serde(default)]
    sku: Option<String>,
    #[serde(default)]
    primary_locale: Option<String>,
    #[serde(default)]
    content_rights_declaration: Option<String>,
}

// ---------------------------------------------------------------------------
// App categories (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `appCategories` resources. The subcategory ids
/// are read from each top-level category's `relationships.subcategories`; the
/// subcategory resources carried in `included[]` are not parsed (their ids are
/// already present in the parent's relationships).
#[derive(Deserialize)]
struct AppCategoriesResponse {
    #[serde(default)]
    data: Vec<AppCategoryResource>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize)]
struct AppCategoryResource {
    id: String,
    #[serde(default)]
    relationships: AppCategoryRelationships,
}

#[derive(Deserialize, Default)]
struct AppCategoryRelationships {
    #[serde(default)]
    subcategories: ToManyRelationship,
}

impl AppCategoryResource {
    fn into_app_category_info(self) -> AppCategoryInfo {
        AppCategoryInfo {
            id: self.id,
            subcategory_ids: self
                .relationships
                .subcategories
                .data
                .into_iter()
                .map(|rel| rel.id)
                .collect(),
        }
    }
}

// ---------------------------------------------------------------------------
// Beta app review detail (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API single-resource document wrapping one `betaAppReviewDetails`, as
/// returned by the app-relationship fetch (`GET`) and the update (`PATCH`)
/// endpoints: `{ "data": { ... } }`. App Store Connect exposes exactly one beta
/// app review detail per app, so this is a single object, not a list.
#[derive(Deserialize)]
struct BetaAppReviewDetailDocument {
    data: BetaAppReviewDetailResource,
}

#[derive(Deserialize)]
struct BetaAppReviewDetailResource {
    id: String,
    #[serde(default)]
    attributes: BetaAppReviewDetailAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BetaAppReviewDetailAttributes {
    #[serde(default)]
    contact_first_name: Option<String>,
    #[serde(default)]
    contact_last_name: Option<String>,
    #[serde(default)]
    contact_email: Option<String>,
    #[serde(default)]
    contact_phone: Option<String>,
    #[serde(default)]
    demo_account_name: Option<String>,
    #[serde(default)]
    demo_account_password: Option<String>,
    #[serde(default, rename = "demoAccountRequired")]
    is_demo_account_required: Option<bool>,
    #[serde(default)]
    notes: Option<String>,
}

impl BetaAppReviewDetailResource {
    fn into_beta_app_review_detail_info(self) -> BetaAppReviewDetailInfo {
        BetaAppReviewDetailInfo {
            id: self.id,
            contact_first_name: self.attributes.contact_first_name,
            contact_last_name: self.attributes.contact_last_name,
            contact_email: self.attributes.contact_email,
            contact_phone: self.attributes.contact_phone,
            demo_account_name: self.attributes.demo_account_name,
            demo_account_password: self.attributes.demo_account_password,
            is_demo_account_required: self.attributes.is_demo_account_required,
            notes: self.attributes.notes,
        }
    }
}

// ---------------------------------------------------------------------------
// App review detail (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API single-resource document wrapping one `appStoreReviewDetails`, as
/// returned by the version-relationship fetch (`GET`) and the update (`PATCH`)
/// endpoints: `{ "data": { ... } }`. App Store Connect exposes at most one app
/// review detail per version, so this is a single object, not a list; `data`
/// may be null/absent when none is attached.
#[derive(Deserialize)]
struct AppReviewDetailDocument {
    #[serde(default)]
    data: Option<AppReviewDetailResource>,
}

#[derive(Deserialize)]
struct AppReviewDetailResource {
    id: String,
    #[serde(default)]
    attributes: AppReviewDetailAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppReviewDetailAttributes {
    #[serde(default)]
    contact_first_name: Option<String>,
    #[serde(default)]
    contact_last_name: Option<String>,
    #[serde(default)]
    contact_email: Option<String>,
    #[serde(default)]
    contact_phone: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    demo_account_name: Option<String>,
    #[serde(default)]
    demo_account_password: Option<String>,
    #[serde(default, rename = "demoAccountRequired")]
    is_demo_account_required: Option<bool>,
}

impl AppReviewDetailResource {
    fn into_app_review_detail_info(self) -> AppReviewDetailInfo {
        AppReviewDetailInfo {
            id: self.id,
            contact_first_name: self.attributes.contact_first_name,
            contact_last_name: self.attributes.contact_last_name,
            contact_email: self.attributes.contact_email,
            contact_phone: self.attributes.contact_phone,
            notes: self.attributes.notes,
            demo_account_name: self.attributes.demo_account_name,
            demo_account_password: self.attributes.demo_account_password,
            is_demo_account_required: self.attributes.is_demo_account_required,
        }
    }
}

/// The writable attributes of an app review detail: only the `Some` ones, as
/// both the create and the update send them.
#[allow(clippy::too_many_arguments)]
fn app_review_detail_attributes(
    contact_first_name: Option<&str>,
    contact_last_name: Option<&str>,
    contact_email: Option<&str>,
    contact_phone: Option<&str>,
    notes: Option<&str>,
    demo_account_name: Option<&str>,
    demo_account_password: Option<&str>,
    is_demo_account_required: Option<bool>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut attributes = serde_json::Map::new();
    if let Some(value) = contact_first_name {
        attributes.insert("contactFirstName".into(), json!(value));
    }
    if let Some(value) = contact_last_name {
        attributes.insert("contactLastName".into(), json!(value));
    }
    if let Some(value) = contact_email {
        attributes.insert("contactEmail".into(), json!(value));
    }
    if let Some(value) = contact_phone {
        attributes.insert("contactPhone".into(), json!(value));
    }
    if let Some(value) = notes {
        attributes.insert("notes".into(), json!(value));
    }
    if let Some(value) = demo_account_name {
        attributes.insert("demoAccountName".into(), json!(value));
    }
    if let Some(value) = demo_account_password {
        attributes.insert("demoAccountPassword".into(), json!(value));
    }
    if let Some(value) = is_demo_account_required {
        attributes.insert("demoAccountRequired".into(), json!(value));
    }
    attributes
}

// ---------------------------------------------------------------------------
// Users & user invitations (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `users` resources.
#[derive(Deserialize)]
struct UsersResponse {
    #[serde(default)]
    data: Vec<UserResource>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize)]
struct UserResource {
    id: String,
    #[serde(default)]
    attributes: UserAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UserAttributes {
    #[serde(default)]
    first_name: Option<String>,
    #[serde(default)]
    last_name: Option<String>,
    /// App Store Connect stores the member's login email in `username`.
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    all_apps_visible: Option<bool>,
    #[serde(default)]
    provisioning_allowed: Option<bool>,
}

impl UserResource {
    fn into_team_member_info(self) -> TeamMemberInfo {
        TeamMemberInfo {
            id: self.id,
            first_name: self.attributes.first_name,
            last_name: self.attributes.last_name,
            username: self.attributes.username,
            roles: self.attributes.roles,
        }
    }

    /// Maps an active member into the unified [`UserInfo`]: `email` is taken from
    /// the `username` attribute, `is_pending` is `false`, and `expiration_date`
    /// is always `None`.
    fn into_active_user_info(self) -> UserInfo {
        UserInfo {
            id: self.id,
            first_name: self.attributes.first_name,
            last_name: self.attributes.last_name,
            email: self.attributes.username,
            roles: self.attributes.roles,
            all_apps_visible: self.attributes.all_apps_visible.unwrap_or(false),
            provisioning_allowed: self.attributes.provisioning_allowed.unwrap_or(false),
            is_pending: false,
            expiration_date: None,
        }
    }
}

/// A JSON:API document page of `userInvitations` resources.
#[derive(Deserialize)]
struct UserInvitationsResponse {
    #[serde(default)]
    data: Vec<UserInvitationResource>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize)]
struct UserInvitationResource {
    id: String,
    #[serde(default)]
    attributes: UserInvitationAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UserInvitationAttributes {
    #[serde(default)]
    first_name: Option<String>,
    #[serde(default)]
    last_name: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    all_apps_visible: Option<bool>,
    #[serde(default)]
    provisioning_allowed: Option<bool>,
    #[serde(default)]
    expiration_date: Option<String>,
}

impl UserInvitationResource {
    /// Maps a pending invitation into the unified [`UserInfo`]: `email` and
    /// `expiration_date` come from the invitation's own attributes and
    /// `is_pending` is `true`.
    fn into_pending_user_info(self) -> UserInfo {
        UserInfo {
            id: self.id,
            first_name: self.attributes.first_name,
            last_name: self.attributes.last_name,
            email: self.attributes.email,
            roles: self.attributes.roles,
            all_apps_visible: self.attributes.all_apps_visible.unwrap_or(false),
            provisioning_allowed: self.attributes.provisioning_allowed.unwrap_or(false),
            is_pending: true,
            expiration_date: self.attributes.expiration_date,
        }
    }
}

/// A JSON:API page of the `visibleApps` relationship of a `users` resource:
/// resource-identifier ("linkage") objects, each carrying only the app `id`.
#[derive(Deserialize)]
struct VisibleAppsLinkageResponse {
    #[serde(default)]
    data: Vec<Linkage>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API resource-identifier object; only the `id` is meaningful here (the
/// `type` is always `apps` for this relationship).
#[derive(Deserialize)]
struct Linkage {
    id: String,
}

// ---------------------------------------------------------------------------
// Devices (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `devices` resources.
#[derive(Deserialize)]
struct DevicesResponse {
    #[serde(default)]
    data: Vec<DeviceResource>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document of a `devices` resource (create/update
/// responses).
#[derive(Deserialize)]
struct DeviceDocument {
    data: DeviceResource,
}

#[derive(Deserialize)]
struct DeviceResource {
    id: String,
    #[serde(default)]
    attributes: DeviceAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct DeviceAttributes {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    udid: Option<String>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    device_class: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    status: Option<String>,
    /// Raw ISO8601 string passed through verbatim — the core does no date parsing.
    #[serde(default)]
    added_date: Option<String>,
}

impl DeviceResource {
    /// Maps a `devices` resource into [`DeviceInfo`], applying the non-optional
    /// fallbacks: `name` → `""` and `status` → `"ENABLED"` when the attribute is
    /// absent.
    fn into_device_info(self) -> DeviceInfo {
        DeviceInfo {
            id: self.id,
            name: self.attributes.name.unwrap_or_default(),
            udid: self.attributes.udid,
            platform: self.attributes.platform,
            device_class: self.attributes.device_class,
            model: self.attributes.model,
            status: self
                .attributes
                .status
                .unwrap_or_else(|| "ENABLED".to_string()),
            added_date: self.attributes.added_date,
        }
    }
}

// ---------------------------------------------------------------------------
// Bundle IDs (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `bundleIds` resources.
#[derive(Deserialize)]
struct BundleIdsResponse {
    #[serde(default)]
    data: Vec<BundleIdResource>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document of a `bundleIds` resource (create/update
/// responses).
#[derive(Deserialize)]
struct BundleIdDocument {
    data: BundleIdResource,
}

#[derive(Deserialize)]
struct BundleIdResource {
    id: String,
    #[serde(default)]
    attributes: BundleIdAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BundleIdAttributes {
    #[serde(default)]
    identifier: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    seed_id: Option<String>,
}

impl BundleIdResource {
    /// Maps a `bundleIds` resource into [`BundleIdInfo`], applying the empty-string
    /// fallbacks for the non-optional `identifier`/`name`/`platform` attributes.
    fn into_bundle_id_info(self) -> BundleIdInfo {
        BundleIdInfo {
            id: self.id,
            identifier: self.attributes.identifier.unwrap_or_default(),
            name: self.attributes.name.unwrap_or_default(),
            platform: self.attributes.platform.unwrap_or_default(),
            seed_id: self.attributes.seed_id,
        }
    }
}

/// A JSON:API document page of `bundleIdCapabilities` resources.
#[derive(Deserialize)]
struct BundleIdCapabilitiesResponse {
    #[serde(default)]
    data: Vec<BundleIdCapabilityResource>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document of a `bundleIdCapabilities` resource
/// (enable response).
#[derive(Deserialize)]
struct BundleIdCapabilityDocument {
    data: BundleIdCapabilityResource,
}

#[derive(Deserialize)]
struct BundleIdCapabilityResource {
    id: String,
    #[serde(default)]
    attributes: BundleIdCapabilityAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BundleIdCapabilityAttributes {
    /// Read as a plain string: App Store Connect keeps adding values
    /// (e.g. `FONT_INSTALLATION`, `CARPLAY_CHARGING`), so this is never an enum.
    #[serde(default)]
    capability_type: Option<String>,
}

impl BundleIdCapabilityResource {
    /// Maps a `bundleIdCapabilities` resource into [`BundleIdCapabilityInfo`],
    /// returning `None` when `capabilityType` is missing or empty so the caller
    /// can skip it.
    fn into_capability_info(self) -> Option<BundleIdCapabilityInfo> {
        let capability_type = self.attributes.capability_type.filter(|t| !t.is_empty())?;
        Some(BundleIdCapabilityInfo {
            id: self.id,
            capability_type,
        })
    }
}

// ---------------------------------------------------------------------------
// Certificates (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `certificates` resources.
#[derive(Deserialize)]
struct CertificatesResponse {
    #[serde(default)]
    data: Vec<CertificateResource>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document of a `certificates` resource (create and
/// single-fetch responses).
#[derive(Deserialize)]
struct CertificateDocument {
    data: CertificateResource,
}

#[derive(Deserialize)]
struct CertificateResource {
    id: String,
    #[serde(default)]
    attributes: CertificateAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CertificateAttributes {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    name: Option<String>,
    /// Read as a plain string: App Store Connect keeps adding `CertificateType`
    /// values, so this is never an enum.
    #[serde(default)]
    certificate_type: Option<String>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    serial_number: Option<String>,
    /// Raw ISO8601 string passed through verbatim — the core does no date parsing.
    #[serde(default)]
    expiration_date: Option<String>,
    /// NB: the wire key is `activated`, not `isActivated`; `rename` overrides the
    /// container-level `camelCase` rule.
    #[serde(rename = "activated", default)]
    activated: bool,
    /// Base64-encoded certificate payload. Absent on list pages, present after a
    /// create or single-resource fetch.
    #[serde(default)]
    certificate_content: Option<String>,
}

impl CertificateResource {
    /// Maps a `certificates` resource into [`CertificateInfo`], applying the
    /// empty-string fallbacks for the non-optional
    /// `display_name`/`name`/`certificate_type` attributes and mapping the wire
    /// `activated` flag onto `is_activated`.
    fn into_certificate_info(self) -> CertificateInfo {
        CertificateInfo {
            id: self.id,
            display_name: self.attributes.display_name.unwrap_or_default(),
            name: self.attributes.name.unwrap_or_default(),
            certificate_type: self.attributes.certificate_type.unwrap_or_default(),
            platform: self.attributes.platform,
            serial_number: self.attributes.serial_number,
            expiration_date: self.attributes.expiration_date,
            is_activated: self.attributes.activated,
            certificate_content: self.attributes.certificate_content,
        }
    }
}

// ---------------------------------------------------------------------------
// Provisioning profiles (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `profiles` resources, with the referenced
/// `bundleIds` carried in `included[]` so each profile's bundle identifier can
/// be resolved.
#[derive(Deserialize)]
struct ProfilesResponse {
    #[serde(default)]
    data: Vec<ProfileResource>,
    #[serde(default)]
    included: Vec<ProfileIncluded>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document of a `profiles` resource (create and
/// single-content-fetch responses).
#[derive(Deserialize)]
struct ProfileDocument {
    data: ProfileResource,
}

#[derive(Deserialize)]
struct ProfileResource {
    id: String,
    #[serde(default)]
    attributes: ProfileAttributes,
    #[serde(default)]
    relationships: ProfileRelationships,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ProfileAttributes {
    #[serde(default)]
    name: Option<String>,
    /// Read as a plain string: App Store Connect keeps adding `ProfileType`
    /// values, so this is never an enum.
    #[serde(default)]
    profile_type: Option<String>,
    #[serde(default)]
    profile_state: Option<String>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    uuid: Option<String>,
    /// Raw ISO8601 string passed through verbatim — the core does no date parsing.
    #[serde(default)]
    created_date: Option<String>,
    /// Raw ISO8601 string passed through verbatim — the core does no date parsing.
    #[serde(default)]
    expiration_date: Option<String>,
    /// Base64-encoded `.mobileprovision` payload. Absent on list pages, present
    /// after a create or single-resource content fetch.
    #[serde(default)]
    profile_content: Option<String>,
}

/// The `profiles` relationships we resolve: only the to-one `bundleId`, used to
/// look up the profile's bundle identifier in `included[]`.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ProfileRelationships {
    #[serde(default)]
    bundle_id: ToOneRelationship,
}

/// The heterogeneous `included[]` entries of a profiles document, dispatched by
/// their JSON:API `type`. Only `bundleIds` are resolved; unknown types
/// deserialize to [`ProfileIncluded::Other`] and are ignored.
#[derive(Deserialize)]
#[serde(tag = "type")]
enum ProfileIncluded {
    #[serde(rename = "bundleIds")]
    BundleIds {
        id: String,
        #[serde(default)]
        attributes: ProfileBundleIdAttributes,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ProfileBundleIdAttributes {
    #[serde(default)]
    identifier: Option<String>,
}

impl ProfileResource {
    /// Maps a `profiles` resource into [`ProvisioningProfileInfo`], applying the
    /// empty-string fallbacks for the non-optional `name`/`profile_type`/
    /// `profile_state` attributes. `bundle_id` is resolved from `included_bundle_ids`
    /// (a map of `bundleIds` id → `identifier`) via the profile's `bundleId`
    /// relationship; it is `None` when the relationship or the referenced bundle
    /// ID is absent.
    fn into_profile_info(
        self,
        included_bundle_ids: &HashMap<String, Option<String>>,
    ) -> ProvisioningProfileInfo {
        let bundle_id = self
            .relationships
            .bundle_id
            .data
            .as_ref()
            .and_then(|rel| included_bundle_ids.get(&rel.id))
            .cloned()
            .flatten();

        ProvisioningProfileInfo {
            id: self.id,
            name: self.attributes.name.unwrap_or_default(),
            profile_type: self.attributes.profile_type.unwrap_or_default(),
            profile_state: self.attributes.profile_state.unwrap_or_default(),
            platform: self.attributes.platform,
            uuid: self.attributes.uuid,
            bundle_id,
            created_date: self.attributes.created_date,
            expiration_date: self.attributes.expiration_date,
            profile_content: self.attributes.profile_content,
        }
    }
}

// ---------------------------------------------------------------------------
// Analytics reports (JSON:API)
// ---------------------------------------------------------------------------

/// A JSON:API document page of `analyticsReportRequests` resources.
#[derive(Deserialize)]
struct AnalyticsReportRequestsResponse {
    #[serde(default)]
    data: Vec<AnalyticsReportRequestResource>,
    #[serde(default)]
    links: Links,
}

/// A JSON:API single-resource document wrapping one `analyticsReportRequests`,
/// as returned by the create (POST) endpoint: `{ "data": { ... } }`.
#[derive(Deserialize)]
struct AnalyticsReportRequestDocument {
    data: AnalyticsReportRequestResource,
}

#[derive(Deserialize)]
struct AnalyticsReportRequestResource {
    id: String,
    #[serde(default)]
    attributes: AnalyticsReportRequestAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AnalyticsReportRequestAttributes {
    #[serde(default)]
    access_type: Option<String>,
    #[serde(default)]
    stopped_due_to_inactivity: Option<bool>,
}

impl AnalyticsReportRequestResource {
    fn into_request_info(self) -> AnalyticsReportRequest {
        AnalyticsReportRequest {
            id: self.id,
            access_type: self.attributes.access_type.unwrap_or_default(),
            stopped_due_to_inactivity: self
                .attributes
                .stopped_due_to_inactivity
                .unwrap_or_default(),
        }
    }
}

/// A JSON:API document page of `analyticsReports` resources.
#[derive(Deserialize)]
struct AnalyticsReportsResponse {
    #[serde(default)]
    data: Vec<AnalyticsReportResource>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize)]
struct AnalyticsReportResource {
    id: String,
    #[serde(default)]
    attributes: AnalyticsReportAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AnalyticsReportAttributes {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    category: Option<String>,
}

impl AnalyticsReportResource {
    fn into_report_info(self) -> AnalyticsReport {
        AnalyticsReport {
            id: self.id,
            name: self.attributes.name.unwrap_or_default(),
            category: self.attributes.category.unwrap_or_default(),
        }
    }
}

/// A JSON:API document page of `analyticsReportInstances` resources.
#[derive(Deserialize)]
struct AnalyticsReportInstancesResponse {
    #[serde(default)]
    data: Vec<AnalyticsReportInstanceResource>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize)]
struct AnalyticsReportInstanceResource {
    id: String,
    #[serde(default)]
    attributes: AnalyticsReportInstanceAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AnalyticsReportInstanceAttributes {
    #[serde(default)]
    granularity: Option<String>,
    #[serde(default)]
    processing_date: Option<String>,
}

impl AnalyticsReportInstanceResource {
    fn into_instance_info(self) -> AnalyticsReportInstance {
        AnalyticsReportInstance {
            id: self.id,
            granularity: self.attributes.granularity.unwrap_or_default(),
            processing_date: self.attributes.processing_date,
        }
    }
}

/// A JSON:API document page of `analyticsReportSegments` resources.
#[derive(Deserialize)]
struct AnalyticsReportSegmentsResponse {
    #[serde(default)]
    data: Vec<AnalyticsReportSegmentResource>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize)]
struct AnalyticsReportSegmentResource {
    id: String,
    #[serde(default)]
    attributes: AnalyticsReportSegmentAttributes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AnalyticsReportSegmentAttributes {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    checksum: Option<String>,
    #[serde(default)]
    size_in_bytes: Option<i64>,
}

impl AnalyticsReportSegmentResource {
    fn into_segment_info(self) -> AnalyticsReportSegment {
        AnalyticsReportSegment {
            id: self.id,
            url: self.attributes.url.unwrap_or_default(),
            checksum: self.attributes.checksum,
            size_in_bytes: self.attributes.size_in_bytes,
        }
    }
}

/// Minimal App Store Connect client: validate credentials and list apps.
/// `base_url` is injectable so tests can point it at a mock server.
///
/// Authorizes with an API key or an Apple ID web session ([`AppStoreAuth`];
/// the base URL and which resource families are reachable follow the mode,
/// see [`super::auth`]).
pub(crate) struct AppStoreClient {
    base_url: String,
    /// Authorized App Store Connect requests. A web session's client carries
    /// its cookie jar.
    http: reqwest::Client,
    /// Pre-signed URLs (screenshot upload operations, analytics segments):
    /// never a cookie jar, so a session's cookies cannot reach an asset host.
    /// The same client as `http` in API-key mode.
    presigned_http: reqwest::Client,
    auth: AppStoreAuth,
    /// Optional HTTP tracing sink. `None` by default; set via
    /// [`Self::with_debug_logger`] when the host injects a logger through
    /// `connect`. When present, [`Self::send_and_read`] logs every request as a
    /// runnable cURL and every response.
    debug_logger: Option<Arc<dyn DebugLogger>>,
}

impl AppStoreClient {
    pub(crate) fn new(auth: AppStoreAuthenticator) -> Self {
        Self::with_base_url(auth, API_KEY_BASE_URL.to_string())
    }

    pub(crate) fn with_base_url(auth: AppStoreAuthenticator, base_url: String) -> Self {
        let http = reqwest::Client::new();
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            presigned_http: http.clone(),
            http,
            auth: AppStoreAuth::ApiKey(auth),
            debug_logger: None,
        }
    }

    /// A client that authorizes with an Apple ID web session, on iris
    /// (`{app_store_connect}/iris/v1/...`) and, for provisioning, on
    /// `{developer}/services-account/v1/...`.
    pub(crate) fn with_session(session: SessionAuth) -> Self {
        let base_url = session.iris_base_url().to_string();
        Self::session_client(session, base_url)
    }

    /// [`Self::with_session`] with iris *and* `services-account` at
    /// `base_url` (tests: a mock server, so every path is the API key's).
    #[cfg(test)]
    pub(crate) fn with_session_base_url(session: SessionAuth, base_url: String) -> Self {
        let session = session.with_services_base_url(&base_url);
        Self::session_client(session, base_url)
    }

    fn session_client(session: SessionAuth, base_url: String) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            http: session.http().clone(),
            presigned_http: reqwest::Client::new(),
            auth: AppStoreAuth::WebSession(Box::new(session)),
            debug_logger: None,
        }
    }

    /// Attaches an optional HTTP tracing sink. Builder-style so existing callers
    /// that only need `new(auth)` stay unchanged; `None` is a no-op (no logging).
    /// A web session's sink gets every line through a
    /// [`SessionRedactingLogger`].
    pub(crate) fn with_debug_logger(mut self, logger: Option<Arc<dyn DebugLogger>>) -> Self {
        self.debug_logger = match logger {
            Some(logger) if self.auth.is_web_session() => {
                Some(Arc::new(SessionRedactingLogger::new(logger)))
            }
            other => other,
        };
        self
    }

    /// Whether the client authorizes with an Apple ID web session.
    pub(crate) fn is_web_session(&self) -> bool {
        self.auth.is_web_session()
    }

    /// Sends `builder`, returning the response status and body text. When a
    /// [`Self::debug_logger`] is present, logs the outgoing request as a runnable
    /// cURL (with pretty-printed JSON body) before sending and the response
    /// (status + pretty-printed JSON body) after.
    ///
    /// Every HTTP call this client makes routes through here, which delegates to
    /// the crate-wide [`crate::http_debug::send_and_read`] so logging lives in one
    /// place and the send/read boilerplate is not duplicated.
    ///
    /// # Errors
    /// [`StackError::Network`] on transport failure (sending or reading the body)
    /// — the same mapping the call sites used before this method existed.
    ///
    /// A web session also reads the response's CSRF tokens and refreshed
    /// cookies, and turns an HTTP 401 into [`StackError::SessionExpired`]
    /// (see [`SessionAuth::observe`]).
    async fn send_and_read(
        &self,
        builder: reqwest::RequestBuilder,
    ) -> Result<(reqwest::StatusCode, String), StackError> {
        match &self.auth {
            AppStoreAuth::ApiKey(_) => {
                crate::http_debug::send_and_read(builder, self.debug_logger.as_deref()).await
            }
            AppStoreAuth::WebSession(session) => {
                self.send_with_session(session, SessionHost::AppStoreConnect, builder)
                    .await
            }
        }
    }

    /// Sends a web session request to `host`: the body is inflated when the
    /// server compressed it (the Developer Portal gzips some answers unasked),
    /// then the response is shown to the session ([`SessionAuth::observe`]).
    async fn send_with_session(
        &self,
        session: &SessionAuth,
        host: SessionHost,
        builder: reqwest::RequestBuilder,
    ) -> Result<(reqwest::StatusCode, String), StackError> {
        let reply = crate::http_debug::send_decoding(
            builder,
            self.debug_logger.as_deref(),
            decode_session_body,
        )
        .await?;
        session.observe(host, reply.status, &reply.headers).await?;
        Ok((reply.status, reply.body))
    }

    /// `path` (`/v1/...`) on the provisioning host: the API's base URL with an
    /// API key (the URL every provisioning call always used), the Developer
    /// Portal's `services-account` with a web session.
    fn provisioning_url(&self, path: &str) -> String {
        match &self.auth {
            AppStoreAuth::ApiKey(_) => format!("{}{path}", self.base_url),
            AppStoreAuth::WebSession(session) => {
                format!("{}{path}", session.services_base_url())
            }
        }
    }

    /// A provisioning read of `url` (a first page or a `links.next`): a `GET`
    /// with an API key ([`Self::get_page`]), spaceship's proxied `GET` with a
    /// web session. Returns the body of a 2xx.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx, [`StackError::Network`] on
    /// transport failure; with a session also the errors of
    /// [`SessionAuth::portal_request`] and [`SessionAuth::observe`].
    async fn provisioning_get(&self, url: &str) -> Result<String, StackError> {
        match &self.auth {
            AppStoreAuth::ApiKey(_) => self.get_page(url).await,
            AppStoreAuth::WebSession(session) => {
                let request = session.portal_request(PortalCall::Get, url).await?;
                let (status, body) = self
                    .send_with_session(session, SessionHost::DeveloperPortal, request)
                    .await?;
                success_body(status, body)
            }
        }
    }

    /// A provisioning create: `POST url` with `request_body` (API key,
    /// [`Self::post_json_2xx`]) or spaceship's `proxy_post` (the body plus
    /// `data.attributes.teamId`). Returns the body of a 2xx.
    ///
    /// # Errors
    /// As [`Self::provisioning_get`].
    async fn provisioning_create(
        &self,
        url: &str,
        request_body: &serde_json::Value,
    ) -> Result<String, StackError> {
        match &self.auth {
            AppStoreAuth::ApiKey(_) => self.post_json_2xx(url, request_body).await,
            AppStoreAuth::WebSession(session) => {
                let request = session
                    .portal_request(PortalCall::Create(request_body), url)
                    .await?;
                let (status, body) = self
                    .send_with_session(session, SessionHost::DeveloperPortal, request)
                    .await?;
                success_body(status, body)
            }
        }
    }

    /// A provisioning update: `PATCH url` with `request_body`, in both modes
    /// (spaceship does not proxy `PATCH`). Any 2xx → `Ok(())`.
    ///
    /// # Errors
    /// As [`Self::provisioning_get`].
    async fn provisioning_update(
        &self,
        url: &str,
        request_body: &serde_json::Value,
    ) -> Result<(), StackError> {
        match &self.auth {
            AppStoreAuth::ApiKey(_) => {
                let token = self.auth.credential().await?;
                self.patch_no_content(url, &token, request_body).await
            }
            AppStoreAuth::WebSession(session) => {
                let request = session
                    .portal_request(PortalCall::Update(request_body), url)
                    .await?;
                let (status, body) = self
                    .send_with_session(session, SessionHost::DeveloperPortal, request)
                    .await?;
                success_body(status, body).map(drop)
            }
        }
    }

    /// A provisioning delete: `DELETE url` (API key) or spaceship's
    /// `proxy_delete`. Any 2xx → `Ok(())`.
    ///
    /// # Errors
    /// As [`Self::provisioning_get`].
    async fn provisioning_delete(&self, url: &str) -> Result<(), StackError> {
        let (status, body) = match &self.auth {
            AppStoreAuth::ApiKey(_) => {
                let token = self.auth.credential().await?;
                self.send_and_read(self.http.delete(url).authorize(&token))
                    .await?
            }
            AppStoreAuth::WebSession(session) => {
                let request = session.portal_request(PortalCall::Delete, url).await?;
                self.send_with_session(session, SessionHost::DeveloperPortal, request)
                    .await?
            }
        };
        success_body(status, body).map(drop)
    }

    /// Cheap credential check: `GET /v1/apps?limit=1`.
    ///
    /// # Errors
    /// [`StackError::Auth`] on rejection — a 403 mentioning pending agreements is
    /// surfaced with an explanatory message; otherwise the raw status/body.
    pub(crate) async fn validate(&self) -> Result<(), StackError> {
        let url = format!("{}/v1/apps?limit=1", self.base_url);
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.get(&url).authorize(&token))
            .await?;
        if status.is_success() {
            return Ok(());
        }

        Err(map_error_response(status.as_u16(), &body))
    }

    /// Lists every app visible to the account, following `links.next` pagination.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_apps(&self) -> Result<Vec<AppInfo>, StackError> {
        let mut apps = Vec::new();
        let mut next_url = Some(format!("{}/v1/apps", self.base_url));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: AppsResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("apps response: {e}")))?;
            apps.extend(page.data.into_iter().map(AppResource::into_app_info));

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(apps)
    }

    /// Lists the end-user reviews for `app_id`, newest first, attaching any
    /// developer response carried in the JSON:API `included[]` section.
    ///
    /// `GET /v1/apps/{app_id}/customerReviews?sort=-createdDate&include=response&limit=50`,
    /// following `links.next` pagination.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_customer_reviews(
        &self,
        app_id: &str,
    ) -> Result<Vec<CustomerReview>, StackError> {
        let mut reviews = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/apps/{app_id}/customerReviews?sort=-createdDate&include=response&limit=50",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: CustomerReviewsResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("customer reviews response: {e}")))?;

            // Index responses from `included[]` by id, then attach by relationship.
            let responses: HashMap<String, ReviewResponse> = page
                .included
                .into_iter()
                .map(|r| (r.id.clone(), r.into_review_response()))
                .collect();

            reviews.extend(page.data.into_iter().map(|review| {
                let response = review
                    .relationships
                    .response
                    .data
                    .as_ref()
                    .and_then(|rel| responses.get(&rel.id).cloned());
                review.into_customer_review(response)
            }));

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(reviews)
    }

    /// Fetches a SINGLE page of customer reviews for incremental (load-more)
    /// paging, returning the mapped reviews plus an opaque `next_token`.
    ///
    /// When `page_token` is `Some(url)` the URL — a prior call's `next_token`,
    /// itself the JSON:API `links.next` (absolute, already encoding sort/filter/
    /// cursor) — is fetched verbatim. Otherwise the first page is built from
    /// `app_id`, `sort` (passed through as the raw ASC value — not remapped),
    /// `limit`, and, when `filter_rating` is non-empty, a comma-joined
    /// `filter[rating]`. Unlike [`Self::fetch_customer_reviews`], `links.next` is
    /// NOT followed — its value is returned as `next_token` (`None` on the last
    /// page) for the caller to pass back.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub(crate) async fn fetch_customer_reviews_page(
        &self,
        app_id: &str,
        sort: &str,
        filter_rating: &[String],
        limit: u32,
        page_token: Option<&str>,
    ) -> Result<CustomerReviewsPage, StackError> {
        let url = match page_token {
            Some(token) => token.to_string(),
            None => {
                let mut url = format!(
                    "{}/v1/apps/{app_id}/customerReviews?sort={sort}&include=response&limit={limit}",
                    self.base_url
                );
                if !filter_rating.is_empty() {
                    url.push_str("&filter[rating]=");
                    url.push_str(&filter_rating.join(","));
                }
                url
            }
        };

        let body = self.get_page(&url).await?;
        let page: CustomerReviewsResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("customer reviews response: {e}")))?;

        // Index responses from `included[]` by id, then attach by relationship.
        let responses: HashMap<String, ReviewResponse> = page
            .included
            .into_iter()
            .map(|r| (r.id.clone(), r.into_review_response()))
            .collect();

        let reviews = page
            .data
            .into_iter()
            .map(|review| {
                let response = review
                    .relationships
                    .response
                    .data
                    .as_ref()
                    .and_then(|rel| responses.get(&rel.id).cloned());
                review.into_customer_review(response)
            })
            .collect();

        // `links.next` is the opaque token for the next page; `None` when absent.
        let next_token = page.links.next.filter(|u| !u.is_empty());
        Ok(CustomerReviewsPage {
            reviews,
            next_token,
        })
    }

    /// Lists the review submissions for `app_id`, resolving the version string and
    /// submitter from the JSON:API `included[]` section.
    ///
    /// `GET /v1/reviewSubmissions?filter[app]={app_id}&include=appStoreVersionForReview,submittedByActor&limit=50`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_review_submissions(
        &self,
        app_id: &str,
    ) -> Result<Vec<ReviewSubmission>, StackError> {
        let mut submissions = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/reviewSubmissions?filter[app]={app_id}\
             &include=appStoreVersionForReview,submittedByActor&limit=50",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: ReviewSubmissionsResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("review submissions response: {e}")))?;

            // Index the heterogeneous `included[]` by id, split per resource type.
            let mut versions: HashMap<String, Option<String>> = HashMap::new();
            let mut actors: HashMap<String, ActorAttributes> = HashMap::new();
            for resource in page.included {
                match resource {
                    IncludedResource::AppStoreVersions { id, attributes } => {
                        versions.insert(id, attributes.version_string);
                    }
                    IncludedResource::Actors { id, attributes } => {
                        actors.insert(id, attributes);
                    }
                    IncludedResource::Other => {}
                }
            }

            submissions.extend(
                page.data.into_iter().map(|submission| {
                    submission.into_review_submission(app_id, &versions, &actors)
                }),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(submissions)
    }

    /// Creates or replaces the developer response for `review_id` with `body`.
    ///
    /// Apple treats `POST /v1/customerReviewResponses` as an upsert keyed by the
    /// review relationship: posting again replaces the existing response. Success
    /// is `201 Created` (any 2xx is accepted); the returned single-resource
    /// document is mapped into a [`ReviewResponse`].
    ///
    /// `POST /v1/customerReviewResponses`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx response, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn reply_to_review(
        &self,
        review_id: &str,
        body: &str,
    ) -> Result<ReviewResponse, StackError> {
        let url = format!("{}/v1/customerReviewResponses", self.base_url);
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": {
                "type": "customerReviewResponses",
                "attributes": { "responseBody": body },
                "relationships": {
                    "review": {
                        "data": { "type": "customerReviews", "id": review_id }
                    }
                }
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.post(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: ReviewResponseDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("review response: {e}")))?;
        Ok(document.data.into_review_response())
    }

    /// Deletes the developer response identified by `response_id`.
    ///
    /// `DELETE /v1/customerReviewResponses/{response_id}` returns `204 No Content`
    /// (any 2xx is accepted) with an empty body.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx response or [`StackError::Network`] on
    /// transport failure.
    pub(crate) async fn delete_review_response(&self, response_id: &str) -> Result<(), StackError> {
        let url = format!("{}/v1/customerReviewResponses/{response_id}", self.base_url);
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.delete(&url).authorize(&token))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Lists the App Store versions for `app_id`, mapping each into an
    /// [`AppStoreVersionInfo`] with `app_id` set from the parameter.
    ///
    /// `GET /v1/apps/{app_id}/appStoreVersions?limit={limit}`. A single page is
    /// fetched — `links.next` is not followed (mirrors the host behavior, which
    /// just passes `limit`).
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_versions(
        &self,
        app_id: &str,
        limit: u32,
    ) -> Result<Vec<AppStoreVersionInfo>, StackError> {
        let url = format!(
            "{}/v1/apps/{app_id}/appStoreVersions?limit={limit}",
            self.base_url
        );
        let body = self.get_page(&url).await?;
        let page: AppStoreVersionsResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("app store versions response: {e}")))?;
        Ok(page
            .data
            .into_iter()
            .map(|v| v.into_version_info(app_id))
            .collect())
    }

    /// Creates a new App Store version for `app_id`.
    ///
    /// `POST /v1/appStoreVersions` with a JSON:API body carrying `platform`
    /// (the raw ASC value: `IOS` / `MAC_OS` / `TV_OS` / `VISION_OS`),
    /// `versionString`, a `releaseType` of `MANUAL`, and the `app` relationship.
    /// Success is any 2xx (`201 Created`); the returned single-resource document
    /// is mapped into an [`AppStoreVersionInfo`] with `app_id` from the parameter.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx response, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn create_version(
        &self,
        app_id: &str,
        platform: &str,
        version_string: &str,
    ) -> Result<AppStoreVersionInfo, StackError> {
        let url = format!("{}/v1/appStoreVersions", self.base_url);
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": {
                "type": "appStoreVersions",
                "attributes": {
                    "platform": platform,
                    "versionString": version_string,
                    "releaseType": "MANUAL"
                },
                "relationships": {
                    "app": {
                        "data": { "type": "apps", "id": app_id }
                    }
                }
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.post(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: AppStoreVersionDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("app store version response: {e}")))?;
        Ok(document.data.into_version_info(app_id))
    }

    /// Updates the App Store version identified by `id`, sending only the
    /// attributes that are `Some`.
    ///
    /// `PATCH /v1/appStoreVersions/{id}`. `earliest_release_date` maps to the
    /// `earliestReleaseDate` attribute (a raw ISO8601 string passed through
    /// verbatim — the core does no date parsing). Any 2xx → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx response or [`StackError::Network`] on
    /// transport failure.
    pub(crate) async fn update_version(
        &self,
        id: &str,
        version_string: Option<&str>,
        copyright: Option<&str>,
        release_type: Option<&str>,
        earliest_release_date: Option<&str>,
    ) -> Result<(), StackError> {
        let url = format!("{}/v1/appStoreVersions/{id}", self.base_url);
        let token = self.auth.credential().await?;

        let mut attributes = serde_json::Map::new();
        if let Some(value) = version_string {
            attributes.insert("versionString".into(), json!(value));
        }
        if let Some(value) = copyright {
            attributes.insert("copyright".into(), json!(value));
        }
        if let Some(value) = release_type {
            attributes.insert("releaseType".into(), json!(value));
        }
        if let Some(value) = earliest_release_date {
            attributes.insert("earliestReleaseDate".into(), json!(value));
        }

        let request_body = json!({
            "data": {
                "type": "appStoreVersions",
                "id": id,
                "attributes": attributes
            }
        });

        let (status, body) = self
            .send_and_read(self.http.patch(&url).authorize(&token).json(&request_body))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Deletes the App Store version identified by `id`.
    ///
    /// `DELETE /v1/appStoreVersions/{id}` returns `204 No Content` (any 2xx is
    /// accepted) with an empty body.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx response or [`StackError::Network`] on
    /// transport failure.
    pub(crate) async fn delete_version(&self, id: &str) -> Result<(), StackError> {
        let url = format!("{}/v1/appStoreVersions/{id}", self.base_url);
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.delete(&url).authorize(&token))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Submits the version `version_id` of `app_id` for App Store review.
    ///
    /// The review-submission flow attaches the version to a `reviewSubmission`
    /// and then marks it `submitted`. Creating a *new* `reviewSubmission` is what
    /// `409`s at Apple's concurrent-submission limit, and a partial failure there
    /// leaves an empty `READY_FOR_REVIEW` draft that keeps consuming a slot. To
    /// avoid piling up such drafts, this **prefers reuse**:
    ///
    /// 1. **Reuse (preferred):** look for an existing empty `READY_FOR_REVIEW`
    ///    draft for this app (and `platform`, when given) via
    ///    [`Self::find_reusable_empty_draft`]. If one exists, attach the version
    ///    and submit it via [`Self::attach_and_submit`] — no new `reviewSubmission`
    ///    is created. This both sidesteps the concurrency limit and drains a
    ///    zombie draft.
    /// 2. **Create (fallback):** if there is no reusable draft, `POST`
    ///    `/v1/reviewSubmissions` to create one (carrying `attributes.platform`
    ///    only when `platform` is `Some`), then attach + submit.
    /// 3. **Self-healing:** if the reuse path fails at *any* step (the stale draft
    ///    rejects the new item, submit errors, etc.), it is logged and the flow
    ///    falls back to creating a fresh submission — so behaviour is never worse
    ///    than the plain create-new flow. A create-new `409` at the concurrency
    ///    limit is surfaced unchanged.
    ///
    /// Every request routes through the shared pending-agreements 403 guard.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn submit_for_review(
        &self,
        app_id: &str,
        version_id: &str,
        platform: Option<&str>,
    ) -> Result<(), StackError> {
        // 1. Prefer reusing an existing empty READY_FOR_REVIEW draft: it avoids
        //    hitting the concurrent-submission limit and drains a zombie draft.
        //    Reuse is best-effort — a stale draft may reject the new item, so any
        //    failure here falls back to the create-new flow below.
        if let Some(submission_id) = self.find_reusable_empty_draft(app_id, platform).await? {
            logging::info(target::APPSTORE, || {
                format!(
                    "submit_for_review: reusing empty READY_FOR_REVIEW draft {submission_id} \
                     for app {app_id}"
                )
            });
            if let Some(logger) = &self.debug_logger {
                logger.log(format!(
                    "[RustCore] submit_for_review: reusing empty READY_FOR_REVIEW \
                     draft {submission_id} for app {app_id}"
                ));
            }
            match self.attach_and_submit(&submission_id, version_id).await {
                Ok(()) => return Ok(()),
                Err(err) => {
                    logging::warn(target::APPSTORE, || {
                        format!(
                            "submit_for_review: reuse of draft {submission_id} failed \
                             ({err}); falling back to creating a new review submission"
                        )
                    });
                    if let Some(logger) = &self.debug_logger {
                        logger.log(format!(
                            "[RustCore] submit_for_review: reuse of draft \
                             {submission_id} failed ({err}); falling back to \
                             creating a new review submission"
                        ));
                    }
                    // Fall through to create-new. Behaviour is never worse than
                    // the plain create flow.
                }
            }
        }

        // 2. Create a fresh review submission (original flow).
        logging::info(target::APPSTORE, || {
            format!("submit_for_review: creating a new review submission for app {app_id}")
        });
        if let Some(logger) = &self.debug_logger {
            logger.log(format!(
                "[RustCore] submit_for_review: creating a new review submission \
                 for app {app_id}"
            ));
        }
        let mut submission_data = serde_json::Map::new();
        submission_data.insert("type".into(), json!("reviewSubmissions"));
        if let Some(platform) = platform {
            submission_data.insert("attributes".into(), json!({ "platform": platform }));
        }
        submission_data.insert(
            "relationships".into(),
            json!({
                "app": { "data": { "type": "apps", "id": app_id } }
            }),
        );
        let create_body = json!({ "data": submission_data });

        let url = format!("{}/v1/reviewSubmissions", self.base_url);
        let response_body = self.post_json_2xx(&url, &create_body).await?;
        let document: ReviewSubmissionCreateDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("review submission response: {e}")))?;
        let submission_id = document.data.id;

        // 3. Attach the version and submit the freshly-created submission.
        self.attach_and_submit(&submission_id, version_id).await
    }

    /// Finds an existing empty `READY_FOR_REVIEW` review submission for `app_id`
    /// (and `platform`, when given) that can be reused instead of creating a new
    /// one — an "empty shell" with **zero** `reviewSubmissionItems`.
    ///
    /// `GET /v1/reviewSubmissions?filter[app]={app_id}\
    /// &filter[state]=READY_FOR_REVIEW[&filter[platform]={platform}]`, then for
    /// each candidate `GET /v1/reviewSubmissions/{id}/items` and return the first
    /// whose item list is empty. Returns `Ok(None)` when there is no empty draft
    /// (the caller then creates a new submission).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    async fn find_reusable_empty_draft(
        &self,
        app_id: &str,
        platform: Option<&str>,
    ) -> Result<Option<String>, StackError> {
        let mut url = format!(
            "{}/v1/reviewSubmissions?filter[app]={app_id}&filter[state]=READY_FOR_REVIEW",
            self.base_url
        );
        if let Some(platform) = platform {
            url.push_str(&format!("&filter[platform]={platform}"));
        }
        let body = self.get_page(&url).await?;
        let page: ReviewSubmissionsResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("review submissions response: {e}")))?;

        for submission in page.data {
            if self.submission_is_empty(&submission.id).await? {
                return Ok(Some(submission.id));
            }
        }
        Ok(None)
    }

    /// Reports whether the review submission `submission_id` has **zero**
    /// `reviewSubmissionItems` (an empty draft, reusable for a new version).
    ///
    /// `GET /v1/reviewSubmissions/{submission_id}/items` and inspect `data`. Only
    /// the first page is checked: a non-empty submission has at least one item on
    /// page one, which is all this predicate needs.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    async fn submission_is_empty(&self, submission_id: &str) -> Result<bool, StackError> {
        let url = format!(
            "{}/v1/reviewSubmissions/{submission_id}/items",
            self.base_url
        );
        let page = self.fetch_submission_items_page(&url).await?;
        Ok(page.data.is_empty())
    }

    /// Attaches the `appStoreVersion` `version_id` to the existing review
    /// submission `submission_id`, then marks the submission `submitted`.
    ///
    /// 1. `POST /v1/reviewSubmissionItems` linking `submission_id` ↔ `version_id`.
    /// 2. `PATCH /v1/reviewSubmissions/{submission_id}` with `submitted: true`.
    ///
    /// Shared by both the reuse and create-new paths of [`Self::submit_for_review`].
    /// Both requests route through the shared pending-agreements 403 guard.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    async fn attach_and_submit(
        &self,
        submission_id: &str,
        version_id: &str,
    ) -> Result<(), StackError> {
        // 1. Attach the app store version as a submission item.
        let item_url = format!("{}/v1/reviewSubmissionItems", self.base_url);
        let item_body = json!({
            "data": {
                "type": "reviewSubmissionItems",
                "relationships": {
                    "reviewSubmission": {
                        "data": { "type": "reviewSubmissions", "id": submission_id }
                    },
                    "appStoreVersion": {
                        "data": { "type": "appStoreVersions", "id": version_id }
                    }
                }
            }
        });
        self.post_json_2xx(&item_url, &item_body).await?;

        // 2. Mark the submission submitted.
        let patch_url = format!("{}/v1/reviewSubmissions/{submission_id}", self.base_url);
        let patch_body = json!({
            "data": {
                "type": "reviewSubmissions",
                "id": submission_id,
                "attributes": { "submitted": true }
            }
        });
        let token = self.auth.credential().await?;
        self.patch_no_content(&patch_url, &token, &patch_body).await
    }

    /// Cancels the active submission for `app_id`.
    ///
    /// 1. `GET /v1/reviewSubmissions?filter[state]=WAITING_FOR_REVIEW,IN_REVIEW\
    ///    &filter[app]={app_id}` and take the first `data` item. When the page is
    ///    empty this is a no-op that returns `Ok(())` (matching the host).
    /// 2. `PATCH /v1/reviewSubmissions/{id}` setting the `canceled` attribute to
    ///    `true`. Any 2xx → `Ok(())`.
    ///
    /// Both requests route through the shared pending-agreements 403 guard.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn cancel_review(&self, app_id: &str) -> Result<(), StackError> {
        let url = format!(
            "{}/v1/reviewSubmissions?filter[state]=WAITING_FOR_REVIEW,IN_REVIEW\
             &filter[app]={app_id}",
            self.base_url
        );
        self.cancel_first_submission(&url).await
    }

    /// Manually releases the approved version identified by `version_id`.
    ///
    /// `POST /v1/appStoreVersionReleaseRequests` with a JSON:API body carrying
    /// the `appStoreVersion` to-one relationship. Any 2xx → `Ok(())`. The call
    /// routes through the shared pending-agreements 403 guard.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn release_version(&self, version_id: &str) -> Result<(), StackError> {
        let url = format!("{}/v1/appStoreVersionReleaseRequests", self.base_url);
        let request_body = json!({
            "data": {
                "type": "appStoreVersionReleaseRequests",
                "relationships": {
                    "appStoreVersion": {
                        "data": { "type": "appStoreVersions", "id": version_id }
                    }
                }
            }
        });
        self.post_json_2xx(&url, &request_body).await.map(|_| ())
    }

    /// Cancels the active submissions for `app_id`, removing a not-yet-approved
    /// submission from review and returning the version to
    /// `PREPARE_FOR_SUBMISSION`.
    ///
    /// 1. `GET /v1/reviewSubmissions?filter[app]={app_id}\
    ///    &filter[state]=READY_FOR_REVIEW,WAITING_FOR_REVIEW,IN_REVIEW,\
    ///    UNRESOLVED_ISSUES` — only *active*/cancellable submissions are
    ///    fetched, so finished/historical submissions are never targeted. An
    ///    empty page is a no-op that returns `Ok(())` (matching the host).
    /// 2. **Every** submission in the page is processed (production has been
    ///    observed with several stale `READY_FOR_REVIEW` submissions; clearing
    ///    all of them is what reliably unsticks the version). The action
    ///    branches on each submission's `state`:
    ///    - `WAITING_FOR_REVIEW` / `IN_REVIEW` / `UNRESOLVED_ISSUES` → the
    ///      submission has already been sent to review, so it is canceled via
    ///      `PATCH /v1/reviewSubmissions/{id}` with `canceled: true` (the
    ///      documented "Cancel Submission" action).
    ///    - `READY_FOR_REVIEW` → the submission was created but not yet
    ///      submitted. The `reviewSubmissions` resource does **not** allow
    ///      `DELETE` (Apple returns `403 FORBIDDEN_ERROR`) and does **not**
    ///      accept `canceled: true` in this state (Apple returns
    ///      `409 STATE_ERROR.ENTITY_STATE_INVALID`). Instead its items are
    ///      removed and the outcome **verified** via
    ///      [`Self::discard_ready_for_review_submission`]. Emptying a draft that
    ///      HAS items returns the `appStoreVersion` to `PREPARE_FOR_SUBMISSION`.
    ///      An EMPTY draft has no items to remove and cannot be cleared through
    ///      the API; such a draft does not abort the loop (later submissions may
    ///      still be clearable) but is remembered and surfaced as a
    ///      [`StackError::SubmissionNotRemovable`] after the loop.
    ///    - any other state (or a missing `state`) → skipped, with no mutating
    ///      call. We never blindly PATCH an unknown state: a non-cancellable
    ///      submission would otherwise return `409 STATE_ERROR.ENTITY_STATE_INVALID`.
    ///
    /// All requests route through the shared pending-agreements 403 guard.
    ///
    /// # Errors
    /// [`StackError::SubmissionNotRemovable`] when an empty `READY_FOR_REVIEW`
    /// draft cannot be removed, [`StackError::PendingAgreements`] on a
    /// pending-agreements 403, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub(crate) async fn cancel_submission(&self, app_id: &str) -> Result<(), StackError> {
        let url = format!(
            "{}/v1/reviewSubmissions?filter[app]={app_id}\
             &filter[state]=READY_FOR_REVIEW,WAITING_FOR_REVIEW,IN_REVIEW,UNRESOLVED_ISSUES",
            self.base_url
        );
        let body = self.get_page(&url).await?;
        let page: ReviewSubmissionsResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("review submissions response: {e}")))?;

        // Process every active submission, not just the first: production has
        // been seen with several stale READY_FOR_REVIEW submissions, and the
        // version only unsticks once they are all cleared. An empty page leaves
        // the loop untouched and returns Ok(()) (host no-op behavior).
        //
        // A READY_FOR_REVIEW draft that turns out to be empty cannot be removed
        // via the public API. We do NOT let that abort the loop (later
        // submissions may still be clearable); instead we remember it and, if
        // nothing else failed harder, surface the honest error after the loop.
        let mut not_removable: Option<StackError> = None;
        for submission in page.data {
            match submission.attributes.state.as_deref() {
                // Already sent to review: cancel the in-flight submission.
                Some("WAITING_FOR_REVIEW") | Some("IN_REVIEW") | Some("UNRESOLVED_ISSUES") => {
                    let patch_url =
                        format!("{}/v1/reviewSubmissions/{}", self.base_url, submission.id);
                    let patch_body = json!({
                        "data": {
                            "type": "reviewSubmissions",
                            "id": submission.id,
                            "attributes": { "canceled": true }
                        }
                    });
                    let token = self.auth.credential().await?;
                    self.patch_no_content(&patch_url, &token, &patch_body)
                        .await?;
                }
                // Created but not yet submitted: `reviewSubmissions` forbids
                // DELETE and rejects `canceled: true` here, so drop the
                // submission's items instead — emptying it returns the version
                // to PREPARE_FOR_SUBMISSION. The helper verifies the result and
                // reports an empty (unremovable) draft honestly instead of
                // silently succeeding.
                Some("READY_FOR_REVIEW") => {
                    match self
                        .discard_ready_for_review_submission(&submission.id)
                        .await
                    {
                        Ok(()) => {}
                        Err(err @ StackError::SubmissionNotRemovable { .. }) => {
                            // Keep clearing the rest; remember the first such draft.
                            not_removable.get_or_insert(err);
                        }
                        Err(other) => return Err(other),
                    }
                }
                // Unknown / non-cancellable state: never blindly PATCH (would 409).
                _ => {}
            }
        }
        match not_removable {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Resubmits a single draft review submission identified by `submission_id`.
    ///
    /// `PATCH /v1/reviewSubmissions/{submission_id}` setting the `submitted`
    /// attribute to `true` (the documented "Submit Submission" action). Any 2xx
    /// → `Ok(())`. The call routes through the shared pending-agreements 403
    /// guard via [`Self::patch_no_content`] (the same helper used by
    /// [`Self::cancel_submission`]/[`Self::cancel_review`]).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn submit_review_submission(
        &self,
        submission_id: &str,
    ) -> Result<(), StackError> {
        let patch_url = format!("{}/v1/reviewSubmissions/{submission_id}", self.base_url);
        let patch_body = json!({
            "data": {
                "type": "reviewSubmissions",
                "id": submission_id,
                "attributes": { "submitted": true }
            }
        });
        let token = self.auth.credential().await?;
        self.patch_no_content(&patch_url, &token, &patch_body).await
    }

    /// Discards a single review submission identified by `submission_id`,
    /// branching on its current `state` so an invalid mutation is never issued
    /// (Apple returns `409 STATE_ERROR.*` for the wrong action per state).
    ///
    /// 1. `GET /v1/reviewSubmissions/{submission_id}` reads `data.attributes.state`.
    ///    A `404` (submission already gone) is a no-op that returns `Ok(())`.
    /// 2. Branch on the resolved `state` (mirroring [`Self::cancel_submission`]):
    ///    - `WAITING_FOR_REVIEW` / `IN_REVIEW` / `UNRESOLVED_ISSUES` → already
    ///      sent to review, so it is canceled via
    ///      `PATCH /v1/reviewSubmissions/{id}` with `canceled: true`.
    ///    - `READY_FOR_REVIEW` → created but not yet submitted. The
    ///      `reviewSubmissions` resource forbids `DELETE` and rejects
    ///      `canceled: true` in this state, so its items are removed via
    ///      [`Self::discard_ready_for_review_submission`], which then
    ///      **verifies** the outcome: if the draft is gone (or transitioned) the
    ///      discard succeeded; if it was empty and still lingers in
    ///      `READY_FOR_REVIEW`, there is no API path to clear it and a
    ///      [`StackError::SubmissionNotRemovable`] is returned instead of a false
    ///      success.
    ///    - any other state (e.g. `COMPLETE`, `CANCELING`, `COMPLETING`, or a
    ///      missing `state`) → skipped with no mutating call (a blind PATCH would
    ///      `409`).
    ///
    /// All requests route through the shared pending-agreements 403 guard.
    ///
    /// # Errors
    /// [`StackError::SubmissionNotRemovable`] when an empty `READY_FOR_REVIEW`
    /// draft cannot be removed, [`StackError::PendingAgreements`] on a
    /// pending-agreements 403, [`StackError::Http`] on any other non-2xx response
    /// (other than the GET's 404, which is absent), [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn discard_review_submission(
        &self,
        submission_id: &str,
    ) -> Result<(), StackError> {
        let get_url = format!("{}/v1/reviewSubmissions/{submission_id}", self.base_url);
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.get(&get_url).authorize(&token))
            .await?;
        // Submission already gone → ASC returns 404; treat as a no-op.
        if status.as_u16() == 404 {
            return Ok(());
        }
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: body,
            });
        }

        let document: ReviewSubmissionDocument = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("review submission response: {e}")))?;
        match document.data.attributes.state.as_deref() {
            // Already sent to review: cancel the in-flight submission.
            Some("WAITING_FOR_REVIEW") | Some("IN_REVIEW") | Some("UNRESOLVED_ISSUES") => {
                let patch_url = format!("{}/v1/reviewSubmissions/{submission_id}", self.base_url);
                let patch_body = json!({
                    "data": {
                        "type": "reviewSubmissions",
                        "id": submission_id,
                        "attributes": { "canceled": true }
                    }
                });
                let token = self.auth.credential().await?;
                self.patch_no_content(&patch_url, &token, &patch_body)
                    .await?;
            }
            // Created but not yet submitted: `reviewSubmissions` forbids DELETE
            // and rejects `canceled: true` here, so drop the submission's items
            // instead — emptying it returns the version to PREPARE_FOR_SUBMISSION.
            // The helper verifies the result: an empty draft that cannot be
            // removed surfaces `SubmissionNotRemovable` instead of a false success.
            Some("READY_FOR_REVIEW") => {
                self.discard_ready_for_review_submission(submission_id)
                    .await?;
            }
            // Unknown / non-cancellable state: never blindly PATCH (would 409).
            _ => {}
        }
        Ok(())
    }

    /// Rejects an already-approved version that is awaiting developer release.
    ///
    /// Unlike [`Self::cancel_submission`] (which removes a *not-yet-approved*
    /// submission from review), this handles a version in
    /// `PENDING_DEVELOPER_RELEASE`: the developer rejecting an approved build.
    /// It uses the legacy version-scoped submission mechanism, which avoids the
    /// ambiguity of historical `COMPLETE` `reviewSubmissions`.
    ///
    /// 1. `GET /v1/appStoreVersions/{version_id}/appStoreVersionSubmission`
    ///    resolves the singular `appStoreVersionSubmission` relationship into a
    ///    single-resource document. When the document's `data` is `null`/absent,
    ///    or the relationship endpoint answers `404`, there is nothing to reject
    ///    and this is a no-op that returns `Ok(())` (mirroring the absent pattern
    ///    used by [`Self::fetch_phased_release`]).
    /// 2. `DELETE /v1/appStoreVersionSubmissions/{submission_id}` rejects the
    ///    version. Any 2xx (Apple returns `204 No Content`) → `Ok(())`.
    ///
    /// Both requests route through the shared pending-agreements 403 guard.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response (other than the GET's
    /// 404, which is absent), [`StackError::Decode`] on malformed JSON, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn reject_version(&self, version_id: &str) -> Result<(), StackError> {
        let get_url = format!(
            "{}/v1/appStoreVersions/{version_id}/appStoreVersionSubmission",
            self.base_url
        );
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.get(&get_url).authorize(&token))
            .await?;
        // No version submission on the version → ASC returns 404; treat as absent.
        if status.as_u16() == 404 {
            return Ok(());
        }
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: body,
            });
        }

        let document: AppStoreVersionSubmissionDocument = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("version submission response: {e}")))?;
        // A null/absent `data` means there is no submission to reject → no-op.
        let Some(submission) = document.data else {
            return Ok(());
        };

        let delete_url = format!(
            "{}/v1/appStoreVersionSubmissions/{}",
            self.base_url, submission.id
        );
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.delete(&delete_url).authorize(&token))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Reads the current `state` of the review submission `submission_id`.
    ///
    /// `GET /v1/reviewSubmissions/{submission_id}`. A `404` (submission gone) maps
    /// to `Ok(None)`; a 2xx maps to `Ok(Some(state))` where `state` is
    /// `data.attributes.state` (itself possibly `None` when absent in the payload).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    async fn get_review_submission_state(
        &self,
        submission_id: &str,
    ) -> Result<Option<Option<String>>, StackError> {
        let get_url = format!("{}/v1/reviewSubmissions/{submission_id}", self.base_url);
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.get(&get_url).authorize(&token))
            .await?;
        // Submission already gone → ASC returns 404; report as absent.
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: body,
            });
        }
        let document: ReviewSubmissionDocument = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("review submission response: {e}")))?;
        Ok(Some(document.data.attributes.state))
    }

    /// Discards a `READY_FOR_REVIEW` submission *honestly*, verifying the result
    /// instead of assuming success.
    ///
    /// 1. Removes the submission's items via [`Self::delete_submission_items`].
    ///    For a draft that HAS items this is the meaningful action: it returns the
    ///    referenced `appStoreVersion` to `PREPARE_FOR_SUBMISSION`. For an EMPTY
    ///    draft the loop deletes nothing.
    /// 2. Re-`GET`s the submission via [`Self::get_review_submission_state`]:
    ///    - gone (`404`) → the draft was removed → `Ok(())`.
    ///    - still present in `READY_FOR_REVIEW` → the draft was empty and the
    ///      public ASC API has no way to clear it, so this returns
    ///      [`StackError::SubmissionNotRemovable`] rather than lying with `Ok(())`.
    ///    - present in any other state → the item removal transitioned it (or a
    ///      concurrent actor moved it); treat as done → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::SubmissionNotRemovable`] when an empty draft survives,
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    async fn discard_ready_for_review_submission(
        &self,
        submission_id: &str,
    ) -> Result<(), StackError> {
        // 1. Remove items if any. For a draft WITH items this frees the version;
        //    for an EMPTY draft it is a no-op (nothing to delete).
        self.delete_submission_items(submission_id).await?;

        // 2. Verify: an empty draft cannot be removed via the public API, so a
        //    still-present READY_FOR_REVIEW submission means the discard failed.
        match self.get_review_submission_state(submission_id).await? {
            // Gone: the draft was removed (had items, now emptied+released, or the
            // API cleared it). This is the success path.
            None => Ok(()),
            // Still an un-submitted draft after removing items → it was empty and
            // there is no API path to clear it. Report honestly.
            Some(Some(state)) if state == "READY_FOR_REVIEW" => {
                logging::warn(target::APPSTORE, || {
                    format!(
                        "review submission {submission_id} still READY_FOR_REVIEW after item \
                         removal (empty draft, not removable via the ASC API)"
                    )
                });
                if let Some(logger) = &self.debug_logger {
                    logger.log(format!(
                        "[RustCore] review submission {submission_id} still \
                         READY_FOR_REVIEW after item removal (empty draft, not \
                         removable via the ASC API)"
                    ));
                }
                Err(StackError::submission_not_removable(
                    EMPTY_DRAFT_NOT_REMOVABLE_MESSAGE,
                ))
            }
            // Transitioned to some other state (or state absent): removing items
            // moved it out of READY_FOR_REVIEW, so the discard did take effect.
            Some(_) => Ok(()),
        }
    }

    /// Removes every `reviewSubmissionItem` belonging to the submission `id`,
    /// following `links.next` pagination across pages.
    ///
    /// `GET /v1/reviewSubmissions/{id}/items?include=appStoreVersion` lists the
    /// items (normally one), then each is removed via
    /// `DELETE /v1/reviewSubmissionItems/{itemId}`. Emptying a not-yet-submitted
    /// submission of its items returns the version to `PREPARE_FOR_SUBMISSION`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    async fn delete_submission_items(&self, id: &str) -> Result<(), StackError> {
        let mut next_url = Some(format!(
            "{}/v1/reviewSubmissions/{id}/items?include=appStoreVersion",
            self.base_url
        ));
        while let Some(url) = next_url {
            let page = self.fetch_submission_items_page(&url).await?;
            for item in page.data {
                self.delete_review_submission_item(&item.id).await?;
            }
            next_url = page.links.next;
        }
        Ok(())
    }

    /// Fetches and parses one page of a submission's `reviewSubmissionItems`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    async fn fetch_submission_items_page(
        &self,
        url: &str,
    ) -> Result<ReviewSubmissionItemsResponse, StackError> {
        let body = self.get_page(url).await?;
        serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("review submission items response: {e}")))
    }

    /// Deletes the review submission item identified by `item_id`.
    ///
    /// `DELETE /v1/reviewSubmissionItems/{item_id}`. Any 2xx (Apple returns
    /// `204 No Content`) → `Ok(())`. Failures route through the shared
    /// pending-agreements 403 guard.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    async fn delete_review_submission_item(&self, item_id: &str) -> Result<(), StackError> {
        let url = format!("{}/v1/reviewSubmissionItems/{item_id}", self.base_url);
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.delete(&url).authorize(&token))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Fetches the phased (staged) release for `version_id`.
    ///
    /// `GET /v1/appStoreVersions/{version_id}/appStoreVersionPhasedRelease`
    /// resolves the singular to-one relationship into a single-resource
    /// document. The document's `data` may be `null`/absent when no phased
    /// release exists → `Ok(None)`. A `404` likewise resolves to `Ok(None)`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response (other than 404),
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub(crate) async fn fetch_phased_release(
        &self,
        version_id: &str,
    ) -> Result<Option<PhasedReleaseInfo>, StackError> {
        let url = format!(
            "{}/v1/appStoreVersions/{version_id}/appStoreVersionPhasedRelease",
            self.base_url
        );
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.get(&url).authorize(&token))
            .await?;
        // No phased release on the version → ASC returns 404; treat as absent.
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: body,
            });
        }

        let document: PhasedReleaseDocument = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("phased release response: {e}")))?;
        Ok(document
            .data
            .map(PhasedReleaseResource::into_phased_release_info))
    }

    /// Creates a phased (staged) release for `version_id` with the initial
    /// `state`.
    ///
    /// `POST /v1/appStoreVersionPhasedReleases` with a JSON:API body carrying
    /// the `phasedReleaseState` attribute and the `appStoreVersion` to-one
    /// relationship. `state` is the raw ASC `phasedReleaseState` value
    /// (`INACTIVE` / `ACTIVE` / `PAUSED` / `COMPLETE`). The created resource
    /// (201) is mapped into a [`PhasedReleaseInfo`]. The call routes through the
    /// shared pending-agreements 403 guard.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn create_phased_release(
        &self,
        version_id: &str,
        state: &str,
    ) -> Result<PhasedReleaseInfo, StackError> {
        let url = format!("{}/v1/appStoreVersionPhasedReleases", self.base_url);
        let request_body = json!({
            "data": {
                "type": "appStoreVersionPhasedReleases",
                "attributes": { "phasedReleaseState": state },
                "relationships": {
                    "appStoreVersion": {
                        "data": { "type": "appStoreVersions", "id": version_id }
                    }
                }
            }
        });
        let body = self.post_json_2xx(&url, &request_body).await?;
        let document: PhasedReleaseDocument = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("phased release response: {e}")))?;
        document
            .data
            .map(PhasedReleaseResource::into_phased_release_info)
            .ok_or_else(|| StackError::decode("phased release response: missing data"))
    }

    /// Deletes the phased release identified by `id`.
    ///
    /// `DELETE /v1/appStoreVersionPhasedReleases/{id}`. Any 2xx → `Ok(())`. The
    /// call routes through the shared pending-agreements 403 guard.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn delete_phased_release(&self, id: &str) -> Result<(), StackError> {
        let url = format!("{}/v1/appStoreVersionPhasedReleases/{id}", self.base_url);
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.delete(&url).authorize(&token))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Updates the `state` of the phased release identified by `id`.
    ///
    /// `PATCH /v1/appStoreVersionPhasedReleases/{id}` with a JSON:API body
    /// setting the `phasedReleaseState` attribute. `state` is the raw ASC value
    /// (`INACTIVE` / `ACTIVE` / `PAUSED` / `COMPLETE`). The updated resource
    /// (200) is mapped into a [`PhasedReleaseInfo`]. Failures route through the
    /// shared pending-agreements 403 guard.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn update_phased_release_state(
        &self,
        id: &str,
        state: &str,
    ) -> Result<PhasedReleaseInfo, StackError> {
        let url = format!("{}/v1/appStoreVersionPhasedReleases/{id}", self.base_url);
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": {
                "type": "appStoreVersionPhasedReleases",
                "id": id,
                "attributes": { "phasedReleaseState": state }
            }
        });

        let (status, body) = self
            .send_and_read(self.http.patch(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: body,
            });
        }

        let document: PhasedReleaseDocument = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("phased release response: {e}")))?;
        document
            .data
            .map(PhasedReleaseResource::into_phased_release_info)
            .ok_or_else(|| StackError::decode("phased release response: missing data"))
    }

    /// Shared GET-then-conditional-PATCH used by both [`Self::cancel_review`] and
    /// [`Self::cancel_submission`]: fetches the submissions page at `get_url`, and
    /// if a first item exists, PATCHes it with `canceled: true`. An empty page is
    /// a no-op (`Ok(())`).
    async fn cancel_first_submission(&self, get_url: &str) -> Result<(), StackError> {
        let body = self.get_page(get_url).await?;
        let page: ReviewSubmissionsResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("review submissions response: {e}")))?;

        let Some(submission) = page.data.into_iter().next() else {
            // No active submission to cancel — matches the host's no-op behavior.
            return Ok(());
        };

        let patch_url = format!("{}/v1/reviewSubmissions/{}", self.base_url, submission.id);
        let patch_body = json!({
            "data": {
                "type": "reviewSubmissions",
                "id": submission.id,
                "attributes": { "canceled": true }
            }
        });
        let token = self.auth.credential().await?;
        self.patch_no_content(&patch_url, &token, &patch_body).await
    }

    /// Authenticated `POST` of a JSON:API body, returning the raw response body on
    /// any 2xx or mapping the failure through the shared pending-agreements 403
    /// guard (then [`StackError::Http`]); transport → [`StackError::Network`].
    async fn post_json_2xx(
        &self,
        url: &str,
        request_body: &serde_json::Value,
    ) -> Result<String, StackError> {
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.post(url).authorize(&token).json(request_body))
            .await?;
        if status.is_success() {
            return Ok(body);
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Lists the newest `limit` builds for `app_id` (by upload date, newest
    /// first), mapping each into an enriched [`BuildInfo`] with `app_id` set from
    /// the parameter. `limit` is the total returned, not the page size.
    ///
    /// `GET /v1/builds?filter[app]={app_id}&sort=-uploadedDate\
    /// &limit={min(limit, 200)}\
    /// &include=preReleaseVersion,buildBetaDetail,betaAppReviewSubmission`,
    /// following `links.next` only until `limit` builds are read (the result is
    /// truncated to `limit`). `limit` `0` returns an empty list without a
    /// request. The `include` resolves the marketing version / platform / build
    /// states / review state / icon enrichment from each page's `included[]`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_builds(
        &self,
        app_id: &str,
        limit: u32,
    ) -> Result<Vec<BuildInfo>, StackError> {
        let wanted = usize::try_from(limit).unwrap_or(usize::MAX);
        let page_size = limit.min(MAX_BUILDS_PAGE_SIZE);
        let mut builds = Vec::new();
        let mut next_url = (wanted > 0).then(|| {
            format!(
                "{}/v1/builds?filter[app]={app_id}&sort=-uploadedDate&limit={page_size}\
                 &include=preReleaseVersion,buildBetaDetail,betaAppReviewSubmission",
                self.base_url
            )
        });

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: BuildsResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("builds response: {e}")))?;
            let index = IncludedIndex::from_included(page.included);
            builds.extend(page.data.iter().map(|b| build_info_from(b, app_id, &index)));

            // `links.next` is an absolute URL; follow it verbatim until absent
            // or until enough builds are read.
            next_url = page
                .links
                .next
                .filter(|u| !u.is_empty() && builds.len() < wanted);
        }

        builds.truncate(wanted);
        Ok(builds)
    }

    /// Fetches a SINGLE page of builds for incremental (load-more) paging,
    /// returning the enriched builds plus an opaque `next_token`.
    ///
    /// When `page_token` is `Some(url)` the URL — a prior call's `next_token`,
    /// itself the JSON:API `links.next` (absolute, already encoding sort / filter /
    /// cursor / include) — is fetched verbatim. Otherwise the first page is built
    /// from `app_id`, the newest-first sort, `limit`, the enrichment `include`,
    /// and, when present, `filter[preReleaseVersion.platform]` (`platform`) and a
    /// comma-joined `filter[processingState]` (`processing_states`). Unlike
    /// [`Self::fetch_builds`], `links.next` is NOT followed — its value is returned
    /// as `next_token` (`None` on the last page) for the caller to pass back.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub(crate) async fn fetch_builds_page(
        &self,
        app_id: &str,
        platform: Option<&str>,
        processing_states: &[String],
        limit: u32,
        page_token: Option<&str>,
    ) -> Result<BuildsPage, StackError> {
        let url = match page_token {
            Some(token) => token.to_string(),
            None => {
                let mut url = format!(
                    "{}/v1/builds?filter[app]={app_id}&sort=-uploadedDate&limit={limit}\
                     &include=preReleaseVersion,buildBetaDetail,betaAppReviewSubmission",
                    self.base_url
                );
                if let Some(platform) = platform {
                    url.push_str("&filter[preReleaseVersion.platform]=");
                    url.push_str(platform);
                }
                if !processing_states.is_empty() {
                    url.push_str("&filter[processingState]=");
                    url.push_str(&processing_states.join(","));
                }
                url
            }
        };

        let body = self.get_page(&url).await?;
        let page: BuildsResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("builds response: {e}")))?;
        let index = IncludedIndex::from_included(page.included);
        let builds = page
            .data
            .iter()
            .map(|b| build_info_from(b, app_id, &index))
            .collect();

        // `links.next` is the opaque token for the next page; `None` when absent.
        let next_token = page.links.next.filter(|u| !u.is_empty());
        Ok(BuildsPage { builds, next_token })
    }

    /// Lists the builds belonging to the beta group `group_id`, newest first,
    /// mapping each into an enriched [`BuildInfo`]. The owning app id is not known
    /// from this call site, so `BuildInfo::app_id` is left empty.
    ///
    /// `GET /v1/builds?filter[betaGroups]={group_id}&sort=-uploadedDate&limit={limit}\
    /// &include=preReleaseVersion,buildBetaDetail,betaAppReviewSubmission`,
    /// following `links.next` pagination until exhausted.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_builds_for_group(
        &self,
        group_id: &str,
        limit: u32,
    ) -> Result<Vec<BuildInfo>, StackError> {
        let mut builds = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/builds?filter[betaGroups]={group_id}&sort=-uploadedDate&limit={limit}\
             &include=preReleaseVersion,buildBetaDetail,betaAppReviewSubmission",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: BuildsResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("builds response: {e}")))?;
            let index = IncludedIndex::from_included(page.included);
            builds.extend(page.data.iter().map(|b| build_info_from(b, "", &index)));

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(builds)
    }

    /// Fetches the full detail of the build `build_id`: the enriched build plus
    /// its associated beta groups and "What to Test" localizations resolved from
    /// the single-resource document's `included[]`. The owning app id is not known
    /// from this call site, so `BuildInfo::app_id` is left empty.
    ///
    /// `GET /v1/builds/{build_id}?include=preReleaseVersion,buildBetaDetail,\
    /// betaAppReviewSubmission,betaGroups,betaBuildLocalizations\
    /// &limit[betaBuildLocalizations]=50&limit[betaGroups]=50`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_build_detail(
        &self,
        build_id: &str,
    ) -> Result<BuildDetailInfo, StackError> {
        let url = format!(
            "{}/v1/builds/{build_id}?include=preReleaseVersion,buildBetaDetail,\
             betaAppReviewSubmission,betaGroups,betaBuildLocalizations\
             &limit[betaBuildLocalizations]=50&limit[betaGroups]=50",
            self.base_url
        );
        let body = self.get_page(&url).await?;
        let document: BuildDocument = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("build detail response: {e}")))?;

        let resource = document
            .data
            .ok_or_else(|| StackError::decode("build detail response: missing data".to_string()))?;
        let index = IncludedIndex::from_included(document.included);

        let build = build_info_from(&resource, "", &index);

        let beta_groups = resource
            .relationships
            .beta_groups
            .data
            .iter()
            .filter_map(|rel| index.beta_groups.get(&rel.id))
            .map(|group| group.to_beta_group_info(""))
            .collect();

        let localizations = resource
            .relationships
            .beta_build_localizations
            .data
            .iter()
            .filter_map(|rel| index.beta_build_localizations.get(&rel.id))
            .map(BetaBuildLocalizationResource::to_beta_build_localization_info)
            .collect();

        Ok(BuildDetailInfo {
            build,
            beta_groups,
            localizations,
        })
    }

    /// Fetches the build currently attached to the App Store version
    /// `version_id`, via its singular `build` to-one relationship document. The
    /// build carries no enrichment (no `include`), and the owning app id is not
    /// known from this call site, so `BuildInfo::app_id` is left empty.
    ///
    /// `GET /v1/appStoreVersions/{version_id}/build`. The document's `data` may be
    /// `null`/absent when no build is attached → `Ok(None)`. A `404` likewise
    /// resolves to `Ok(None)`.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page other than 404, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_current_build(
        &self,
        version_id: &str,
    ) -> Result<Option<BuildInfo>, StackError> {
        let url = format!("{}/v1/appStoreVersions/{version_id}/build", self.base_url);
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.get(&url).authorize(&token))
            .await?;
        // No build attached to the version → ASC returns 404; treat as absent.
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: body,
            });
        }

        let document: BuildDocument = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("current build response: {e}")))?;
        let index = IncludedIndex::default();
        Ok(document
            .data
            .map(|resource| build_info_from(&resource, "", &index)))
    }

    /// Marks the build identified by `build_id` as expired.
    ///
    /// `PATCH /v1/builds/{build_id}` with a JSON:API body setting the `expired`
    /// attribute to `true` (the ASC attribute key is `expired`, not `isExpired`).
    /// Any 2xx → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn expire_build(&self, build_id: &str) -> Result<(), StackError> {
        let url = format!("{}/v1/builds/{build_id}", self.base_url);
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": {
                "type": "builds",
                "id": build_id,
                "attributes": { "expired": true }
            }
        });

        let (status, body) = self
            .send_and_read(self.http.patch(&url).authorize(&token).json(&request_body))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Attaches the build `build_id` to the App Store version `version_id`.
    ///
    /// `PATCH /v1/appStoreVersions/{version_id}/relationships/build` with a
    /// JSON:API to-one linkage body `{ "data": { "type": "builds", "id": ... } }`
    /// (a single relationship object, not an array). Any 2xx → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn attach_build(
        &self,
        version_id: &str,
        build_id: &str,
    ) -> Result<(), StackError> {
        let url = format!(
            "{}/v1/appStoreVersions/{version_id}/relationships/build",
            self.base_url
        );
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": { "type": "builds", "id": build_id }
        });

        let (status, body) = self
            .send_and_read(self.http.patch(&url).authorize(&token).json(&request_body))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Submits the build `build_id` for beta (TestFlight) review.
    ///
    /// `POST /v1/betaAppReviewSubmissions` with a JSON:API body carrying the
    /// `build` to-one relationship. Any 2xx (`201 Created`) → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn submit_build_for_beta_review(
        &self,
        build_id: &str,
    ) -> Result<(), StackError> {
        let url = format!("{}/v1/betaAppReviewSubmissions", self.base_url);
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": {
                "type": "betaAppReviewSubmissions",
                "relationships": {
                    "build": {
                        "data": { "type": "builds", "id": build_id }
                    }
                }
            }
        });

        let (status, body) = self
            .send_and_read(self.http.post(&url).authorize(&token).json(&request_body))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Adds the build `build_id` to each beta group in `group_ids`.
    ///
    /// `POST /v1/builds/{build_id}/relationships/betaGroups` with a JSON:API
    /// to-many linkage body `{ "data": [{ "type": "betaGroups", "id": ... }, ...] }`
    /// — one entry per group id (an empty `group_ids` sends an empty array). Any
    /// 2xx → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn add_build_to_groups(
        &self,
        build_id: &str,
        group_ids: &[String],
    ) -> Result<(), StackError> {
        let url = format!(
            "{}/v1/builds/{build_id}/relationships/betaGroups",
            self.base_url
        );
        let token = self.auth.credential().await?;
        let data: Vec<_> = group_ids
            .iter()
            .map(|id| json!({ "type": "betaGroups", "id": id }))
            .collect();
        let request_body = json!({ "data": data });

        let (status, body) = self
            .send_and_read(self.http.post(&url).authorize(&token).json(&request_body))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Removes the build `build_id` from the beta group `group_id`.
    ///
    /// `DELETE /v1/betaGroups/{group_id}/relationships/builds` with a JSON:API
    /// to-many linkage body `{ "data": [{ "type": "builds", "id": ... }] }` (an
    /// array carrying the single build). Any 2xx (`204 No Content`) → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn remove_build_from_group(
        &self,
        build_id: &str,
        group_id: &str,
    ) -> Result<(), StackError> {
        let url = format!(
            "{}/v1/betaGroups/{group_id}/relationships/builds",
            self.base_url
        );
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": [{ "type": "builds", "id": build_id }]
        });

        let (status, body) = self
            .send_and_read(self.http.delete(&url).authorize(&token).json(&request_body))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Lists the beta groups for `app_id`, mapping each into a [`BetaGroupInfo`]
    /// with `app_id` set from the parameter.
    ///
    /// `GET /v1/betaGroups?filter[app]={app_id}&limit={limit}`, following
    /// `links.next` pagination until exhausted (`limit` is the page size).
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_beta_groups(
        &self,
        app_id: &str,
        limit: u32,
    ) -> Result<Vec<BetaGroupInfo>, StackError> {
        let mut groups = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/betaGroups?filter[app]={app_id}&limit={limit}",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: BetaGroupsResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("beta groups response: {e}")))?;
            groups.extend(
                page.data
                    .into_iter()
                    .map(|g| g.into_beta_group_info(app_id)),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(groups)
    }

    /// Lists the beta testers belonging to `group_id`, mapping each into a
    /// [`BetaTesterInfo`].
    ///
    /// `GET /v1/betaTesters?filter[betaGroups]={group_id}&limit={limit}`,
    /// following `links.next` pagination until exhausted (`limit` is the page
    /// size).
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_beta_testers(
        &self,
        group_id: &str,
        limit: u32,
    ) -> Result<Vec<BetaTesterInfo>, StackError> {
        let mut testers = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/betaTesters?filter[betaGroups]={group_id}&limit={limit}",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: BetaTestersResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("beta testers response: {e}")))?;
            testers.extend(
                page.data
                    .into_iter()
                    .map(BetaTesterResource::into_beta_tester_info),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(testers)
    }

    /// Creates a new beta group for `app_id`.
    ///
    /// `POST /v1/betaGroups` with a JSON:API body carrying the `name`,
    /// `isInternalGroup`, `hasAccessToAllBuilds`, `isPublicLinkEnabled` and a
    /// `isFeedbackEnabled` of `true`, plus the `app` relationship. Success is any
    /// 2xx (`201 Created`); the returned single-resource document is mapped into a
    /// [`BetaGroupInfo`] with `app_id` set from the parameter (same as the read
    /// path).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn create_beta_group(
        &self,
        app_id: &str,
        name: &str,
        is_internal: bool,
        public_link_enabled: bool,
        has_access_to_all_builds: bool,
    ) -> Result<BetaGroupInfo, StackError> {
        let url = format!("{}/v1/betaGroups", self.base_url);
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": {
                "type": "betaGroups",
                "attributes": {
                    "name": name,
                    "isInternalGroup": is_internal,
                    "hasAccessToAllBuilds": has_access_to_all_builds,
                    "isPublicLinkEnabled": public_link_enabled,
                    "isFeedbackEnabled": true
                },
                "relationships": {
                    "app": {
                        "data": { "type": "apps", "id": app_id }
                    }
                }
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.post(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: BetaGroupDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("beta group response: {e}")))?;
        Ok(document.data.into_beta_group_info(app_id))
    }

    /// Updates the beta group identified by `group_id`, sending only the
    /// attributes that are `Some`.
    ///
    /// `PATCH /v1/betaGroups/{group_id}`. `name` → `name`, `public_link_enabled`
    /// → `isPublicLinkEnabled`, `public_link_limit` → `publicLinkLimit`, and
    /// `feedback_enabled` → `isFeedbackEnabled`; `None` fields are omitted from
    /// the request entirely. Success is any 2xx; the returned single-resource
    /// document is mapped into a [`BetaGroupInfo`]. The PATCH response carries no
    /// `app` relationship, so `app_id` is recovered from it when present and is an
    /// empty string otherwise (see
    /// [`BetaGroupResource::into_beta_group_info_inferring_app`]).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn update_beta_group(
        &self,
        group_id: &str,
        name: Option<&str>,
        public_link_enabled: Option<bool>,
        public_link_limit: Option<i32>,
        feedback_enabled: Option<bool>,
    ) -> Result<BetaGroupInfo, StackError> {
        let url = format!("{}/v1/betaGroups/{group_id}", self.base_url);
        let token = self.auth.credential().await?;

        let mut attributes = serde_json::Map::new();
        if let Some(value) = name {
            attributes.insert("name".into(), json!(value));
        }
        if let Some(value) = public_link_enabled {
            attributes.insert("isPublicLinkEnabled".into(), json!(value));
        }
        if let Some(value) = public_link_limit {
            attributes.insert("publicLinkLimit".into(), json!(value));
        }
        if let Some(value) = feedback_enabled {
            attributes.insert("isFeedbackEnabled".into(), json!(value));
        }

        let request_body = json!({
            "data": {
                "type": "betaGroups",
                "id": group_id,
                "attributes": attributes
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.patch(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: BetaGroupDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("beta group response: {e}")))?;
        Ok(document.data.into_beta_group_info_inferring_app())
    }

    /// Deletes the beta group identified by `group_id`.
    ///
    /// `DELETE /v1/betaGroups/{group_id}` returns `204 No Content` (any 2xx is
    /// accepted) with an empty body.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn delete_beta_group(&self, group_id: &str) -> Result<(), StackError> {
        let url = format!("{}/v1/betaGroups/{group_id}", self.base_url);
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.delete(&url).authorize(&token))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Adds a beta tester to `group_id`, creating the tester from `email` (and
    /// optional name parts).
    ///
    /// `POST /v1/betaTesters` with a JSON:API body carrying the `email`, the
    /// `firstName`/`lastName` attributes (omitted when `None`), and the
    /// `betaGroups` to-many relationship. Success is any 2xx (`201 Created`); the
    /// returned single-resource document is mapped into a [`BetaTesterInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn add_beta_tester(
        &self,
        group_id: &str,
        email: &str,
        first_name: Option<&str>,
        last_name: Option<&str>,
    ) -> Result<BetaTesterInfo, StackError> {
        let url = format!("{}/v1/betaTesters", self.base_url);
        let token = self.auth.credential().await?;

        // Build attributes dynamically so absent name parts are omitted entirely,
        // mirroring how the read DTO treats optional names.
        let mut attributes = serde_json::Map::new();
        if let Some(value) = first_name {
            attributes.insert("firstName".into(), json!(value));
        }
        if let Some(value) = last_name {
            attributes.insert("lastName".into(), json!(value));
        }
        attributes.insert("email".into(), json!(email));

        let request_body = json!({
            "data": {
                "type": "betaTesters",
                "attributes": attributes,
                "relationships": {
                    "betaGroups": {
                        "data": [{ "type": "betaGroups", "id": group_id }]
                    }
                }
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.post(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: BetaTesterDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("beta tester response: {e}")))?;
        Ok(document.data.into_beta_tester_info())
    }

    /// Removes the beta tester `tester_id` from `group_id` (the tester is not
    /// deleted, only unlinked from the group).
    ///
    /// `DELETE /v1/betaGroups/{group_id}/relationships/betaTesters` with a
    /// JSON:API to-many linkage body `{ "data": [{ "type": "betaTesters", "id":
    /// ... }] }`. Returns `204 No Content` (any 2xx is accepted).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn remove_beta_tester(
        &self,
        group_id: &str,
        tester_id: &str,
    ) -> Result<(), StackError> {
        let url = format!(
            "{}/v1/betaGroups/{group_id}/relationships/betaTesters",
            self.base_url
        );
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": [{ "type": "betaTesters", "id": tester_id }]
        });

        let (status, body) = self
            .send_and_read(self.http.delete(&url).authorize(&token).json(&request_body))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Returns the number of beta testers belonging to `group_id`.
    ///
    /// `GET /v1/betaGroups/{group_id}/betaTesters?limit=1`. The full list is
    /// intentionally not fetched and `links.next` is not followed; the count is
    /// read from the JSON:API `meta.paging.total` field and defaults to `0` when
    /// that field is absent.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_tester_count(&self, group_id: &str) -> Result<u32, StackError> {
        let url = format!(
            "{}/v1/betaGroups/{group_id}/betaTesters?limit=1",
            self.base_url
        );
        // `get_page` already routes non-2xx (incl. the pending-agreements 403)
        // through `pending_agreements_error`.
        let body = self.get_page(&url).await?;
        let response: BetaTestersCountResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("beta testers count response: {e}")))?;
        Ok(response.total())
    }

    /// Resends the TestFlight invite for beta tester `tester_id` on `app_id`.
    ///
    /// `POST /v1/betaTesterInvitations` with a JSON:API body carrying the
    /// `betaTester` and `app` relationships. Any 2xx is treated as success; the
    /// response body (if any) is ignored.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn resend_invite(
        &self,
        tester_id: &str,
        app_id: &str,
    ) -> Result<(), StackError> {
        let url = format!("{}/v1/betaTesterInvitations", self.base_url);
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": {
                "type": "betaTesterInvitations",
                "relationships": {
                    "betaTester": {
                        "data": { "type": "betaTesters", "id": tester_id }
                    },
                    "app": {
                        "data": { "type": "apps", "id": app_id }
                    }
                }
            }
        });

        let (status, body) = self
            .send_and_read(self.http.post(&url).authorize(&token).json(&request_body))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Lists the beta build localizations for `build_id`, mapping each into a
    /// [`BetaBuildLocalizationInfo`].
    ///
    /// `GET /v1/betaBuildLocalizations?filter[build]={build_id}&limit={limit}`,
    /// following `links.next` pagination until exhausted (`limit` is the page
    /// size).
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_beta_build_localizations(
        &self,
        build_id: &str,
        limit: u32,
    ) -> Result<Vec<BetaBuildLocalizationInfo>, StackError> {
        let mut localizations = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/betaBuildLocalizations?filter[build]={build_id}&limit={limit}",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: BetaBuildLocalizationsResponse =
                serde_json::from_str(&body).map_err(|e| {
                    StackError::decode(format!("beta build localizations response: {e}"))
                })?;
            localizations.extend(
                page.data
                    .into_iter()
                    .map(BetaBuildLocalizationResource::into_beta_build_localization_info),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(localizations)
    }

    /// Creates a beta build localization for `build_id` in `locale`.
    ///
    /// `POST /v1/betaBuildLocalizations` with a JSON:API body carrying the
    /// `whatsNew` and `locale` attributes plus the `build` relationship. Success
    /// is any 2xx (`201 Created`); the returned single-resource document is mapped
    /// into a [`BetaBuildLocalizationInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn create_beta_build_localization(
        &self,
        build_id: &str,
        locale: &str,
        whats_new: &str,
    ) -> Result<BetaBuildLocalizationInfo, StackError> {
        let url = format!("{}/v1/betaBuildLocalizations", self.base_url);
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": {
                "type": "betaBuildLocalizations",
                "attributes": {
                    "whatsNew": whats_new,
                    "locale": locale
                },
                "relationships": {
                    "build": {
                        "data": { "type": "builds", "id": build_id }
                    }
                }
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.post(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: BetaBuildLocalizationDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("beta build localization response: {e}")))?;
        Ok(document.data.into_beta_build_localization_info())
    }

    /// Updates the beta build localization identified by `id`, replacing its
    /// `whatsNew` testing notes.
    ///
    /// `PATCH /v1/betaBuildLocalizations/{id}` with a JSON:API body carrying the
    /// `whatsNew` attribute. Success is any 2xx (`200 OK`); the returned
    /// single-resource document is mapped into a [`BetaBuildLocalizationInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn update_beta_build_localization(
        &self,
        id: &str,
        whats_new: &str,
    ) -> Result<BetaBuildLocalizationInfo, StackError> {
        let url = format!("{}/v1/betaBuildLocalizations/{id}", self.base_url);
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": {
                "type": "betaBuildLocalizations",
                "id": id,
                "attributes": {
                    "whatsNew": whats_new
                }
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.patch(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: BetaBuildLocalizationDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("beta build localization response: {e}")))?;
        Ok(document.data.into_beta_build_localization_info())
    }

    /// Lists the beta app localizations for `app_id`, mapping each into a
    /// [`BetaAppLocalizationInfo`].
    ///
    /// `GET /v1/apps/{app_id}/betaAppLocalizations?limit={limit}` — the app's
    /// relationship list endpoint (note this is under `/apps/{id}/`, not a
    /// `filter[app]` query) — following `links.next` pagination until exhausted
    /// (`limit` is the page size).
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx page, [`StackError::Decode`] on malformed
    /// JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_beta_app_localizations(
        &self,
        app_id: &str,
        limit: u32,
    ) -> Result<Vec<BetaAppLocalizationInfo>, StackError> {
        let mut localizations = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/apps/{app_id}/betaAppLocalizations?limit={limit}",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: BetaAppLocalizationsResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("beta app localizations response: {e}")))?;
            localizations.extend(
                page.data
                    .into_iter()
                    .map(BetaAppLocalizationResource::into_beta_app_localization_info),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(localizations)
    }

    /// Creates a beta app localization for `app_id` in `locale`.
    ///
    /// `POST /v1/betaAppLocalizations` with a JSON:API body that always carries
    /// the `locale` attribute and includes `feedbackEmail`/`description` only when
    /// `Some`, plus the `app` relationship. Success is any 2xx (`201 Created`); the
    /// returned single-resource document is mapped into a
    /// [`BetaAppLocalizationInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn create_beta_app_localization(
        &self,
        app_id: &str,
        locale: &str,
        feedback_email: Option<&str>,
        description: Option<&str>,
    ) -> Result<BetaAppLocalizationInfo, StackError> {
        let url = format!("{}/v1/betaAppLocalizations", self.base_url);
        let token = self.auth.credential().await?;

        let mut attributes = serde_json::Map::new();
        attributes.insert("locale".into(), json!(locale));
        if let Some(value) = feedback_email {
            attributes.insert("feedbackEmail".into(), json!(value));
        }
        if let Some(value) = description {
            attributes.insert("description".into(), json!(value));
        }

        let request_body = json!({
            "data": {
                "type": "betaAppLocalizations",
                "attributes": attributes,
                "relationships": {
                    "app": {
                        "data": { "type": "apps", "id": app_id }
                    }
                }
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.post(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: BetaAppLocalizationDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("beta app localization response: {e}")))?;
        Ok(document.data.into_beta_app_localization_info())
    }

    /// Updates the beta app localization identified by `id`, replacing only the
    /// provided `feedbackEmail` and/or `description` attributes.
    ///
    /// `PATCH /v1/betaAppLocalizations/{id}` with a JSON:API body that includes
    /// only the `Some` attributes and no relationships. Success is any 2xx
    /// (`200 OK`); the returned single-resource document is mapped into a
    /// [`BetaAppLocalizationInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn update_beta_app_localization(
        &self,
        id: &str,
        feedback_email: Option<&str>,
        description: Option<&str>,
    ) -> Result<BetaAppLocalizationInfo, StackError> {
        let url = format!("{}/v1/betaAppLocalizations/{id}", self.base_url);
        let token = self.auth.credential().await?;

        let mut attributes = serde_json::Map::new();
        if let Some(value) = feedback_email {
            attributes.insert("feedbackEmail".into(), json!(value));
        }
        if let Some(value) = description {
            attributes.insert("description".into(), json!(value));
        }

        let request_body = json!({
            "data": {
                "type": "betaAppLocalizations",
                "id": id,
                "attributes": attributes
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.patch(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: BetaAppLocalizationDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("beta app localization response: {e}")))?;
        Ok(document.data.into_beta_app_localization_info())
    }

    /// Lists the accessibility declarations for `app_id`, mapping each into an
    /// [`AccessibilityDeclarationInfo`].
    ///
    /// `GET /v1/apps/{app_id}/accessibilityDeclarations?limit={limit}` — the app's
    /// relationship list endpoint (note this is under `/apps/{id}/`, not a
    /// `filter[app]` query) — following `links.next` pagination until exhausted
    /// (`limit` is the page size).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_accessibility_declarations(
        &self,
        app_id: &str,
        limit: i64,
    ) -> Result<Vec<AccessibilityDeclarationInfo>, StackError> {
        let mut declarations = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/apps/{app_id}/accessibilityDeclarations?limit={limit}",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: AccessibilityDeclarationsResponse =
                serde_json::from_str(&body).map_err(|e| {
                    StackError::decode(format!("accessibility declarations response: {e}"))
                })?;
            declarations.extend(
                page.data
                    .into_iter()
                    .map(AccessibilityDeclarationResource::into_accessibility_declaration_info),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(declarations)
    }

    /// Creates an accessibility declaration for `app_id` targeting
    /// `device_family`.
    ///
    /// `POST /v1/accessibilityDeclarations` with a JSON:API body carrying the
    /// `deviceFamily` attribute plus the `app` relationship. Success is any 2xx
    /// (`201 Created`); the returned single-resource document is mapped into an
    /// [`AccessibilityDeclarationInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn create_accessibility_declaration(
        &self,
        app_id: &str,
        device_family: &str,
    ) -> Result<AccessibilityDeclarationInfo, StackError> {
        let url = format!("{}/v1/accessibilityDeclarations", self.base_url);
        let token = self.auth.credential().await?;

        let request_body = json!({
            "data": {
                "type": "accessibilityDeclarations",
                "attributes": { "deviceFamily": device_family },
                "relationships": {
                    "app": {
                        "data": { "type": "apps", "id": app_id }
                    }
                }
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.post(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: AccessibilityDeclarationDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("accessibility declaration response: {e}")))?;
        Ok(document.data.into_accessibility_declaration_info())
    }

    /// Updates the accessibility declaration identified by `id`, sending all nine
    /// `supports*` feature flags and, only when `publish` is `true`, a
    /// `publish: true` attribute (the key is omitted entirely otherwise).
    ///
    /// `PATCH /v1/accessibilityDeclarations/{id}` with a JSON:API body. Note the
    /// `supports_differentiate_without_color` flag is sent under the wire key
    /// `supportsDifferentiateWithoutColorAlone`. Success is any 2xx (`200 OK`);
    /// the returned single-resource document is mapped into an
    /// [`AccessibilityDeclarationInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_accessibility_declaration(
        &self,
        id: &str,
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
        let url = format!("{}/v1/accessibilityDeclarations/{id}", self.base_url);
        let token = self.auth.credential().await?;

        let mut attributes = serde_json::Map::new();
        // `publish` is only sent when requesting publication; omitting it leaves
        // the declaration in draft.
        if publish {
            attributes.insert("publish".into(), json!(true));
        }
        attributes.insert(
            "supportsAudioDescriptions".into(),
            json!(supports_audio_descriptions),
        );
        attributes.insert("supportsCaptions".into(), json!(supports_captions));
        attributes.insert(
            "supportsDarkInterface".into(),
            json!(supports_dark_interface),
        );
        attributes.insert(
            "supportsDifferentiateWithoutColorAlone".into(),
            json!(supports_differentiate_without_color),
        );
        attributes.insert("supportsLargerText".into(), json!(supports_larger_text));
        attributes.insert(
            "supportsReducedMotion".into(),
            json!(supports_reduced_motion),
        );
        attributes.insert(
            "supportsSufficientContrast".into(),
            json!(supports_sufficient_contrast),
        );
        attributes.insert("supportsVoiceControl".into(), json!(supports_voice_control));
        attributes.insert("supportsVoiceover".into(), json!(supports_voiceover));

        let request_body = json!({
            "data": {
                "type": "accessibilityDeclarations",
                "id": id,
                "attributes": attributes
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.patch(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: AccessibilityDeclarationDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("accessibility declaration response: {e}")))?;
        Ok(document.data.into_accessibility_declaration_info())
    }

    /// Deletes the accessibility declaration identified by `id`.
    ///
    /// `DELETE /v1/accessibilityDeclarations/{id}` — any 2xx response is success.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn delete_accessibility_declaration(
        &self,
        id: &str,
    ) -> Result<(), StackError> {
        let url = format!("{}/v1/accessibilityDeclarations/{id}", self.base_url);
        let token = self.auth.credential().await?;

        let (status, response_body) = self
            .send_and_read(self.http.delete(&url).authorize(&token))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        Ok(())
    }

    /// Lists the app-info localizations for `app_info_id`, mapping each into an
    /// [`AppInfoLocalizationInfo`].
    ///
    /// `GET /v1/appInfos/{app_info_id}/appInfoLocalizations` — the appInfo's
    /// relationship list endpoint (note this is under `/appInfos/{id}/`, not a
    /// `filter[appInfo]` query) — following `links.next` pagination until
    /// exhausted.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_app_info_localizations(
        &self,
        app_info_id: &str,
    ) -> Result<Vec<AppInfoLocalizationInfo>, StackError> {
        let mut localizations = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/appInfos/{app_info_id}/appInfoLocalizations",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: AppInfoLocalizationsResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("app info localizations response: {e}")))?;
            localizations.extend(
                page.data
                    .into_iter()
                    .map(AppInfoLocalizationResource::into_app_info_localization_info),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(localizations)
    }

    /// Updates the app-info localization identified by `id`, always sending the
    /// `name` attribute and sending `subtitle` only when `Some`.
    ///
    /// `PATCH /v1/appInfoLocalizations/{id}` with a JSON:API body that always
    /// carries `name` and includes `subtitle` only when provided, and no
    /// relationships. Success is any 2xx (`200 OK`); the returned single-resource
    /// document is mapped into an [`AppInfoLocalizationInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn update_app_info_localization(
        &self,
        id: &str,
        name: &str,
        subtitle: Option<&str>,
    ) -> Result<AppInfoLocalizationInfo, StackError> {
        let url = format!("{}/v1/appInfoLocalizations/{id}", self.base_url);
        let token = self.auth.credential().await?;

        let mut attributes = serde_json::Map::new();
        attributes.insert("name".into(), json!(name));
        if let Some(value) = subtitle {
            attributes.insert("subtitle".into(), json!(value));
        }

        let request_body = json!({
            "data": {
                "type": "appInfoLocalizations",
                "id": id,
                "attributes": attributes
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.patch(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: AppInfoLocalizationDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("app info localization response: {e}")))?;
        Ok(document.data.into_app_info_localization_info())
    }

    /// Updates the privacy attributes of the app-info localization identified by
    /// `id`, replacing only the provided privacy URL/text attributes.
    ///
    /// `PATCH /v1/appInfoLocalizations/{id}` with a JSON:API body that includes
    /// only the `Some` privacy attributes
    /// (`privacyPolicyUrl`/`privacyChoicesUrl`/`privacyPolicyText`) and no
    /// relationships. Success is any 2xx (`200 OK`); the returned single-resource
    /// document is mapped into an [`AppInfoLocalizationInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn update_app_info_localization_privacy(
        &self,
        id: &str,
        privacy_policy_url: Option<&str>,
        privacy_choices_url: Option<&str>,
        privacy_policy_text: Option<&str>,
    ) -> Result<AppInfoLocalizationInfo, StackError> {
        let update = AppInfoLocalizationPrivacyUpdate {
            privacy_policy_url: AttributeChange::set(privacy_policy_url),
            privacy_choices_url: AttributeChange::set(privacy_choices_url),
            privacy_policy_text: AttributeChange::set(privacy_policy_text),
        };
        self.change_app_info_localization_privacy(id, &update).await
    }

    /// Applies `update` to the app-info localization identified by `id`: the
    /// same request as [`Self::update_app_info_localization_privacy`], where a
    /// cleared attribute is sent as `null`.
    ///
    /// # Errors
    /// As [`Self::update_app_info_localization_privacy`].
    pub(crate) async fn change_app_info_localization_privacy(
        &self,
        id: &str,
        update: &AppInfoLocalizationPrivacyUpdate,
    ) -> Result<AppInfoLocalizationInfo, StackError> {
        let url = format!("{}/v1/appInfoLocalizations/{id}", self.base_url);
        let token = self.auth.credential().await?;

        let request_body = json!({
            "data": {
                "type": "appInfoLocalizations",
                "id": id,
                "attributes": update.attributes()
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.patch(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: AppInfoLocalizationDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("app info localization response: {e}")))?;
        Ok(document.data.into_app_info_localization_info())
    }

    /// Creates an app-info localization for `app_info_id` in `locale`.
    ///
    /// `POST /v1/appInfoLocalizations` with a JSON:API body that always carries
    /// the `locale` and `name` attributes and includes `subtitle` only when
    /// `Some`, plus the `appInfo` relationship. Success is any 2xx
    /// (`201 Created`); the returned single-resource document is mapped into an
    /// [`AppInfoLocalizationInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn create_app_info_localization(
        &self,
        app_info_id: &str,
        locale: &str,
        name: &str,
        subtitle: Option<&str>,
    ) -> Result<AppInfoLocalizationInfo, StackError> {
        let url = format!("{}/v1/appInfoLocalizations", self.base_url);
        let token = self.auth.credential().await?;

        let mut attributes = serde_json::Map::new();
        attributes.insert("locale".into(), json!(locale));
        attributes.insert("name".into(), json!(name));
        if let Some(value) = subtitle {
            attributes.insert("subtitle".into(), json!(value));
        }

        let request_body = json!({
            "data": {
                "type": "appInfoLocalizations",
                "attributes": attributes,
                "relationships": {
                    "appInfo": {
                        "data": { "type": "appInfos", "id": app_info_id }
                    }
                }
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.post(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: AppInfoLocalizationDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("app info localization response: {e}")))?;
        Ok(document.data.into_app_info_localization_info())
    }

    /// Deletes the app-info localization identified by `id`.
    ///
    /// `DELETE /v1/appInfoLocalizations/{id}` — any 2xx response is success.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn delete_app_info_localization(&self, id: &str) -> Result<(), StackError> {
        let url = format!("{}/v1/appInfoLocalizations/{id}", self.base_url);
        let token = self.auth.credential().await?;

        let (status, response_body) = self
            .send_and_read(self.http.delete(&url).authorize(&token))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        Ok(())
    }

    /// Lists the App Store version localizations for `version_id`, mapping each
    /// into an [`AppStoreLocalizationInfo`].
    ///
    /// `GET /v1/appStoreVersions/{version_id}/appStoreVersionLocalizations` — the
    /// version's relationship list endpoint — following `links.next` pagination
    /// until exhausted.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_localizations(
        &self,
        version_id: &str,
    ) -> Result<Vec<AppStoreLocalizationInfo>, StackError> {
        let mut localizations = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/appStoreVersions/{version_id}/appStoreVersionLocalizations",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: AppStoreLocalizationsResponse = serde_json::from_str(&body).map_err(|e| {
                StackError::decode(format!("app store version localizations response: {e}"))
            })?;
            localizations.extend(
                page.data
                    .into_iter()
                    .map(AppStoreLocalizationResource::into_app_store_localization_info),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(localizations)
    }

    /// Updates the App Store version localization identified by `id`, sending
    /// only the provided attributes.
    ///
    /// `PATCH /v1/appStoreVersionLocalizations/{id}` with a JSON:API body that
    /// includes only the `Some` attributes
    /// (`description`/`keywords`/`promotionalText`/`supportUrl`/`marketingUrl`/`whatsNew`)
    /// and no relationships. Any 2xx is treated as success.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_localization(
        &self,
        id: &str,
        description: Option<&str>,
        keywords: Option<&str>,
        promotional_text: Option<&str>,
        support_url: Option<&str>,
        marketing_url: Option<&str>,
        whats_new: Option<&str>,
    ) -> Result<(), StackError> {
        let update = AppStoreLocalizationUpdate {
            description: AttributeChange::set(description),
            keywords: AttributeChange::set(keywords),
            promotional_text: AttributeChange::set(promotional_text),
            support_url: AttributeChange::set(support_url),
            marketing_url: AttributeChange::set(marketing_url),
            whats_new: AttributeChange::set(whats_new),
        };
        self.change_localization(id, &update).await
    }

    /// Applies `update` to the App Store version localization identified by
    /// `id`: the same request as [`Self::update_localization`], where a cleared
    /// attribute is sent as `null`.
    ///
    /// # Errors
    /// As [`Self::update_localization`].
    pub(crate) async fn change_localization(
        &self,
        id: &str,
        update: &AppStoreLocalizationUpdate,
    ) -> Result<(), StackError> {
        let url = format!("{}/v1/appStoreVersionLocalizations/{id}", self.base_url);
        let token = self.auth.credential().await?;

        let request_body = json!({
            "data": {
                "type": "appStoreVersionLocalizations",
                "id": id,
                "attributes": update.attributes()
            }
        });

        self.patch_no_content(&url, &token, &request_body).await
    }

    /// Lists the screenshot sets (with their screenshots) for the version
    /// localization identified by `localization_id`, mapping each into a
    /// [`ScreenshotSetInfo`].
    ///
    /// `GET /v1/appStoreVersionLocalizations/{localization_id}/appScreenshotSets?include=appScreenshots`
    /// — the localization's relationship list endpoint — following `links.next`
    /// pagination until exhausted. Each set's screenshots are resolved from the
    /// document's `included[]` (`appScreenshots`), preserving the relationship
    /// order, and each screenshot's `image_url` is computed from its `imageAsset`
    /// template exactly as the build icon URL is.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_screenshot_sets(
        &self,
        localization_id: &str,
    ) -> Result<Vec<ScreenshotSetInfo>, StackError> {
        let mut sets = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/appStoreVersionLocalizations/{localization_id}/appScreenshotSets?include=appScreenshots",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: AppScreenshotSetsResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("app screenshot sets response: {e}")))?;

            // Index the included `appScreenshots` by id so each set can resolve
            // its relationship ids in order.
            let screenshots: HashMap<String, AppScreenshotResource> = page
                .included
                .into_iter()
                .filter_map(|included| match included {
                    AppScreenshotIncluded::AppScreenshots(resource) => {
                        Some((resource.id.clone(), resource))
                    }
                    AppScreenshotIncluded::Other => None,
                })
                .collect();

            for set in page.data {
                let resolved = set
                    .relationships
                    .app_screenshots
                    .data
                    .iter()
                    .filter_map(|rel| screenshots.get(&rel.id))
                    .map(AppScreenshotResource::to_screenshot_info)
                    .collect();
                sets.push(ScreenshotSetInfo {
                    id: set.id,
                    display_type: set.attributes.screenshot_display_type,
                    screenshots: resolved,
                });
            }

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(sets)
    }

    /// Creates a new (empty) screenshot set for the version localization
    /// identified by `localization_id`, of the display type `display_type`.
    ///
    /// `POST /v1/appScreenshotSets` with a JSON:API body carrying the
    /// `screenshotDisplayType` attribute (the raw ASC value, e.g. `APP_IPHONE_67`,
    /// passed through verbatim) and the `appStoreVersionLocalization`
    /// relationship. Success is any 2xx (`201 Created`); the returned
    /// single-resource document is mapped into a [`ScreenshotSetInfo`] with an
    /// empty `screenshots` list (a freshly created set has none).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn create_screenshot_set(
        &self,
        localization_id: &str,
        display_type: &str,
    ) -> Result<ScreenshotSetInfo, StackError> {
        let url = format!("{}/v1/appScreenshotSets", self.base_url);
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": {
                "type": "appScreenshotSets",
                "attributes": {
                    "screenshotDisplayType": display_type
                },
                "relationships": {
                    "appStoreVersionLocalization": {
                        "data": {
                            "type": "appStoreVersionLocalizations",
                            "id": localization_id
                        }
                    }
                }
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.post(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: AppScreenshotSetDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("app screenshot set response: {e}")))?;
        Ok(ScreenshotSetInfo {
            id: document.data.id,
            display_type: document.data.attributes.screenshot_display_type,
            screenshots: Vec::new(),
        })
    }

    /// Uploads a screenshot image into the screenshot set identified by
    /// `set_id`, returning the committed [`ScreenshotInfo`].
    ///
    /// This orchestrates the three-step App Store Connect asset upload:
    /// 1. **Reserve** — `POST /v1/appScreenshots` with the `fileName` /
    ///    `fileSize` attributes and the `appScreenshotSet` relationship. The
    ///    response yields the new screenshot's `id` and the pre-signed
    ///    `uploadOperations` describing how to upload the bytes.
    /// 2. **Upload** — each upload operation is performed via [`Self::send_upload`]
    ///    against its pre-signed URL, sending the `data[offset..offset+length]`
    ///    slice with the operation's `requestHeaders`. The bearer token is NOT
    ///    attached, as these URLs are pre-signed.
    /// 3. **Commit** — `PATCH /v1/appScreenshots/{id}` with `uploaded: true` and
    ///    `sourceFileChecksum` set to the lowercase-hex MD5 of the whole `data`.
    ///    The returned single-resource document is mapped into a
    ///    [`ScreenshotInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response (from any of the three
    /// steps), [`StackError::Decode`] on malformed JSON, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn upload_screenshot(
        &self,
        set_id: &str,
        file_name: &str,
        data: &[u8],
    ) -> Result<ScreenshotInfo, StackError> {
        // 1. Reserve the screenshot, learning its id and upload operations.
        let reserve_url = format!("{}/v1/appScreenshots", self.base_url);
        let token = self.auth.credential().await?;
        let reserve_body = json!({
            "data": {
                "type": "appScreenshots",
                "attributes": {
                    "fileName": file_name,
                    "fileSize": data.len()
                },
                "relationships": {
                    "appScreenshotSet": {
                        "data": {
                            "type": "appScreenshotSets",
                            "id": set_id
                        }
                    }
                }
            }
        });

        let (status, response_body) = self
            .send_and_read(
                self.http
                    .post(&reserve_url)
                    .authorize(&token)
                    .json(&reserve_body),
            )
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let reservation: AppScreenshotDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("app screenshot reserve response: {e}")))?;
        let screenshot_id = reservation.data.id;

        // 2. Upload every chunk against its pre-signed URL (no bearer auth).
        for op in reservation.data.attributes.upload_operations {
            let start = op.offset as usize;
            let end = (op.offset + op.length) as usize;
            let chunk = &data[start..end];
            self.send_upload(&op, chunk).await?;
        }

        // 3. Commit: mark uploaded with the whole-file MD5 as the checksum.
        let checksum = md5_hex(data);
        let commit_url = format!("{}/v1/appScreenshots/{screenshot_id}", self.base_url);
        let token = self.auth.credential().await?;
        let commit_body = json!({
            "data": {
                "type": "appScreenshots",
                "id": screenshot_id,
                "attributes": {
                    "uploaded": true,
                    "sourceFileChecksum": checksum
                }
            }
        });

        let (status, response_body) = self
            .send_and_read(
                self.http
                    .patch(&commit_url)
                    .authorize(&token)
                    .json(&commit_body),
            )
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: AppScreenshotDocumentResource = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("app screenshot commit response: {e}")))?;
        Ok(document.data.to_screenshot_info())
    }

    /// Deletes the screenshot identified by `id`.
    ///
    /// `DELETE /v1/appScreenshots/{id}` returns `204 No Content` (any 2xx is
    /// accepted) with an empty body.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn delete_screenshot(&self, id: &str) -> Result<(), StackError> {
        let url = format!("{}/v1/appScreenshots/{id}", self.base_url);
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.delete(&url).authorize(&token))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Deletes the screenshot set identified by `id`.
    ///
    /// `DELETE /v1/appScreenshotSets/{id}` returns `204 No Content` (any 2xx is
    /// accepted) with an empty body.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn delete_screenshot_set(&self, id: &str) -> Result<(), StackError> {
        let url = format!("{}/v1/appScreenshotSets/{id}", self.base_url);
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.delete(&url).authorize(&token))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Performs a single pre-signed chunk upload described by `op`, sending
    /// `chunk` as the request body.
    ///
    /// Unlike [`Self::send_and_read`], this deliberately bypasses
    /// [`render_curl`](crate::http_debug::render_curl):
    /// the body is raw binary image data, so routing it through the pretty-JSON
    /// logger would dump megabytes of lossy UTF-8 into the debug log. Instead,
    /// when a debug logger is present a single redacted line records the method,
    /// URL, and chunk length, and the response is logged as a status line (via
    /// [`render_response`] with an empty body). No bearer token is attached — the
    /// `op.url` is already pre-signed — and every `op.request_headers` entry is
    /// applied verbatim.
    ///
    /// # Errors
    /// [`StackError::Http`] on a non-2xx response, or [`StackError::Network`] on
    /// an invalid method, transport failure, or a body-read failure.
    async fn send_upload(&self, op: &UploadOperation, chunk: &[u8]) -> Result<(), StackError> {
        let method = reqwest::Method::from_bytes(op.method.as_bytes())
            .map_err(|e| StackError::network(format!("invalid upload method: {e}")))?;

        if let Some(logger) = &self.debug_logger {
            logger.log(format!(
                "[RustCore] → upload {} {} [{} bytes]",
                method,
                op.url,
                chunk.len()
            ));
        }

        let mut builder = self
            .presigned_http
            .request(method, &op.url)
            .body(chunk.to_vec());
        for header in &op.request_headers {
            builder = builder.header(&header.name, &header.value);
        }

        // The opt-in trace already has its one redacted line above. A
        // pre-signed URL carries no credential of the account.
        let sent = audit::scope::credential(
            NetworkAuditCredentialKind::Unauthenticated,
            send_unbuffered(builder, |_| {}),
        )
        .await?;
        let status = sent.status();
        let body = sent.text().await?;

        if let Some(logger) = &self.debug_logger {
            // Status only — the upload response body is not JSON worth pretty-printing.
            logger.log(render_response(status, ""));
        }

        if status.is_success() {
            return Ok(());
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Fetches the full App Info detail for `app_id` via two requests, merged
    /// into one [`AppInfoDetails`].
    ///
    /// 1. `GET /v1/apps/{app_id}/appInfos?include=ageRatingDeclaration,appInfoLocalizations,primaryCategory,primarySubcategoryOne,secondaryCategory,secondarySubcategoryOne&limit=1&limit[appInfoLocalizations]=50`
    ///    — the FIRST `data` app-info resource supplies the `app_info_id`, the
    ///    `appStoreAgeRating` attribute, the four category ids and the
    ///    age-rating-declaration id from its RELATIONSHIPS, the localizations
    ///    (from `included` `appInfoLocalizations`), and the age rating (from
    ///    `included` `ageRatingDeclarations`).
    /// 2. `GET /v1/apps/{app_id}?fields[apps]=sku,primaryLocale,contentRightsDeclaration`
    ///    — supplies `sku`, `primary_locale`, and `content_rights_declaration`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response (including a 404-style
    /// error when the app has no app-info resource), [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_app_info(&self, app_id: &str) -> Result<AppInfoDetails, StackError> {
        // Request 1: the app-info resource with category/age-rating/localization
        // includes.
        let app_infos_url = format!(
            "{}/v1/apps/{app_id}/appInfos?include=ageRatingDeclaration,appInfoLocalizations,\
             primaryCategory,primarySubcategoryOne,secondaryCategory,secondarySubcategoryOne\
             &limit=1&limit[appInfoLocalizations]=50",
            self.base_url
        );
        let body = self.get_page(&app_infos_url).await?;
        let page: AppInfosResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("app infos response: {e}")))?;

        let app_info = page
            .data
            .into_iter()
            .next()
            .ok_or_else(|| StackError::Http {
                status: 404,
                message: format!("no app info found for app {app_id}"),
            })?;

        // Resolve the `included[]` localizations and age-rating declarations.
        let mut localizations = Vec::new();
        let mut age_ratings: HashMap<String, AgeRatingDeclarationInfo> = HashMap::new();
        for resource in page.included {
            match resource {
                AppInfoIncluded::AppInfoLocalizations(loc) => {
                    localizations.push(loc.to_app_info_localization_info());
                }
                AppInfoIncluded::AgeRatingDeclarations(decl) => {
                    age_ratings.insert(decl.id.clone(), decl.into_age_rating_declaration_info());
                }
                AppInfoIncluded::Other => {}
            }
        }

        let relationships = &app_info.relationships;
        let age_rating_declaration_id = relationships
            .age_rating_declaration
            .data
            .as_ref()
            .map(|rel| rel.id.clone());
        let age_rating = age_rating_declaration_id
            .as_ref()
            .and_then(|id| age_ratings.get(id).cloned());

        // Request 2: the owning app's sku / primaryLocale / contentRightsDeclaration.
        let app_url = format!(
            "{}/v1/apps/{app_id}?fields[apps]=sku,primaryLocale,contentRightsDeclaration",
            self.base_url
        );
        let app_body = self.get_page(&app_url).await?;
        let app_document: AppDetailDocument = serde_json::from_str(&app_body)
            .map_err(|e| StackError::decode(format!("app detail response: {e}")))?;
        let app_attributes = app_document.data.attributes;

        Ok(AppInfoDetails {
            app_info_id: app_info.id,
            app_id: app_id.to_string(),
            sku: app_attributes.sku,
            primary_locale: app_attributes.primary_locale,
            content_rights_declaration: app_attributes.content_rights_declaration,
            primary_category_id: relationships
                .primary_category
                .data
                .as_ref()
                .map(|rel| rel.id.clone()),
            primary_subcategory_one_id: relationships
                .primary_subcategory_one
                .data
                .as_ref()
                .map(|rel| rel.id.clone()),
            secondary_category_id: relationships
                .secondary_category
                .data
                .as_ref()
                .map(|rel| rel.id.clone()),
            secondary_subcategory_one_id: relationships
                .secondary_subcategory_one
                .data
                .as_ref()
                .map(|rel| rel.id.clone()),
            age_rating_declaration_id,
            app_store_age_rating: app_info.attributes.app_store_age_rating,
            localizations,
            age_rating,
        })
    }

    /// Every app info of `app_id` with its localizations, in ONE request and
    /// without the category / age-rating includes [`Self::fetch_app_info`]
    /// needs: the light read behind the Stores listings.
    ///
    /// `GET /v1/apps/{app_id}/appInfos?include=appInfoLocalizations&limit[appInfoLocalizations]=50`
    /// (one page; an app has at most two app infos, live and editable). Each
    /// localization is attached to the app info whose
    /// `relationships.appInfoLocalizations.data` names it; a localization
    /// named by none is attached to the only app info when there is one.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure. An app without app infos is an empty list.
    pub(crate) async fn fetch_app_info_listings(
        &self,
        app_id: &str,
    ) -> Result<Vec<AppInfoListing>, StackError> {
        let url = format!(
            "{}/v1/apps/{app_id}/appInfos?include=appInfoLocalizations\
             &limit[appInfoLocalizations]=50",
            self.base_url
        );
        let body = self.get_page(&url).await?;
        let page: AppInfoListingsResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("app infos response: {e}")))?;

        let mut localizations: Vec<AppInfoLocalizationResource> = page
            .included
            .into_iter()
            .filter_map(|resource| match resource {
                AppInfoIncluded::AppInfoLocalizations(loc) => Some(loc),
                _ => None,
            })
            .collect();
        let only_one = page.data.len() == 1;
        let mut infos: Vec<AppInfoListing> = page
            .data
            .into_iter()
            .map(|info| {
                let ids: Vec<&str> = info
                    .relationships
                    .app_info_localizations
                    .data
                    .iter()
                    .map(|r| r.id.as_str())
                    .collect();
                let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut localizations)
                    .into_iter()
                    .partition(|loc| ids.contains(&loc.id.as_str()));
                localizations = rest;
                AppInfoListing {
                    id: info.id,
                    state: info.attributes.state,
                    app_store_state: info.attributes.app_store_state,
                    localizations: mine
                        .iter()
                        .map(AppInfoLocalizationResource::to_app_info_localization_info)
                        .collect(),
                }
            })
            .collect();
        if only_one {
            if let Some(info) = infos.first_mut() {
                info.localizations.extend(
                    localizations
                        .iter()
                        .map(AppInfoLocalizationResource::to_app_info_localization_info),
                );
            }
        }
        Ok(infos)
    }

    /// Lists the top-level App Store categories (iOS), each with its subcategory
    /// ids.
    ///
    /// `GET /v1/appCategories?filter[platforms]=IOS&exists[parent]=false&include=subcategories`,
    /// following `links.next` pagination. Each top-level category's
    /// subcategory ids are read from its `relationships.subcategories`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_app_categories(&self) -> Result<Vec<AppCategoryInfo>, StackError> {
        let mut categories = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/appCategories?filter[platforms]=IOS&exists[parent]=false&include=subcategories",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: AppCategoriesResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("app categories response: {e}")))?;
            categories.extend(
                page.data
                    .into_iter()
                    .map(AppCategoryResource::into_app_category_info),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(categories)
    }

    /// Updates the category relationships of the app-info `app_info_id`.
    ///
    /// `PATCH /v1/appInfos/{app_info_id}` with a JSON:API body that wires a
    /// relationship ONLY for each id that is `Some`
    /// (`primaryCategory`/`primarySubcategoryOne`/`secondaryCategory`/
    /// `secondarySubcategoryOne`, each `{ "data": { "type": "appCategories",
    /// "id": ... } }`). Relationships whose id is `None` are omitted (not sent as
    /// `null`). Any 2xx → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn update_app_info_category(
        &self,
        app_info_id: &str,
        primary_category_id: Option<&str>,
        subcategory_one_id: Option<&str>,
        secondary_category_id: Option<&str>,
        secondary_subcategory_one_id: Option<&str>,
    ) -> Result<(), StackError> {
        let url = format!("{}/v1/appInfos/{app_info_id}", self.base_url);
        let token = self.auth.credential().await?;

        let mut relationships = serde_json::Map::new();
        let mut insert_category = |key: &str, id: Option<&str>| {
            if let Some(id) = id {
                relationships.insert(
                    key.into(),
                    json!({ "data": { "type": "appCategories", "id": id } }),
                );
            }
        };
        insert_category("primaryCategory", primary_category_id);
        insert_category("primarySubcategoryOne", subcategory_one_id);
        insert_category("secondaryCategory", secondary_category_id);
        insert_category("secondarySubcategoryOne", secondary_subcategory_one_id);

        let request_body = json!({
            "data": {
                "type": "appInfos",
                "id": app_info_id,
                "relationships": relationships
            }
        });

        self.patch_no_content(&url, &token, &request_body).await
    }

    /// Updates the app `id`, sending `contentRightsDeclaration` and/or
    /// `primaryLocale` only when `Some`.
    ///
    /// `PATCH /v1/apps/{id}`. Any 2xx → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn update_app(
        &self,
        id: &str,
        content_rights_declaration: Option<&str>,
        primary_locale: Option<&str>,
    ) -> Result<(), StackError> {
        let url = format!("{}/v1/apps/{id}", self.base_url);
        let token = self.auth.credential().await?;

        let mut attributes = serde_json::Map::new();
        if let Some(value) = content_rights_declaration {
            attributes.insert("contentRightsDeclaration".into(), json!(value));
        }
        if let Some(value) = primary_locale {
            attributes.insert("primaryLocale".into(), json!(value));
        }

        let request_body = json!({
            "data": {
                "type": "apps",
                "id": id,
                "attributes": attributes
            }
        });

        self.patch_no_content(&url, &token, &request_body).await
    }

    /// Updates the age-rating declaration `id`, sending all 18 attributes (all
    /// required from the host).
    ///
    /// `PATCH /v1/ageRatingDeclarations/{id}`. Any 2xx → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_age_rating(
        &self,
        id: &str,
        alcohol_tobacco: &str,
        contests: &str,
        gambling_simulated: &str,
        guns_or_other_weapons: &str,
        medical_information: &str,
        profanity: &str,
        sexual_content_graphic: &str,
        sexual_content_or_nudity: &str,
        horror_or_fear: &str,
        mature_or_suggestive: &str,
        violence_cartoon: &str,
        violence_realistic: &str,
        violence_graphic: &str,
        is_advertising: bool,
        is_gambling: bool,
        is_unrestricted_web_access: bool,
        is_user_generated_content: bool,
        age_rating_override: &str,
    ) -> Result<(), StackError> {
        let url = format!("{}/v1/ageRatingDeclarations/{id}", self.base_url);
        let token = self.auth.credential().await?;

        let request_body = json!({
            "data": {
                "type": "ageRatingDeclarations",
                "id": id,
                "attributes": {
                    "alcoholTobaccoOrDrugUseOrReferences": alcohol_tobacco,
                    "contests": contests,
                    "gamblingSimulated": gambling_simulated,
                    "gunsOrOtherWeapons": guns_or_other_weapons,
                    "medicalOrTreatmentInformation": medical_information,
                    "profanityOrCrudeHumor": profanity,
                    "sexualContentGraphicAndNudity": sexual_content_graphic,
                    "sexualContentOrNudity": sexual_content_or_nudity,
                    "horrorOrFearThemes": horror_or_fear,
                    "matureOrSuggestiveThemes": mature_or_suggestive,
                    "violenceCartoonOrFantasy": violence_cartoon,
                    "violenceRealistic": violence_realistic,
                    "violenceRealisticProlongedGraphicOrSadistic": violence_graphic,
                    "isAdvertising": is_advertising,
                    "isGambling": is_gambling,
                    "isUnrestrictedWebAccess": is_unrestricted_web_access,
                    "isUserGeneratedContent": is_user_generated_content,
                    "ageRatingOverrideV2": age_rating_override
                }
            }
        });

        self.patch_no_content(&url, &token, &request_body).await
    }

    /// Resolves the icon URL for `app_id` from its most recent build.
    ///
    /// `GET /v1/builds?filter[app]={app_id}&sort=-uploadedDate&limit=1` — the
    /// first build's `iconAssetToken` is substituted via [`IconAssetToken::to_icon_url`]
    /// (the same computation the build enrichment uses). Returns `Ok(None)` when
    /// there is no build or no token.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_icon_url(&self, app_id: &str) -> Result<Option<String>, StackError> {
        let url = format!(
            "{}/v1/builds?filter[app]={app_id}&sort=-uploadedDate&limit=1",
            self.base_url
        );
        let body = self.get_page(&url).await?;
        let page: BuildsResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("builds response: {e}")))?;
        Ok(page
            .data
            .into_iter()
            .next()
            .and_then(|build| build.attributes.icon_asset_token)
            .and_then(|token| token.to_icon_url()))
    }

    /// Fetches the single beta app review detail for `app_id`, mapping it into a
    /// [`BetaAppReviewDetailInfo`].
    ///
    /// `GET /v1/apps/{app_id}/betaAppReviewDetail` — the app's singular
    /// relationship endpoint, which returns a single-resource document
    /// (`{ "data": { ... } }`), not a list. There is no pagination.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_beta_app_review_detail(
        &self,
        app_id: &str,
    ) -> Result<BetaAppReviewDetailInfo, StackError> {
        let url = format!("{}/v1/apps/{app_id}/betaAppReviewDetail", self.base_url);
        let token = self.auth.credential().await?;

        let (status, response_body) = self
            .send_and_read(self.http.get(&url).authorize(&token))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: BetaAppReviewDetailDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("beta app review detail response: {e}")))?;
        Ok(document.data.into_beta_app_review_detail_info())
    }

    /// Updates the beta app review detail identified by `detail_id`, replacing
    /// only the provided attributes.
    ///
    /// `PATCH /v1/betaAppReviewDetails/{detail_id}` (note the plural path
    /// segment) with a JSON:API body that includes only the `Some` attributes
    /// and no relationships. Success is any 2xx (`200 OK`); the returned
    /// single-resource document is mapped into a [`BetaAppReviewDetailInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_beta_app_review_detail(
        &self,
        detail_id: &str,
        contact_first_name: Option<&str>,
        contact_last_name: Option<&str>,
        contact_email: Option<&str>,
        contact_phone: Option<&str>,
        demo_account_name: Option<&str>,
        demo_account_password: Option<&str>,
        is_demo_account_required: Option<bool>,
        notes: Option<&str>,
    ) -> Result<BetaAppReviewDetailInfo, StackError> {
        let url = format!("{}/v1/betaAppReviewDetails/{detail_id}", self.base_url);
        let token = self.auth.credential().await?;

        let mut attributes = serde_json::Map::new();
        if let Some(value) = contact_first_name {
            attributes.insert("contactFirstName".into(), json!(value));
        }
        if let Some(value) = contact_last_name {
            attributes.insert("contactLastName".into(), json!(value));
        }
        if let Some(value) = contact_email {
            attributes.insert("contactEmail".into(), json!(value));
        }
        if let Some(value) = contact_phone {
            attributes.insert("contactPhone".into(), json!(value));
        }
        if let Some(value) = demo_account_name {
            attributes.insert("demoAccountName".into(), json!(value));
        }
        if let Some(value) = demo_account_password {
            attributes.insert("demoAccountPassword".into(), json!(value));
        }
        if let Some(value) = is_demo_account_required {
            attributes.insert("demoAccountRequired".into(), json!(value));
        }
        if let Some(value) = notes {
            attributes.insert("notes".into(), json!(value));
        }

        let request_body = json!({
            "data": {
                "type": "betaAppReviewDetails",
                "id": detail_id,
                "attributes": attributes
            }
        });

        let (status, response_body) = self
            .send_and_read(self.http.patch(&url).authorize(&token).json(&request_body))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: BetaAppReviewDetailDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("beta app review detail response: {e}")))?;
        Ok(document.data.into_beta_app_review_detail_info())
    }

    /// Fetches the single app review detail for `version_id`, or `None` when
    /// there is no app review detail.
    ///
    /// `GET /v1/appStoreVersions/{version_id}/appStoreReviewDetail` — the
    /// version's singular relationship endpoint, which returns a single-resource
    /// document (`{ "data": { ... } }`), not a list. There is no pagination.
    /// Returns `Ok(None)` when the document's `data` is null/absent or the
    /// relationship endpoint answers 404 (no detail attached).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_app_review_detail(
        &self,
        version_id: &str,
    ) -> Result<Option<AppReviewDetailInfo>, StackError> {
        let url = format!(
            "{}/v1/appStoreVersions/{version_id}/appStoreReviewDetail",
            self.base_url
        );
        let token = self.auth.credential().await?;

        let (status, response_body) = self
            .send_and_read(self.http.get(&url).authorize(&token))
            .await?;
        // No app review detail on the version → ASC returns 404; treat as absent.
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: AppReviewDetailDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("app review detail response: {e}")))?;
        Ok(document
            .data
            .map(AppReviewDetailResource::into_app_review_detail_info))
    }

    /// Updates the app review detail identified by `detail_id`, replacing only
    /// the provided attributes.
    ///
    /// `PATCH /v1/appStoreReviewDetails/{detail_id}` (note the plural path
    /// segment, in contrast to the singular `appStoreReviewDetail` relationship
    /// used for the fetch) with a JSON:API body that includes only the `Some`
    /// attributes and no relationships. Success is any 2xx (`200 OK`); the
    /// returned single-resource document is mapped into an [`AppReviewDetailInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_app_review_detail(
        &self,
        detail_id: &str,
        contact_first_name: Option<&str>,
        contact_last_name: Option<&str>,
        contact_email: Option<&str>,
        contact_phone: Option<&str>,
        notes: Option<&str>,
        demo_account_name: Option<&str>,
        demo_account_password: Option<&str>,
        is_demo_account_required: Option<bool>,
    ) -> Result<AppReviewDetailInfo, StackError> {
        let url = format!("{}/v1/appStoreReviewDetails/{detail_id}", self.base_url);
        let token = self.auth.credential().await?;

        let attributes = app_review_detail_attributes(
            contact_first_name,
            contact_last_name,
            contact_email,
            contact_phone,
            notes,
            demo_account_name,
            demo_account_password,
            is_demo_account_required,
        );
        let request_body = json!({
            "data": {
                "type": "appStoreReviewDetails",
                "id": detail_id,
                "attributes": attributes
            }
        });

        self.send_app_review_detail(self.http.patch(&url).authorize(&token).json(&request_body))
            .await
    }

    /// Creates the app review detail of `version_id`, which must have none yet.
    ///
    /// `POST /v1/appStoreReviewDetails` with a JSON:API body that includes only
    /// the `Some` attributes plus the `appStoreVersion` relationship. Success is
    /// any 2xx (`201 Created`); the returned single-resource document is mapped
    /// into an [`AppReviewDetailInfo`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response (a version that already
    /// has a detail included), [`StackError::Decode`] on malformed JSON, or
    /// [`StackError::Network`] on transport failure.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_app_review_detail(
        &self,
        version_id: &str,
        contact_first_name: Option<&str>,
        contact_last_name: Option<&str>,
        contact_email: Option<&str>,
        contact_phone: Option<&str>,
        notes: Option<&str>,
        demo_account_name: Option<&str>,
        demo_account_password: Option<&str>,
        is_demo_account_required: Option<bool>,
    ) -> Result<AppReviewDetailInfo, StackError> {
        let url = format!("{}/v1/appStoreReviewDetails", self.base_url);
        let token = self.auth.credential().await?;

        let attributes = app_review_detail_attributes(
            contact_first_name,
            contact_last_name,
            contact_email,
            contact_phone,
            notes,
            demo_account_name,
            demo_account_password,
            is_demo_account_required,
        );
        let request_body = json!({
            "data": {
                "type": "appStoreReviewDetails",
                "attributes": attributes,
                "relationships": {
                    "appStoreVersion": {
                        "data": { "type": "appStoreVersions", "id": version_id }
                    }
                }
            }
        });

        self.send_app_review_detail(self.http.post(&url).authorize(&token).json(&request_body))
            .await
    }

    /// Sends a create or an update of an app review detail and maps the
    /// single-resource document it answers with.
    async fn send_app_review_detail(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<AppReviewDetailInfo, StackError> {
        let (status, response_body) = self.send_and_read(request).await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &response_body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: response_body,
            });
        }

        let document: AppReviewDetailDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("app review detail response: {e}")))?;
        document
            .data
            .map(AppReviewDetailResource::into_app_review_detail_info)
            .ok_or_else(|| {
                StackError::decode("app review detail response: missing data".to_string())
            })
    }

    /// Authenticated `PATCH` of `request_body` to `url`, succeeding on any 2xx
    /// (the response body is ignored). Mirrors the failure mapping of the other
    /// write paths: pending-agreements 403 → [`StackError::PendingAgreements`],
    /// any other non-2xx → [`StackError::Http`], transport → [`StackError::Network`].
    /// Lists the team members of the connected account, mapping each active
    /// `users` resource into a [`TeamMemberInfo`].
    ///
    /// `GET /v1/users?fields[users]=firstName,lastName,username,roles&limit=200`,
    /// following `links.next` pagination until exhausted.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_team_members(&self) -> Result<Vec<TeamMemberInfo>, StackError> {
        let mut members = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/users?fields[users]=firstName,lastName,username,roles&limit=200",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: UsersResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("users response: {e}")))?;
            members.extend(
                page.data
                    .into_iter()
                    .map(UserResource::into_team_member_info),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(members)
    }

    /// Lists every user of the connected account: the active members (`users`)
    /// followed by the outstanding invitations (`userInvitations`), unified into
    /// one [`UserInfo`] list discriminated by `is_pending`.
    ///
    /// Two requests are issued (mirroring the host): `GET /v1/users` with the
    /// extended `fields[users]` projection and `GET /v1/userInvitations` with the
    /// `fields[userInvitations]` projection, both at `limit=200` and following
    /// `links.next` pagination. Active members' `email` is read from the
    /// `username` attribute; the two lists are concatenated (active first).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_users(&self) -> Result<Vec<UserInfo>, StackError> {
        // Request 1: active members.
        let mut users = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/users?fields[users]=firstName,lastName,username,roles,allAppsVisible,\
             provisioningAllowed&limit=200",
            self.base_url
        ));
        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: UsersResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("users response: {e}")))?;
            users.extend(
                page.data
                    .into_iter()
                    .map(UserResource::into_active_user_info),
            );
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        // Request 2: pending invitations.
        let mut next_url = Some(format!(
            "{}/v1/userInvitations?fields[userInvitations]=firstName,lastName,email,roles,\
             allAppsVisible,provisioningAllowed,expirationDate&limit=200",
            self.base_url
        ));
        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: UserInvitationsResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("user invitations response: {e}")))?;
            users.extend(
                page.data
                    .into_iter()
                    .map(UserInvitationResource::into_pending_user_info),
            );
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(users)
    }

    /// Invites a new user to the connected account.
    ///
    /// `POST /v1/userInvitations` with a JSON:API body whose `attributes` carry
    /// `email`/`firstName`/`lastName`, the raw ASC `roles` strings verbatim, and
    /// the `allAppsVisible`/`provisioningAllowed` flags. The response is
    /// discarded (any 2xx is success).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn invite_user(
        &self,
        email: &str,
        first_name: &str,
        last_name: &str,
        roles: &[String],
        all_apps_visible: bool,
        provisioning_allowed: bool,
    ) -> Result<(), StackError> {
        let url = format!("{}/v1/userInvitations", self.base_url);
        let request_body = json!({
            "data": {
                "type": "userInvitations",
                "attributes": {
                    "email": email,
                    "firstName": first_name,
                    "lastName": last_name,
                    "roles": roles,
                    "allAppsVisible": all_apps_visible,
                    "provisioningAllowed": provisioning_allowed,
                }
            }
        });

        self.post_json_2xx(&url, &request_body).await.map(|_| ())
    }

    /// Deletes the user `id`: cancels the invitation
    /// (`DELETE /v1/userInvitations/{id}`) when `is_pending`, otherwise removes
    /// the active member (`DELETE /v1/users/{id}`).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn delete_user(&self, id: &str, is_pending: bool) -> Result<(), StackError> {
        let url = if is_pending {
            format!("{}/v1/userInvitations/{id}", self.base_url)
        } else {
            format!("{}/v1/users/{id}", self.base_url)
        };
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.delete(&url).authorize(&token))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Updates the active member `id`: replaces their raw ASC `roles` and the
    /// `all_apps_visible`/`provisioning_allowed` flags.
    ///
    /// `PATCH /v1/users/{id}` with a JSON:API body whose `attributes` carry the
    /// `roles` strings verbatim (same convention as [`Self::invite_user`]) plus
    /// `allAppsVisible`/`provisioningAllowed`. App Store Connect answers `200`
    /// with the updated resource; the body is discarded (any 2xx is success).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn update_user(
        &self,
        id: &str,
        roles: &[String],
        all_apps_visible: bool,
        provisioning_allowed: bool,
    ) -> Result<(), StackError> {
        let url = format!("{}/v1/users/{id}", self.base_url);
        let request_body = json!({
            "data": {
                "type": "users",
                "id": id,
                "attributes": {
                    "roles": roles,
                    "allAppsVisible": all_apps_visible,
                    "provisioningAllowed": provisioning_allowed,
                }
            }
        });
        let token = self.auth.credential().await?;
        self.patch_no_content(&url, &token, &request_body).await
    }

    /// Lists the ids of the apps visible to the member `id`.
    ///
    /// `GET /v1/users/{id}/relationships/visibleApps?limit=200`, following
    /// `links.next` pagination until exhausted. The relationship endpoint returns
    /// JSON:API resource-identifier ("linkage") objects; only each app's `id` is
    /// collected. An empty relationship yields an empty vec.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_user_visible_apps(
        &self,
        id: &str,
    ) -> Result<Vec<String>, StackError> {
        let mut app_ids = Vec::new();
        let mut next_url = Some(format!(
            "{}/v1/users/{id}/relationships/visibleApps?limit=200",
            self.base_url
        ));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page: VisibleAppsLinkageResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("visible apps response: {e}")))?;
            app_ids.extend(page.data.into_iter().map(|linkage| linkage.id));

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(app_ids)
    }

    /// Replaces the full set of apps visible to the member `id` with `app_ids`.
    ///
    /// `PATCH /v1/users/{id}/relationships/visibleApps` with a JSON:API body of
    /// `apps` linkage objects — full-replace semantics, so an empty `app_ids`
    /// clears the member's visible apps. App Store Connect answers `204`; the
    /// (empty) body is discarded (any 2xx is success).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn update_user_visible_apps(
        &self,
        id: &str,
        app_ids: &[String],
    ) -> Result<(), StackError> {
        let url = format!("{}/v1/users/{id}/relationships/visibleApps", self.base_url);
        let data: Vec<serde_json::Value> = app_ids
            .iter()
            .map(|app_id| json!({ "type": "apps", "id": app_id }))
            .collect();
        let request_body = json!({ "data": data });
        let token = self.auth.credential().await?;
        self.patch_no_content(&url, &token, &request_body).await
    }

    /// Lists every registered device of the connected account, sorted by name.
    ///
    /// `GET /v1/devices?sort=name&limit=200`, following `links.next` pagination
    /// until exhausted (`limit` is the page size, not a cap on the total).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_devices(&self) -> Result<Vec<DeviceInfo>, StackError> {
        let mut devices = Vec::new();
        let mut next_url = Some(self.provisioning_url("/v1/devices?sort=name&limit=200"));

        while let Some(url) = next_url {
            let body = self.provisioning_get(&url).await?;
            let page: DevicesResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("devices response: {e}")))?;
            devices.extend(page.data.into_iter().map(DeviceResource::into_device_info));

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(devices)
    }

    /// Registers a new device with `name`, ASC `platform`, and `udid`.
    ///
    /// `POST /v1/devices` with a JSON:API body whose `attributes` carry
    /// `name`/`platform`/`udid`. `platform` is forwarded verbatim (App Store
    /// Connect validates the `BundleIdPlatform` enum). Returns the created device.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn create_device(
        &self,
        name: &str,
        platform: &str,
        udid: &str,
    ) -> Result<DeviceInfo, StackError> {
        let url = self.provisioning_url("/v1/devices");
        let request_body = json!({
            "data": {
                "type": "devices",
                "attributes": {
                    "name": name,
                    "platform": platform,
                    "udid": udid,
                }
            }
        });

        let response_body = self.provisioning_create(&url, &request_body).await?;
        let document: DeviceDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("device response: {e}")))?;
        Ok(document.data.into_device_info())
    }

    /// Updates the device `id`, sending only the attributes that are `Some`.
    ///
    /// `PATCH /v1/devices/{id}`. `name` renames the device; `status`
    /// (`"DISABLED"` removes it from the account, `"ENABLED"` re-enables it) is
    /// forwarded verbatim. Attributes left `None` are omitted entirely. Any 2xx →
    /// `Ok(())` (the response is discarded).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn update_device(
        &self,
        id: &str,
        name: Option<&str>,
        status: Option<&str>,
    ) -> Result<(), StackError> {
        let url = self.provisioning_url(&format!("/v1/devices/{id}"));

        let mut attributes = serde_json::Map::new();
        if let Some(value) = name {
            attributes.insert("name".into(), json!(value));
        }
        if let Some(value) = status {
            attributes.insert("status".into(), json!(value));
        }

        let request_body = json!({
            "data": {
                "type": "devices",
                "id": id,
                "attributes": attributes
            }
        });

        self.provisioning_update(&url, &request_body).await
    }

    /// Lists every bundle ID of the connected account, sorted by name.
    ///
    /// `GET /v1/bundleIds?sort=name&limit=200`, following `links.next` pagination
    /// until exhausted (`limit` is the page size, not a cap on the total).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_bundle_ids(&self) -> Result<Vec<BundleIdInfo>, StackError> {
        let mut bundle_ids = Vec::new();
        let mut next_url = Some(self.provisioning_url("/v1/bundleIds?sort=name&limit=200"));

        while let Some(url) = next_url {
            let body = self.provisioning_get(&url).await?;
            let page: BundleIdsResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("bundleIds response: {e}")))?;
            bundle_ids.extend(
                page.data
                    .into_iter()
                    .map(BundleIdResource::into_bundle_id_info),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(bundle_ids)
    }

    /// Registers a new bundle ID with `identifier`, `name`, and ASC `platform`.
    ///
    /// `POST /v1/bundleIds` with a JSON:API body whose `attributes` carry
    /// `name`/`platform`/`identifier`. `platform` is forwarded verbatim (App Store
    /// Connect validates the `BundleIdPlatform` enum). Returns the created bundle
    /// ID.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn create_bundle_id(
        &self,
        identifier: &str,
        name: &str,
        platform: &str,
    ) -> Result<BundleIdInfo, StackError> {
        let url = self.provisioning_url("/v1/bundleIds");
        let request_body = json!({
            "data": {
                "type": "bundleIds",
                "attributes": {
                    "name": name,
                    "platform": platform,
                    "identifier": identifier,
                }
            }
        });

        let response_body = self.provisioning_create(&url, &request_body).await?;
        let document: BundleIdDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("bundleId response: {e}")))?;
        Ok(document.data.into_bundle_id_info())
    }

    /// Renames the bundle ID `id` (only `name` is mutable).
    ///
    /// `PATCH /v1/bundleIds/{id}` with a JSON:API body carrying only the `name`
    /// attribute. Any 2xx → `Ok(())` (the response is discarded).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn update_bundle_id(&self, id: &str, name: &str) -> Result<(), StackError> {
        self.auth
            .require_api_key(ApiKeyOnly::BundleIdRenameOrDelete)?;
        let url = format!("{}/v1/bundleIds/{id}", self.base_url);
        let token = self.auth.credential().await?;
        let request_body = json!({
            "data": {
                "type": "bundleIds",
                "id": id,
                "attributes": { "name": name }
            }
        });

        self.patch_no_content(&url, &token, &request_body).await
    }

    /// Deletes the bundle ID `id`.
    ///
    /// `DELETE /v1/bundleIds/{id}`. Any 2xx → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn delete_bundle_id(&self, id: &str) -> Result<(), StackError> {
        self.auth
            .require_api_key(ApiKeyOnly::BundleIdRenameOrDelete)?;
        let url = format!("{}/v1/bundleIds/{id}", self.base_url);
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.delete(&url).authorize(&token))
            .await?;
        if status.is_success() {
            return Ok(());
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Lists the capabilities enabled on `bundle_id`.
    ///
    /// `GET /v1/bundleIds/{bundleId}/bundleIdCapabilities`, following `links.next`
    /// pagination until exhausted. No `limit` query parameter is sent: the
    /// relationship endpoint rejects it with `PARAMETER_ERROR.ILLEGAL`. Resources
    /// whose `capabilityType` is missing or empty are skipped.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_bundle_id_capabilities(
        &self,
        bundle_id: &str,
    ) -> Result<Vec<BundleIdCapabilityInfo>, StackError> {
        let mut capabilities = Vec::new();
        // NB: no `limit` param — the relationship endpoint rejects it.
        let mut next_url =
            Some(self.provisioning_url(&format!("/v1/bundleIds/{bundle_id}/bundleIdCapabilities")));

        while let Some(url) = next_url {
            let body = self.provisioning_get(&url).await?;
            let page: BundleIdCapabilitiesResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("bundleIdCapabilities response: {e}")))?;
            capabilities.extend(
                page.data
                    .into_iter()
                    .filter_map(BundleIdCapabilityResource::into_capability_info),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(capabilities)
    }

    /// Enables `capability_type` on `bundle_id`, returning the created capability.
    ///
    /// `POST /v1/bundleIdCapabilities` with a JSON:API body whose `attributes`
    /// carry the raw `capabilityType` string and whose `relationships.bundleId`
    /// points at `bundle_id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn enable_capability(
        &self,
        bundle_id: &str,
        capability_type: &str,
    ) -> Result<BundleIdCapabilityInfo, StackError> {
        let url = self.provisioning_url("/v1/bundleIdCapabilities");
        let request_body = json!({
            "data": {
                "type": "bundleIdCapabilities",
                "attributes": { "capabilityType": capability_type },
                "relationships": {
                    "bundleId": {
                        "data": { "type": "bundleIds", "id": bundle_id }
                    }
                }
            }
        });

        let response_body = self.provisioning_create(&url, &request_body).await?;
        let document: BundleIdCapabilityDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("bundleIdCapability response: {e}")))?;
        document.data.into_capability_info().ok_or_else(|| {
            StackError::decode("bundleIdCapability response: missing capabilityType".to_string())
        })
    }

    /// Disables the capability `capability_id`.
    ///
    /// `DELETE /v1/bundleIdCapabilities/{capabilityId}`. Any 2xx → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn disable_capability(&self, capability_id: &str) -> Result<(), StackError> {
        let url = self.provisioning_url(&format!("/v1/bundleIdCapabilities/{capability_id}"));
        self.provisioning_delete(&url).await
    }

    /// Lists every certificate of the connected account, sorted by display name.
    ///
    /// `GET /v1/certificates?sort=displayName&limit=200`, following `links.next`
    /// pagination until exhausted (`limit` is the page size, not a cap on the
    /// total). The list omits certificate content, so every entry's
    /// `certificate_content` is `None`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_certificates(&self) -> Result<Vec<CertificateInfo>, StackError> {
        let mut certificates = Vec::new();
        let mut next_url =
            Some(self.provisioning_url("/v1/certificates?sort=displayName&limit=200"));

        while let Some(url) = next_url {
            let body = self.provisioning_get(&url).await?;
            let page: CertificatesResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("certificates response: {e}")))?;
            certificates.extend(
                page.data
                    .into_iter()
                    .map(CertificateResource::into_certificate_info),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(certificates)
    }

    /// Fetches the base64 `certificateContent` of the certificate `id`.
    ///
    /// `GET /v1/certificates/{id}?fields[certificates]=certificateContent,...`,
    /// requesting the content field explicitly (the list omits it). Returns
    /// `None` when the attribute is absent.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_certificate_content(
        &self,
        id: &str,
    ) -> Result<Option<String>, StackError> {
        let url = self.provisioning_url(&format!(
            "/v1/certificates/{id}?fields[certificates]=certificateContent,displayName,name,certificateType,platform,serialNumber,expirationDate,activated"
        ));
        let body = self.provisioning_get(&url).await?;
        let document: CertificateDocument = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("certificate response: {e}")))?;
        Ok(document.data.attributes.certificate_content)
    }

    /// Creates a certificate from `csr_content` of `certificate_type`, optionally
    /// related to a Pass Type ID or an Apple Pay merchant ID.
    ///
    /// `POST /v1/certificates` with a JSON:API body whose `attributes` carry the
    /// raw `csrContent`/`certificateType`. When `pass_type_id` is `Some` and
    /// non-empty it is attached as the `passTypeId` relationship; otherwise when
    /// `merchant_id` is `Some` and non-empty it is attached as the `merchantId`
    /// relationship; otherwise no `relationships` object is sent. The response
    /// carries the created certificate including its `certificateContent`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn create_certificate(
        &self,
        csr_content: &str,
        certificate_type: &str,
        pass_type_id: Option<&str>,
        merchant_id: Option<&str>,
    ) -> Result<CertificateInfo, StackError> {
        let url = self.provisioning_url("/v1/certificates");

        let mut data = json!({
            "type": "certificates",
            "attributes": {
                "csrContent": csr_content,
                "certificateType": certificate_type,
            }
        });

        // passTypeId wins over merchantId; empty strings are treated as absent.
        if let Some(id) = pass_type_id.filter(|v| !v.is_empty()) {
            data["relationships"] = json!({
                "passTypeId": { "data": { "type": "passTypeIds", "id": id } }
            });
        } else if let Some(id) = merchant_id.filter(|v| !v.is_empty()) {
            data["relationships"] = json!({
                "merchantId": { "data": { "type": "merchantIds", "id": id } }
            });
        }

        let request_body = json!({ "data": data });

        let response_body = self.provisioning_create(&url, &request_body).await?;
        let document: CertificateDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("certificate response: {e}")))?;
        Ok(document.data.into_certificate_info())
    }

    /// Revokes (deletes) the certificate `id`.
    ///
    /// `DELETE /v1/certificates/{id}`. Any 2xx → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn revoke_certificate(&self, id: &str) -> Result<(), StackError> {
        let url = self.provisioning_url(&format!("/v1/certificates/{id}"));
        self.provisioning_delete(&url).await
    }

    /// Lists every provisioning profile of the connected account, sorted by
    /// name.
    ///
    /// `GET /v1/profiles?sort=name&limit=200&include=bundleId`, following
    /// `links.next` pagination until exhausted (`limit` is the page size, not a
    /// cap on the total). Each page's `included[]` carries the referenced
    /// `bundleIds`; a profile's `bundle_id` is resolved to the referenced bundle
    /// ID's `identifier` (per-page — each page's `included[]` covers that page's
    /// profiles). The list omits profile content, so every entry's
    /// `profile_content` is `None`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_profiles(&self) -> Result<Vec<ProvisioningProfileInfo>, StackError> {
        let mut profiles = Vec::new();
        let mut next_url =
            Some(self.provisioning_url("/v1/profiles?sort=name&limit=200&include=bundleId"));

        while let Some(url) = next_url {
            let body = self.provisioning_get(&url).await?;
            let page: ProfilesResponse = serde_json::from_str(&body)
                .map_err(|e| StackError::decode(format!("profiles response: {e}")))?;

            // Index this page's included bundleIds by id → identifier, then map
            // each profile resolving its bundle identifier via the relationship.
            let bundle_ids: HashMap<String, Option<String>> = page
                .included
                .into_iter()
                .filter_map(|inc| match inc {
                    ProfileIncluded::BundleIds { id, attributes } => {
                        Some((id, attributes.identifier))
                    }
                    ProfileIncluded::Other => None,
                })
                .collect();

            profiles.extend(
                page.data
                    .into_iter()
                    .map(|p| p.into_profile_info(&bundle_ids)),
            );

            // `links.next` is an absolute URL; follow it verbatim until absent.
            next_url = page.links.next.filter(|u| !u.is_empty());
        }

        Ok(profiles)
    }

    /// Creates a provisioning profile from `name`, `profile_type`, the bundle ID
    /// `bundle_id_id`, the signing `certificate_ids`, and the `device_ids`.
    ///
    /// `POST /v1/profiles` with a JSON:API body whose `attributes` carry
    /// `name`/`profileType` (the raw `profileType` is forwarded verbatim) and
    /// whose `relationships` always carry `bundleId` (to-one) and `certificates`
    /// (to-many, even when empty). The `devices` relationship is attached only
    /// when `device_ids` is non-empty; it is omitted entirely otherwise (App
    /// Store Connect rejects an empty `devices` array for non-development
    /// profiles). The response carries the created profile including its
    /// `profileContent`. The created profile's `bundle_id` is left `None` (the
    /// host does not resolve it on create).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn create_profile(
        &self,
        name: &str,
        profile_type: &str,
        bundle_id_id: &str,
        certificate_ids: &[String],
        device_ids: &[String],
    ) -> Result<ProvisioningProfileInfo, StackError> {
        let url = self.provisioning_url("/v1/profiles");

        let certificates: Vec<serde_json::Value> = certificate_ids
            .iter()
            .map(|id| json!({ "type": "certificates", "id": id }))
            .collect();

        let mut relationships = json!({
            "bundleId": {
                "data": { "type": "bundleIds", "id": bundle_id_id }
            },
            // certificates is ALWAYS sent, even when the list is empty.
            "certificates": { "data": certificates }
        });

        // devices is OMITTED entirely when there are no device ids.
        if !device_ids.is_empty() {
            let devices: Vec<serde_json::Value> = device_ids
                .iter()
                .map(|id| json!({ "type": "devices", "id": id }))
                .collect();
            relationships["devices"] = json!({ "data": devices });
        }

        let request_body = json!({
            "data": {
                "type": "profiles",
                "attributes": {
                    "name": name,
                    "profileType": profile_type,
                },
                "relationships": relationships
            }
        });

        let response_body = self.provisioning_create(&url, &request_body).await?;
        let document: ProfileDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("profile response: {e}")))?;
        // The create path does not resolve the bundle identifier; pass an empty
        // index so `bundle_id` is `None`.
        Ok(document.data.into_profile_info(&HashMap::new()))
    }

    /// Deletes the profile `id`.
    ///
    /// `DELETE /v1/profiles/{id}`. Any 2xx → `Ok(())`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn delete_profile(&self, id: &str) -> Result<(), StackError> {
        let url = self.provisioning_url(&format!("/v1/profiles/{id}"));
        self.provisioning_delete(&url).await
    }

    /// Fetches the base64 `profileContent` of the profile `id`.
    ///
    /// `GET /v1/profiles/{id}?fields[profiles]=profileContent,...`, requesting the
    /// content field explicitly (the list omits it). Returns `None` when the
    /// attribute is absent.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_profile_content(
        &self,
        id: &str,
    ) -> Result<Option<String>, StackError> {
        let url = self.provisioning_url(&format!(
            "/v1/profiles/{id}?fields[profiles]=profileContent,name,profileType,platform,profileState,uuid,createdDate,expirationDate"
        ));
        let body = self.provisioning_get(&url).await?;
        let document: ProfileDocument = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("profile response: {e}")))?;
        Ok(document.data.attributes.profile_content)
    }

    async fn patch_no_content(
        &self,
        url: &str,
        token: &RequestAuth,
        request_body: &serde_json::Value,
    ) -> Result<(), StackError> {
        let (status, body) = self
            .send_and_read(self.http.patch(url).authorize(token).json(request_body))
            .await?;
        if status.is_success() {
            return Ok(());
        }

        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(StackError::Http {
            status: status.as_u16(),
            message: body,
        })
    }

    /// Authenticated `GET` of one JSON:API page, returning the raw body or mapping
    /// the failure: non-2xx → [`StackError::Http`], transport → [`StackError::Network`].
    /// Creates an analytics report request for `app_id` with the given
    /// `access_type` (the raw ASC value — `ONGOING` / `ONE_TIME_SNAPSHOT` —
    /// passed through verbatim).
    ///
    /// `POST /v1/analyticsReportRequests` with a JSON:API body carrying
    /// `accessType` and the `app` relationship. Success is any 2xx (`201
    /// Created`); the returned single-resource document is mapped into an
    /// [`AnalyticsReportRequest`].
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub(crate) async fn create_analytics_report_request(
        &self,
        app_id: &str,
        access_type: &str,
    ) -> Result<AnalyticsReportRequest, StackError> {
        self.auth.require_api_key(ApiKeyOnly::AnalyticsReports)?;
        let url = format!("{}/v1/analyticsReportRequests", self.base_url);
        let request_body = json!({
            "data": {
                "type": "analyticsReportRequests",
                "attributes": { "accessType": access_type },
                "relationships": {
                    "app": {
                        "data": { "type": "apps", "id": app_id }
                    }
                }
            }
        });

        let response_body = self.post_json_2xx(&url, &request_body).await?;
        let document: AnalyticsReportRequestDocument = serde_json::from_str(&response_body)
            .map_err(|e| StackError::decode(format!("analytics report request response: {e}")))?;
        Ok(document.data.into_request_info())
    }

    /// Fetches a SINGLE page of analytics report requests for `app_id`, returning
    /// the mapped requests plus an opaque `next_token`.
    ///
    /// When `page_token` is `Some(url)` the URL — a prior call's `next_token`,
    /// itself the JSON:API `links.next` (absolute, already encoding the cursor) —
    /// is fetched verbatim. Otherwise the first page is built from `app_id`,
    /// `limit`, and, when `filter_access_type` is `Some`, a `filter[accessType]`.
    /// `links.next` is NOT followed — its value is returned as `next_token`
    /// (`None` on the last page) for the caller to pass back.
    ///
    /// `GET /v1/apps/{app_id}/analyticsReportRequests`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub(crate) async fn fetch_analytics_report_requests_page(
        &self,
        app_id: &str,
        filter_access_type: Option<&str>,
        limit: u32,
        page_token: Option<&str>,
    ) -> Result<AnalyticsReportRequestsPage, StackError> {
        self.auth.require_api_key(ApiKeyOnly::AnalyticsReports)?;
        let url = match page_token {
            Some(token) => token.to_string(),
            None => {
                let mut url = format!(
                    "{}/v1/apps/{app_id}/analyticsReportRequests?limit={limit}",
                    self.base_url
                );
                if let Some(access_type) = filter_access_type {
                    url.push_str("&filter[accessType]=");
                    url.push_str(access_type);
                }
                url
            }
        };

        let body = self.get_page(&url).await?;
        let page: AnalyticsReportRequestsResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("analytics report requests response: {e}")))?;
        let requests = page
            .data
            .into_iter()
            .map(AnalyticsReportRequestResource::into_request_info)
            .collect();

        // `links.next` is the opaque token for the next page; `None` when absent.
        let next_token = page.links.next.filter(|u| !u.is_empty());
        Ok(AnalyticsReportRequestsPage {
            requests,
            next_token,
        })
    }

    /// Fetches a SINGLE page of the reports available under the report request
    /// `request_id`, returning the mapped reports plus an opaque `next_token`.
    ///
    /// The `page_token` / first-page / `next_token` semantics match
    /// [`Self::fetch_analytics_report_requests_page`]. When `filter_category` is
    /// `Some`, a `filter[category]` is applied to the first page.
    ///
    /// `GET /v1/analyticsReportRequests/{request_id}/reports`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub(crate) async fn fetch_analytics_reports_page(
        &self,
        request_id: &str,
        filter_category: Option<&str>,
        limit: u32,
        page_token: Option<&str>,
    ) -> Result<AnalyticsReportsPage, StackError> {
        self.auth.require_api_key(ApiKeyOnly::AnalyticsReports)?;
        let url = match page_token {
            Some(token) => token.to_string(),
            None => {
                let mut url = format!(
                    "{}/v1/analyticsReportRequests/{request_id}/reports?limit={limit}",
                    self.base_url
                );
                if let Some(category) = filter_category {
                    url.push_str("&filter[category]=");
                    url.push_str(category);
                }
                url
            }
        };

        let body = self.get_page(&url).await?;
        let page: AnalyticsReportsResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("analytics reports response: {e}")))?;
        let reports = page
            .data
            .into_iter()
            .map(AnalyticsReportResource::into_report_info)
            .collect();

        // `links.next` is the opaque token for the next page; `None` when absent.
        let next_token = page.links.next.filter(|u| !u.is_empty());
        Ok(AnalyticsReportsPage {
            reports,
            next_token,
        })
    }

    /// Fetches a SINGLE page of the instances of the report `report_id`, returning
    /// the mapped instances plus an opaque `next_token`.
    ///
    /// The `page_token` / first-page / `next_token` semantics match
    /// [`Self::fetch_analytics_report_requests_page`]. When `filter_granularity`
    /// is `Some`, a `filter[granularity]` is applied to the first page.
    ///
    /// `GET /v1/analyticsReports/{report_id}/instances`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub(crate) async fn fetch_analytics_report_instances_page(
        &self,
        report_id: &str,
        filter_granularity: Option<&str>,
        limit: u32,
        page_token: Option<&str>,
    ) -> Result<AnalyticsReportInstancesPage, StackError> {
        self.auth.require_api_key(ApiKeyOnly::AnalyticsReports)?;
        let url = match page_token {
            Some(token) => token.to_string(),
            None => {
                let mut url = format!(
                    "{}/v1/analyticsReports/{report_id}/instances?limit={limit}",
                    self.base_url
                );
                if let Some(granularity) = filter_granularity {
                    url.push_str("&filter[granularity]=");
                    url.push_str(granularity);
                }
                url
            }
        };

        let body = self.get_page(&url).await?;
        let page: AnalyticsReportInstancesResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("analytics report instances response: {e}")))?;
        let instances = page
            .data
            .into_iter()
            .map(AnalyticsReportInstanceResource::into_instance_info)
            .collect();

        // `links.next` is the opaque token for the next page; `None` when absent.
        let next_token = page.links.next.filter(|u| !u.is_empty());
        Ok(AnalyticsReportInstancesPage {
            instances,
            next_token,
        })
    }

    /// Fetches a SINGLE page of the segments of the report instance
    /// `instance_id`, returning the mapped segments plus an opaque `next_token`.
    ///
    /// The `page_token` / first-page / `next_token` semantics match
    /// [`Self::fetch_analytics_report_requests_page`] (there is no filter here).
    ///
    /// `GET /v1/analyticsReportInstances/{instance_id}/segments`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on malformed JSON, or [`StackError::Network`] on
    /// transport failure.
    pub(crate) async fn fetch_analytics_report_segments_page(
        &self,
        instance_id: &str,
        limit: u32,
        page_token: Option<&str>,
    ) -> Result<AnalyticsReportSegmentsPage, StackError> {
        self.auth.require_api_key(ApiKeyOnly::AnalyticsReports)?;
        let url = match page_token {
            Some(token) => token.to_string(),
            None => format!(
                "{}/v1/analyticsReportInstances/{instance_id}/segments?limit={limit}",
                self.base_url
            ),
        };

        let body = self.get_page(&url).await?;
        let page: AnalyticsReportSegmentsResponse = serde_json::from_str(&body)
            .map_err(|e| StackError::decode(format!("analytics report segments response: {e}")))?;
        let segments = page
            .data
            .into_iter()
            .map(AnalyticsReportSegmentResource::into_segment_info)
            .collect();

        // `links.next` is the opaque token for the next page; `None` when absent.
        let next_token = page.links.next.filter(|u| !u.is_empty());
        Ok(AnalyticsReportSegmentsPage {
            segments,
            next_token,
        })
    }

    /// Downloads the analytics segment at the pre-signed `url`, gunzips it, and
    /// parses the tab-delimited (TSV) payload into generic headers + rows.
    ///
    /// Special-cased vs. the JSON:API reads: `url` is a pre-signed download URL
    /// (Apple returns it on `analyticsReportSegments.attributes.url`), so NO
    /// bearer token is attached — sending an `Authorization` header can break the
    /// signature (mirrors the pre-signed upload in [`Self::send_upload`]).
    /// `max_bytes` bounds the transfer: if the response advertises a
    /// `Content-Length` over `max_bytes`, or the body grows past it while being
    /// read, the download is refused with [`StackError::Unsupported`] so the host
    /// can fetch such large segments via the URL directly. The gzip payload is
    /// inflated with [`flate2::read::GzDecoder`]; parsing is delegated to
    /// [`parse_analytics_tsv`].
    ///
    /// # Errors
    /// [`StackError::Unsupported`] when the segment exceeds `max_bytes`,
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// when the gzip payload cannot be inflated or is not valid UTF-8, or
    /// [`StackError::Network`] on transport failure.
    pub(crate) async fn download_analytics_segment(
        &self,
        url: &str,
        max_bytes: u64,
    ) -> Result<AnalyticsReportData, StackError> {
        self.auth.require_api_key(ApiKeyOnly::AnalyticsReports)?;
        if let Some(logger) = &self.debug_logger {
            // Redacted line only — the body is gzip-compressed binary, so routing
            // it through the pretty-JSON logger would dump garbage (see
            // `send_upload`).
            logger.log(format!(
                "[RustCore] → download {url} [max {max_bytes} bytes]"
            ));
        }

        // Pre-signed URL: deliberately NO `bearer_auth`. The host log line
        // carries the path only, never the signed query.
        let mut response = audit::scope::credential(
            NetworkAuditCredentialKind::Unauthenticated,
            send_unbuffered(self.presigned_http.get(url), |_| {}),
        )
        .await?;
        let status = response.status();

        if let Some(logger) = &self.debug_logger {
            // Status only — the compressed body is not worth printing.
            logger.log(render_response(status, ""));
        }

        // Refuse early when the server advertises a size over the cap.
        if let Some(len) = response.content_length() {
            if len > max_bytes {
                return Err(StackError::unsupported(
                    "analytics segment exceeds max_bytes; download via URL directly",
                ));
            }
        }

        if !status.is_success() {
            let body = response.text().await?;
            if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: body,
            });
        }

        // Stream the body, enforcing `max_bytes` as we go so a missing/under-
        // reported `Content-Length` cannot make us buffer an unbounded response.
        let mut compressed: Vec<u8> = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if compressed.len() as u64 + chunk.len() as u64 > max_bytes {
                return Err(StackError::unsupported(
                    "analytics segment exceeds max_bytes; download via URL directly",
                ));
            }
            compressed.extend_from_slice(&chunk);
        }

        // Gunzip → UTF-8 text. A corrupt gzip stream or non-UTF-8 payload is a
        // decode error, not a transport error.
        let mut decoder = GzDecoder::new(&compressed[..]);
        let mut text = String::new();
        decoder
            .read_to_string(&mut text)
            .map_err(|e| StackError::decode(format!("analytics segment gunzip: {e}")))?;

        Ok(parse_analytics_tsv(&text))
    }

    async fn get_page(&self, url: &str) -> Result<String, StackError> {
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.get(url).authorize(&token))
            .await?;
        if !status.is_success() {
            if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
                return Err(err);
            }
            return Err(StackError::Http {
                status: status.as_u16(),
                message: body,
            });
        }
        Ok(body)
    }
}

/// TestFlight tester feedback (see [`beta_feedback`] for the wire shapes). On
/// the same paths with an API key and, through iris, with a web session.
impl AppStoreClient {
    /// Lists the screenshot feedback of `app_id`, newest first, at most
    /// `limit`.
    ///
    /// `GET /v1/apps/{app_id}/betaFeedbackScreenshotSubmissions\
    /// ?include=build,tester&sort=-createdDate&limit={min(limit, 200)}`,
    /// following `links.next` until `limit` submissions are read. `limit` `0`
    /// returns an empty list without a request.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx page, [`StackError::Decode`]
    /// on a body that is not a JSON:API document, or [`StackError::Network`]
    /// on transport failure.
    pub(crate) async fn fetch_screenshot_feedback(
        &self,
        app_id: &str,
        limit: u32,
    ) -> Result<Vec<BetaScreenshotFeedbackInfo>, StackError> {
        self.fetch_feedback(
            app_id,
            FeedbackKind::Screenshot,
            limit,
            beta_feedback::parse_screenshot_page,
        )
        .await
    }

    /// Lists the crash feedback of `app_id`, newest first, at most `limit`.
    /// `GET /v1/apps/{app_id}/betaFeedbackCrashSubmissions` with the same query
    /// and paging as [`Self::fetch_screenshot_feedback`].
    ///
    /// # Errors
    /// As [`Self::fetch_screenshot_feedback`].
    pub(crate) async fn fetch_crash_feedback(
        &self,
        app_id: &str,
        limit: u32,
    ) -> Result<Vec<BetaFeedbackInfo>, StackError> {
        self.fetch_feedback(
            app_id,
            FeedbackKind::Crash,
            limit,
            beta_feedback::parse_crash_page,
        )
        .await
    }

    async fn fetch_feedback<T>(
        &self,
        app_id: &str,
        kind: FeedbackKind,
        limit: u32,
        parse: fn(&str) -> Result<FeedbackPage<T>, StackError>,
    ) -> Result<Vec<T>, StackError> {
        let wanted = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut items = Vec::new();
        let mut next_url = (wanted > 0)
            .then(|| beta_feedback::first_page_url(&self.base_url, app_id, kind, limit));

        while let Some(url) = next_url {
            let body = self.get_page(&url).await?;
            let page = parse(&body)?;
            items.extend(page.items);
            // `links.next` is an absolute URL; follow it verbatim until absent
            // or until enough submissions are read.
            next_url = page.next.filter(|_| items.len() < wanted);
        }

        items.truncate(wanted);
        Ok(items)
    }

    /// The crash log text of the crash feedback `submission_id`, `None` when
    /// the log has no text.
    ///
    /// `GET /v1/betaFeedbackCrashSubmissions/{submission_id}/crashLog`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] on a pending-agreements 403,
    /// [`StackError::Http`] on any other non-2xx response, [`StackError::Decode`]
    /// on malformed JSON, or [`StackError::Network`] on transport failure.
    pub(crate) async fn fetch_crash_log(
        &self,
        submission_id: &str,
    ) -> Result<Option<String>, StackError> {
        let url = format!(
            "{}/v1/{}/{submission_id}/crashLog",
            self.base_url,
            FeedbackKind::Crash.resource_type()
        );
        let body = self.get_page(&url).await?;
        beta_feedback::parse_crash_log(&body)
    }

    /// Deletes the screenshot feedback `submission_id`:
    /// `DELETE /v1/betaFeedbackScreenshotSubmissions/{submission_id}`.
    ///
    /// # Errors
    /// As [`Self::delete_beta_group`].
    pub(crate) async fn delete_screenshot_feedback(
        &self,
        submission_id: &str,
    ) -> Result<(), StackError> {
        self.delete_feedback(FeedbackKind::Screenshot, submission_id)
            .await
    }

    /// Deletes the crash feedback `submission_id`:
    /// `DELETE /v1/betaFeedbackCrashSubmissions/{submission_id}`.
    ///
    /// # Errors
    /// As [`Self::delete_beta_group`].
    pub(crate) async fn delete_crash_feedback(
        &self,
        submission_id: &str,
    ) -> Result<(), StackError> {
        self.delete_feedback(FeedbackKind::Crash, submission_id)
            .await
    }

    async fn delete_feedback(
        &self,
        kind: FeedbackKind,
        submission_id: &str,
    ) -> Result<(), StackError> {
        let url = format!(
            "{}/v1/{}/{submission_id}",
            self.base_url,
            kind.resource_type()
        );
        let token = self.auth.credential().await?;
        let (status, body) = self
            .send_and_read(self.http.delete(&url).authorize(&token))
            .await?;
        success_body(status, body).map(|_| ())
    }
}

/// App Store Connect webhooks (see [`webhooks`] for the wire shapes). API key
/// only: with a web session every call fails with [`StackError::Unsupported`]
/// before any request ([`ApiKeyOnly::Webhooks`]).
impl AppStoreClient {
    /// Sends one webhook request with the API key and returns the body of a
    /// 2xx.
    ///
    /// # Errors
    /// [`StackError::Unsupported`] with a web session (no request);
    /// [`StackError::PendingAgreements`] on a pending-agreements 403;
    /// [`StackError::Webhook`] on the failures [`webhooks::error_for`] types
    /// (409 too many webhooks / invalid attribute, 401, 403, 404, 429, 5xx);
    /// [`StackError::Http`] on any other non-2xx; [`StackError::Network`] on
    /// transport failure.
    async fn webhook_call(
        &self,
        method: reqwest::Method,
        url: &str,
        request_body: Option<&serde_json::Value>,
    ) -> Result<String, StackError> {
        self.auth.require_api_key(ApiKeyOnly::Webhooks)?;
        let token = self.auth.credential().await?;
        let mut builder = self.http.request(method, url).authorize(&token);
        if let Some(request_body) = request_body {
            builder = builder.json(request_body);
        }
        let (status, body) = self.send_and_read(builder).await?;
        if status.is_success() {
            return Ok(body);
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(webhooks::error_for(status.as_u16(), body))
    }

    /// Lists every webhook of `app_id`: `GET /v1/apps/{app_id}/webhooks`,
    /// following `links.next` until exhausted.
    ///
    /// # Errors
    /// As [`Self::webhook_call`], plus [`StackError::Decode`] on a body that
    /// is not a JSON:API document.
    pub(crate) async fn fetch_webhooks(
        &self,
        app_id: &str,
    ) -> Result<Vec<WebhookInfo>, StackError> {
        let mut items = Vec::new();
        let mut next_url = Some(webhooks::app_webhooks_url(&self.base_url, app_id));
        while let Some(url) = next_url {
            let body = self.webhook_call(reqwest::Method::GET, &url, None).await?;
            let page = webhooks::parse_webhooks_page(&body, app_id)?;
            items.extend(page.items);
            next_url = page.next;
        }
        Ok(items)
    }

    /// Reads one webhook: `GET /v1/webhooks/{webhook_id}`.
    ///
    /// # Errors
    /// As [`Self::fetch_webhooks`].
    pub(crate) async fn fetch_webhook(&self, webhook_id: &str) -> Result<WebhookInfo, StackError> {
        let url = webhooks::webhook_url(&self.base_url, webhook_id);
        let body = self.webhook_call(reqwest::Method::GET, &url, None).await?;
        webhooks::parse_webhook(&body, None)
    }

    /// Creates a webhook: `POST /v1/webhooks` with every attribute and the
    /// `app` relationship. The answer omits the secret and the app, so the
    /// returned record's `app_id` is `create.app_id`.
    ///
    /// # Errors
    /// As [`Self::fetch_webhooks`].
    pub(crate) async fn create_webhook(
        &self,
        create: &WebhookCreate,
    ) -> Result<WebhookInfo, StackError> {
        let url = format!("{}/v1/webhooks", self.base_url);
        let request_body = webhooks::create_body(create);
        let body = self
            .webhook_call(reqwest::Method::POST, &url, Some(&request_body))
            .await?;
        webhooks::parse_webhook(&body, Some(&create.app_id))
    }

    /// Changes the attributes `update` sets: `PATCH /v1/webhooks/{webhook_id}`.
    /// An empty `update` sends nothing and reads the webhook instead
    /// ([`Self::fetch_webhook`]).
    ///
    /// # Errors
    /// As [`Self::fetch_webhooks`].
    pub(crate) async fn update_webhook(
        &self,
        webhook_id: &str,
        update: &WebhookUpdate,
    ) -> Result<WebhookInfo, StackError> {
        if update.is_empty() {
            return self.fetch_webhook(webhook_id).await;
        }
        let url = webhooks::webhook_url(&self.base_url, webhook_id);
        let request_body = webhooks::update_body(webhook_id, update);
        let body = self
            .webhook_call(reqwest::Method::PATCH, &url, Some(&request_body))
            .await?;
        webhooks::parse_webhook(&body, None)
    }

    /// Deletes a webhook: `DELETE /v1/webhooks/{webhook_id}`.
    ///
    /// # Errors
    /// As [`Self::webhook_call`].
    pub(crate) async fn delete_webhook(&self, webhook_id: &str) -> Result<(), StackError> {
        let url = webhooks::webhook_url(&self.base_url, webhook_id);
        self.webhook_call(reqwest::Method::DELETE, &url, None)
            .await
            .map(|_| ())
    }

    /// Sends a test event to a webhook: `POST /v1/webhookPings`. Returns the
    /// ping's id. App Store Connect accepts a ping to a disabled webhook and
    /// drops it.
    ///
    /// # Errors
    /// As [`Self::fetch_webhooks`].
    pub(crate) async fn ping_webhook(&self, webhook_id: &str) -> Result<String, StackError> {
        let url = format!("{}/v1/webhookPings", self.base_url);
        let request_body = webhooks::ping_body(webhook_id);
        let body = self
            .webhook_call(reqwest::Method::POST, &url, Some(&request_body))
            .await?;
        webhooks::parse_created_id(&body, "webhook ping")
    }

    /// Lists the deliveries of a webhook created at or after `created_since`
    /// (ISO8601 date or date-time), at most `limit`, in App Store Connect's
    /// order: `GET /v1/webhooks/{id}/deliveries\
    /// ?filter[createdDateGreaterThanOrEqualTo]=…&limit={min(limit, 200)}`,
    /// following `links.next` until `limit` deliveries are read. `limit` `0`
    /// returns an empty list without a request.
    ///
    /// # Errors
    /// As [`Self::fetch_webhooks`]; a malformed `created_since` is App Store
    /// Connect's 400 ([`StackError::Http`]).
    pub(crate) async fn fetch_webhook_deliveries(
        &self,
        webhook_id: &str,
        created_since: &str,
        limit: u32,
    ) -> Result<Vec<WebhookDeliveryInfo>, StackError> {
        let wanted = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut items = Vec::new();
        let mut next_url = (wanted > 0).then(|| {
            webhooks::deliveries_first_page_url(&self.base_url, webhook_id, created_since, limit)
        });
        while let Some(url) = next_url {
            let body = self.webhook_call(reqwest::Method::GET, &url, None).await?;
            let page = webhooks::parse_deliveries_page(&body)?;
            items.extend(page.items);
            next_url = page.next.filter(|_| items.len() < wanted);
        }
        items.truncate(wanted);
        Ok(items)
    }

    /// Resends a delivery: `POST /v1/webhookDeliveries` naming it as the
    /// `template`. Returns the new delivery record.
    ///
    /// # Errors
    /// As [`Self::fetch_webhooks`].
    pub(crate) async fn redeliver_webhook_delivery(
        &self,
        delivery_id: &str,
    ) -> Result<WebhookDeliveryInfo, StackError> {
        let url = format!("{}/v1/webhookDeliveries", self.base_url);
        let request_body = webhooks::redeliver_body(delivery_id);
        let body = self
            .webhook_call(reqwest::Method::POST, &url, Some(&request_body))
            .await?;
        webhooks::parse_delivery(&body)
    }

    /// Reads a build upload: `GET /v1/buildUploads/{build_upload_id}`.
    ///
    /// # Errors
    /// As [`Self::fetch_webhooks`].
    pub(crate) async fn fetch_build_upload(
        &self,
        build_upload_id: &str,
    ) -> Result<BuildUploadInfo, StackError> {
        let url = webhooks::build_upload_url(&self.base_url, build_upload_id);
        let body = self.webhook_call(reqwest::Method::GET, &url, None).await?;
        webhooks::parse_build_upload(&body)
    }
}

/// An app's App Store Server Notifications URLs (see [`server_notifications`]
/// for the wire shapes). API key only: with a web session every call fails
/// with [`StackError::Unsupported`] before any request
/// ([`ApiKeyOnly::ServerNotificationUrls`]).
impl AppStoreClient {
    /// Sends one `apps` request with the API key and returns the body of a
    /// 2xx. `sent_urls` are redacted from any error message.
    ///
    /// # Errors
    /// [`StackError::Unsupported`] with a web session (no request);
    /// [`StackError::PendingAgreements`] on a pending-agreements 403;
    /// [`StackError::Webhook`] on the failures
    /// [`server_notifications::error_for`] types (409 attribute error / 422
    /// invalid attribute, 401, 403, 404, 429, 5xx); [`StackError::Http`] on
    /// any other non-2xx; [`StackError::Network`] on transport failure.
    async fn server_notification_call(
        &self,
        method: reqwest::Method,
        url: &str,
        request_body: Option<&serde_json::Value>,
        sent_urls: &[&str],
    ) -> Result<String, StackError> {
        self.auth
            .require_api_key(ApiKeyOnly::ServerNotificationUrls)?;
        let token = self.auth.credential().await?;
        let mut builder = self.http.request(method, url).authorize(&token);
        if let Some(request_body) = request_body {
            builder = builder.json(request_body);
        }
        let (status, body) = self.send_and_read(builder).await?;
        if status.is_success() {
            return Ok(body);
        }
        if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
            return Err(err);
        }
        Err(server_notifications::error_for(
            status.as_u16(),
            body,
            sent_urls,
        ))
    }

    /// Reads an app's App Store Server Notifications URLs:
    /// `GET /v1/apps/{app_id}?fields[apps]=subscriptionStatusUrl,…`.
    ///
    /// # Errors
    /// As [`Self::server_notification_call`], plus [`StackError::Decode`] on
    /// a body that is not an `apps` document.
    pub(crate) async fn fetch_server_notification_urls(
        &self,
        app_id: &str,
    ) -> Result<AppServerNotificationUrls, StackError> {
        let url = server_notifications::read_url(&self.base_url, app_id);
        let body = self
            .server_notification_call(reqwest::Method::GET, &url, None, &[])
            .await?;
        server_notifications::parse_urls(&body)
    }

    /// Changes the server-notification attributes `update` changes:
    /// `PATCH /v1/apps/{app_id}`, a cleared attribute sent as `null`. An
    /// empty `update` sends nothing and reads the URLs instead
    /// ([`Self::fetch_server_notification_urls`]).
    ///
    /// # Errors
    /// As [`Self::fetch_server_notification_urls`].
    pub(crate) async fn update_server_notification_urls(
        &self,
        app_id: &str,
        update: &AppServerNotificationUrlsUpdate,
    ) -> Result<AppServerNotificationUrls, StackError> {
        if update.is_empty() {
            return self.fetch_server_notification_urls(app_id).await;
        }
        let url = server_notifications::update_url(&self.base_url, app_id);
        let request_body = server_notifications::update_body(app_id, update);
        let body = self
            .server_notification_call(
                reqwest::Method::PATCH,
                &url,
                Some(&request_body),
                &update.set_urls(),
            )
            .await?;
        server_notifications::parse_urls(&body)
    }
}

/// Computes the MD5 of `data`, returning it as a lowercase hex string. Used as
/// the `sourceFileChecksum` when committing an uploaded screenshot. The 16-byte
/// digest is hex-encoded inline (`{:02x}`) to avoid pulling in a hex crate.
fn md5_hex(data: &[u8]) -> String {
    let digest = Md5::digest(data);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        // Writing into a `String` is infallible, so the `Result` is discarded.
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// The body of a 2xx, else the failure: a pending-agreements 403 →
/// [`StackError::PendingAgreements`], anything else → [`StackError::Http`]
/// (the mapping every provisioning call uses).
fn success_body(status: reqwest::StatusCode, body: String) -> Result<String, StackError> {
    if status.is_success() {
        return Ok(body);
    }
    if let Some(err) = pending_agreements_error(status.as_u16(), &body) {
        return Err(err);
    }
    Err(StackError::Http {
        status: status.as_u16(),
        message: body,
    })
}

/// Detects an App Store Connect "pending agreements" 403 from a non-2xx
/// response. Returns `Some(StackError::PendingAgreements)` when `status` is 403
/// and `body` mentions an agreement/pending; otherwise `None` so the caller
/// applies its normal mapping.
fn pending_agreements_error(status: u16, body: &str) -> Option<StackError> {
    if status == 403 {
        let lowered = body.to_lowercase();
        if lowered.contains("agreement") || lowered.contains("pending") {
            return Some(StackError::pending_agreements(
                "App Store Connect has pending agreements; accept them in the \
                 developer portal before connecting",
            ));
        }
    }
    None
}

/// Maps a non-success `validate` response. A 403 whose body mentions pending
/// agreements becomes a typed [`StackError::PendingAgreements`]; any other
/// failure becomes [`StackError::Auth`].
fn map_error_response(status: u16, body: &str) -> StackError {
    if let Some(err) = pending_agreements_error(status, body) {
        return err;
    }
    StackError::auth(format!("validation failed ({status}): {body}"))
}

/// Parses the tab-delimited (TSV) body of a downloaded analytics segment into a
/// generic [`AnalyticsReportData`]: the first non-empty line is the header row
/// (split on `\t`), and every subsequent non-empty line is a data row (also split
/// on `\t`). Blank lines are skipped so a trailing newline does not yield an
/// empty row; `\r` is already stripped by [`str::lines`]. The core does no typed
/// per-report parsing — the host interprets the columns.
fn parse_analytics_tsv(text: &str) -> AnalyticsReportData {
    let mut lines = text.lines().filter(|line| !line.is_empty());
    let headers = lines
        .next()
        .map(|line| line.split('\t').map(str::to_string).collect())
        .unwrap_or_default();
    let rows: Vec<Vec<String>> = lines
        .map(|line| line.split('\t').map(str::to_string).collect())
        .collect();
    let row_count = rows.len() as u32;
    AnalyticsReportData {
        headers,
        rows,
        row_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const PRIVATE_P8: &[u8] = include_bytes!("../../../tests/fixtures/test_ec_private.p8");

    /// The client every test uses: an API-key client, or, when
    /// `STACK_CORE_TEST_APPSTORE_AUTH=session` is set, an Apple ID web session
    /// client on the same mock server (team already selected, refreshed
    /// sessions discarded). Running the suite with the variable set replays
    /// every client test in session mode (`just test-session-mode`); the tests
    /// that only hold for one mode are listed in that recipe.
    fn client(base_url: String) -> AppStoreClient {
        if std::env::var("STACK_CORE_TEST_APPSTORE_AUTH").as_deref() == Ok("session") {
            return session_mode::client_on(&base_url, Some(session_mode::TEAM), noop_store());
        }
        api_key_client(base_url)
    }

    /// An API-key client whatever the environment says.
    fn api_key_client(base_url: String) -> AppStoreClient {
        let auth = AppStoreAuthenticator::new(
            crate::auth::es256::KeyScope::from_issuer_id(Some("issuer")),
            "kid".into(),
            PRIVATE_P8.to_vec(),
        );
        AppStoreClient::with_base_url(auth, base_url)
    }

    fn noop_store() -> Arc<session_mode::RecordingStore> {
        Arc::new(session_mode::RecordingStore::default())
    }

    /// Matchers for the provisioning tests that hold in both auth modes: with
    /// an API key a read is a `GET` with its query in the URL; with a session
    /// (`STACK_CORE_TEST_APPSTORE_AUTH=session`) it is spaceship's proxied
    /// `POST` with `X-HTTP-Method-Override` and the query in the JSON body's
    /// `urlEncodedQueryParams` (see `auth::apple_session::portal`).
    mod prov {
        use wiremock::{Match, Request};

        fn session_mode() -> bool {
            std::env::var("STACK_CORE_TEST_APPSTORE_AUTH").as_deref() == Ok("session")
        }

        fn override_of(request: &Request) -> Option<&str> {
            request
                .headers
                .get("x-http-method-override")
                .and_then(|v| v.to_str().ok())
        }

        /// `GET` / `DELETE` (proxied with a session), or any other method as is.
        pub(super) struct Method(&'static str);

        pub(super) fn method(name: &'static str) -> Method {
            Method(name)
        }

        impl Match for Method {
            fn matches(&self, request: &Request) -> bool {
                if session_mode() && matches!(self.0, "GET" | "DELETE") {
                    request.method.as_str() == "POST" && override_of(request) == Some(self.0)
                } else {
                    request.method.as_str() == self.0
                }
            }
        }

        /// The query pairs the request carries in its mode.
        fn pairs(request: &Request) -> Vec<(String, String)> {
            if session_mode() && override_of(request).is_some() {
                let body: serde_json::Value =
                    serde_json::from_slice(&request.body).unwrap_or_default();
                let query = body["urlEncodedQueryParams"].as_str().unwrap_or_default();
                return reqwest::Url::parse(&format!("http://q.invalid/?{query}"))
                    .map(|url| url.query_pairs().into_owned().collect())
                    .unwrap_or_default();
            }
            request.url.query_pairs().into_owned().collect()
        }

        pub(super) struct QueryParam(&'static str, &'static str);

        pub(super) fn query_param(key: &'static str, value: &'static str) -> QueryParam {
            QueryParam(key, value)
        }

        impl Match for QueryParam {
            fn matches(&self, request: &Request) -> bool {
                pairs(request)
                    .iter()
                    .any(|(k, v)| k == self.0 && v == self.1)
            }
        }

        pub(super) struct QueryParamIsMissing(&'static str);

        pub(super) fn query_param_is_missing(key: &'static str) -> QueryParamIsMissing {
            QueryParamIsMissing(key)
        }

        impl Match for QueryParamIsMissing {
            fn matches(&self, request: &Request) -> bool {
                pairs(request).iter().all(|(k, _)| k != self.0)
            }
        }
    }

    /// A [`DebugLogger`] that captures every emitted message so a test can assert
    /// on what the client logged.
    #[derive(Default)]
    struct CapturingLogger {
        messages: Mutex<Vec<String>>,
    }

    impl CapturingLogger {
        fn messages(&self) -> Vec<String> {
            self.messages.lock().unwrap().clone()
        }
    }

    impl DebugLogger for CapturingLogger {
        fn log(&self, message: String) {
            self.messages.lock().unwrap().push(message);
        }
    }

    /// Builds a client pointed at `base_url` with `logger` attached as its debug
    /// sink.
    fn client_with_logger(base_url: String, logger: Arc<dyn DebugLogger>) -> AppStoreClient {
        client(base_url).with_debug_logger(Some(logger))
    }

    #[tokio::test]
    async fn fetch_apps_maps_and_paginates() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/apps?cursor=PAGE2", server.uri());

        Mock::given(method("GET"))
            .and(path("/v1/apps"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "apps",
                    "id": "111",
                    "attributes": { "name": "Foo", "bundleId": "com.foo" }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/v1/apps"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "apps",
                    "id": "222",
                    "attributes": { "name": "Bar", "bundleId": "com.bar" }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let apps = client(server.uri()).fetch_apps().await.unwrap();
        assert_eq!(apps.len(), 2);
        assert_eq!(
            apps[0],
            AppInfo {
                id: "111".into(),
                name: "Foo".into(),
                bundle_id: "com.foo".into(),
                platform: None,
            }
        );
        assert_eq!(apps[1].id, "222");
        assert_eq!(apps[1].bundle_id, "com.bar");
    }

    #[tokio::test]
    async fn fetch_apps_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri()).fetch_apps().await.unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn validate_ok_on_2xx() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps"))
            .and(query_param("limit", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [], "links": {}
            })))
            .mount(&server)
            .await;

        assert!(client(server.uri()).validate().await.is_ok());
    }

    #[tokio::test]
    async fn validate_errors_on_401() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps"))
            .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
            .mount(&server)
            .await;

        let err = client(server.uri()).validate().await.unwrap_err();
        assert!(matches!(err, StackError::Auth { .. }));
    }

    #[tokio::test]
    async fn validate_explains_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri()).validate().await.unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn get_page_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending acceptance." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri()).fetch_apps().await.unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn get_page_403_without_agreement_wording_stays_http() {
        let server = MockServer::start().await;
        // A 403 that is NOT about agreements must keep the generic HTTP mapping,
        // proving the pending-agreements guard is specific to that wording.
        Mock::given(method("GET"))
            .and(path("/v1/apps"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri()).fetch_apps().await.unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn fetch_customer_reviews_maps_responses_and_paginates() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/apps/APP1/customerReviews?cursor=PAGE2", server.uri());

        // Page 1: a review WITH a developer response (resolved from `included`).
        Mock::given(method("GET"))
            .and(path("/v1/apps/APP1/customerReviews"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "customerReviews",
                    "id": "rev-1",
                    "attributes": {
                        "rating": 5,
                        "title": "Great app",
                        "body": "Love it",
                        "reviewerNickname": "alice",
                        "createdDate": "2026-01-02T03:04:05Z",
                        "territory": "USA"
                    },
                    "relationships": {
                        "response": { "data": { "type": "customerReviewResponses", "id": "resp-1" } }
                    }
                }],
                "included": [{
                    "type": "customerReviewResponses",
                    "id": "resp-1",
                    "attributes": {
                        "responseBody": "Thank you!",
                        "state": "PUBLISHED",
                        "lastModifiedDate": "2026-01-03T00:00:00Z"
                    }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a review WITHOUT a response.
        Mock::given(method("GET"))
            .and(path("/v1/apps/APP1/customerReviews"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "customerReviews",
                    "id": "rev-2",
                    "attributes": {
                        "rating": 2,
                        "title": "Meh",
                        "body": null,
                        "reviewerNickname": "bob",
                        "createdDate": "2026-01-01T00:00:00Z",
                        "territory": "GBR"
                    },
                    "relationships": { "response": { "data": null } }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let reviews = client(server.uri())
            .fetch_customer_reviews("APP1")
            .await
            .unwrap();
        assert_eq!(reviews.len(), 2);

        let with_response = &reviews[0];
        assert_eq!(with_response.id, "rev-1");
        assert_eq!(with_response.rating, 5);
        assert_eq!(with_response.title.as_deref(), Some("Great app"));
        assert_eq!(with_response.territory.as_deref(), Some("USA"));
        assert_eq!(
            with_response.created_date.as_deref(),
            Some("2026-01-02T03:04:05Z")
        );
        assert_eq!(with_response.reviewer_nickname.as_deref(), Some("alice"));
        let response = with_response.response.as_ref().expect("response attached");
        assert_eq!(response.id, "resp-1");
        assert_eq!(response.body.as_deref(), Some("Thank you!"));
        assert_eq!(response.state.as_deref(), Some("PUBLISHED"));
        assert_eq!(
            response.last_modified_date.as_deref(),
            Some("2026-01-03T00:00:00Z")
        );

        let without_response = &reviews[1];
        assert_eq!(without_response.id, "rev-2");
        assert_eq!(without_response.rating, 2);
        assert!(without_response.body.is_none());
        assert!(without_response.response.is_none());
    }

    #[tokio::test]
    async fn fetch_customer_reviews_page_first_page_returns_token() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/apps/APP1/customerReviews?cursor=PAGE2", server.uri());

        Mock::given(method("GET"))
            .and(path("/v1/apps/APP1/customerReviews"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "customerReviews",
                    "id": "rev-1",
                    "attributes": {
                        "rating": 5,
                        "title": "Great app",
                        "body": "Love it",
                        "reviewerNickname": "alice",
                        "createdDate": "2026-01-02T03:04:05Z",
                        "territory": "USA"
                    },
                    "relationships": {
                        "response": { "data": { "type": "customerReviewResponses", "id": "resp-1" } }
                    }
                }],
                "included": [{
                    "type": "customerReviewResponses",
                    "id": "resp-1",
                    "attributes": {
                        "responseBody": "Thank you!",
                        "state": "PUBLISHED",
                        "lastModifiedDate": "2026-01-03T00:00:00Z"
                    }
                }],
                "links": { "next": next.clone() }
            })))
            .mount(&server)
            .await;

        let page = client(server.uri())
            .fetch_customer_reviews_page("APP1", "-createdDate", &[], 50, None)
            .await
            .unwrap();

        assert_eq!(page.reviews.len(), 1);
        let review = &page.reviews[0];
        assert_eq!(review.id, "rev-1");
        assert_eq!(review.rating, 5);
        let response = review.response.as_ref().expect("response attached");
        assert_eq!(response.id, "resp-1");
        assert_eq!(response.body.as_deref(), Some("Thank you!"));
        assert_eq!(page.next_token, Some(next));
    }

    #[tokio::test]
    async fn fetch_customer_reviews_page_follows_token() {
        let server = MockServer::start().await;
        let token = format!("{}/v1/apps/APP1/customerReviews?cursor=PAGE2", server.uri());

        // The exact path/cursor encoded in the token must be fetched verbatim.
        Mock::given(method("GET"))
            .and(path("/v1/apps/APP1/customerReviews"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "customerReviews",
                    "id": "rev-2",
                    "attributes": {
                        "rating": 2,
                        "title": "Meh",
                        "body": null,
                        "reviewerNickname": "bob",
                        "createdDate": "2026-01-01T00:00:00Z",
                        "territory": "GBR"
                    },
                    "relationships": { "response": { "data": null } }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let page = client(server.uri())
            .fetch_customer_reviews_page("APP1", "-createdDate", &[], 50, Some(&token))
            .await
            .unwrap();

        assert_eq!(page.reviews.len(), 1);
        assert_eq!(page.reviews[0].id, "rev-2");
        assert!(page.reviews[0].response.is_none());
        assert_eq!(page.next_token, None);
    }

    #[tokio::test]
    async fn fetch_customer_reviews_page_applies_filter_and_sort() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/apps/APP1/customerReviews"))
            .and(query_param("sort", "-rating"))
            .and(query_param("filter[rating]", "4,5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [],
                "links": {}
            })))
            .mount(&server)
            .await;

        let page = client(server.uri())
            .fetch_customer_reviews_page(
                "APP1",
                "-rating",
                &["4".to_string(), "5".to_string()],
                50,
                None,
            )
            .await
            .unwrap();

        assert!(page.reviews.is_empty());
        assert_eq!(page.next_token, None);
    }

    #[tokio::test]
    async fn fetch_review_submissions_resolves_version_and_actor() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    {
                        "type": "reviewSubmissions",
                        "id": "sub-1",
                        "attributes": {
                            "platform": "IOS",
                            "submittedDate": "2026-02-01T00:00:00Z",
                            "state": "WAITING_FOR_REVIEW"
                        },
                        "relationships": {
                            "appStoreVersionForReview": { "data": { "type": "appStoreVersions", "id": "ver-1" } },
                            "submittedByActor": { "data": { "type": "actors", "id": "actor-1" } }
                        }
                    },
                    {
                        "type": "reviewSubmissions",
                        "id": "sub-2",
                        "attributes": {
                            "platform": "IOS",
                            "submittedDate": "2026-02-02T00:00:00Z",
                            "state": "IN_REVIEW"
                        },
                        "relationships": {
                            "appStoreVersionForReview": { "data": { "type": "appStoreVersions", "id": "ver-1" } },
                            "submittedByActor": { "data": { "type": "actors", "id": "actor-2" } }
                        }
                    }
                ],
                "included": [
                    {
                        "type": "appStoreVersions",
                        "id": "ver-1",
                        "attributes": { "versionString": "1.4.0" }
                    },
                    {
                        "type": "actors",
                        "id": "actor-1",
                        "attributes": {
                            "userFirstName": "Jane",
                            "userLastName": "Doe",
                            "userEmail": "jane@example.com",
                            "actorType": "USER"
                        }
                    },
                    {
                        "type": "actors",
                        "id": "actor-2",
                        "attributes": {
                            "apiKeyId": "ABC123",
                            "actorType": "API_KEY"
                        }
                    }
                ],
                "links": {}
            })))
            .mount(&server)
            .await;

        let submissions = client(server.uri())
            .fetch_review_submissions("APP1")
            .await
            .unwrap();
        assert_eq!(submissions.len(), 2);

        // "first last" actor case.
        let by_user = &submissions[0];
        assert_eq!(by_user.id, "sub-1");
        assert_eq!(by_user.app_id, "APP1");
        assert_eq!(by_user.platform.as_deref(), Some("IOS"));
        assert_eq!(by_user.state.as_deref(), Some("WAITING_FOR_REVIEW"));
        assert_eq!(by_user.version_string.as_deref(), Some("1.4.0"));
        assert_eq!(by_user.version_id.as_deref(), Some("ver-1"));
        assert_eq!(by_user.submitted_by_name.as_deref(), Some("Jane Doe"));
        assert_eq!(
            by_user.submitted_by_email.as_deref(),
            Some("jane@example.com")
        );

        // API-key actor case.
        let by_api_key = &submissions[1];
        assert_eq!(by_api_key.id, "sub-2");
        assert_eq!(by_api_key.version_string.as_deref(), Some("1.4.0"));
        assert_eq!(
            by_api_key.submitted_by_name.as_deref(),
            Some("API Key (ABC123)")
        );
        assert!(by_api_key.submitted_by_email.is_none());
    }

    #[tokio::test]
    async fn reply_to_review_posts_and_maps_response() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/customerReviewResponses"))
            // Assert the request carries the body text and the review relationship id,
            // without over-constraining the rest of the JSON:API envelope.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "customerReviewResponses",
                    "attributes": { "responseBody": "Thanks for the feedback!" },
                    "relationships": {
                        "review": { "data": { "type": "customerReviews", "id": "rev-1" } }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "customerReviewResponses",
                    "id": "resp-1",
                    "attributes": {
                        "responseBody": "Thanks for the feedback!",
                        "state": "PENDING_PUBLISH",
                        "lastModifiedDate": "2026-03-01T12:00:00Z"
                    }
                }
            })))
            .mount(&server)
            .await;

        let response = client(server.uri())
            .reply_to_review("rev-1", "Thanks for the feedback!")
            .await
            .unwrap();

        assert_eq!(response.id, "resp-1");
        assert_eq!(response.body.as_deref(), Some("Thanks for the feedback!"));
        assert_eq!(response.state.as_deref(), Some("PENDING_PUBLISH"));
        assert_eq!(
            response.last_modified_date.as_deref(),
            Some("2026-03-01T12:00:00Z")
        );
    }

    #[tokio::test]
    async fn reply_to_review_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/customerReviewResponses"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .reply_to_review("rev-1", "hi")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn delete_review_response_succeeds_on_204() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/customerReviewResponses/resp-1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .delete_review_response("resp-1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn delete_review_response_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/customerReviewResponses/resp-1"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .delete_review_response("resp-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn fetch_versions_maps_fields() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/apps/APP1/appStoreVersions"))
            .and(query_param("limit", "20"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    {
                        "type": "appStoreVersions",
                        "id": "ver-1",
                        "attributes": {
                            "platform": "IOS",
                            "appStoreState": "READY_FOR_SALE",
                            "appVersionState": "ACCEPTED",
                            "versionString": "1.4.0",
                            "copyright": "2026 Acme",
                            "releaseType": "MANUAL",
                            "createdDate": "2026-01-02T03:04:05Z"
                        }
                    },
                    {
                        "type": "appStoreVersions",
                        "id": "ver-2",
                        "attributes": {
                            "platform": "IOS",
                            "appStoreState": "PREPARE_FOR_SUBMISSION",
                            "versionString": "1.5.0",
                            "releaseType": "AFTER_APPROVAL",
                            "createdDate": "2026-02-02T00:00:00Z",
                            "earliestReleaseDate": null
                        }
                    },
                    {
                        "type": "appStoreVersions",
                        "id": "ver-3",
                        "attributes": {
                            "platform": "MAC_OS",
                            "versionString": "1.5.0",
                            "releaseType": "SCHEDULED",
                            "earliestReleaseDate": "2026-03-10T09:00:00-07:00"
                        }
                    }
                ]
            })))
            .mount(&server)
            .await;

        let versions = client(server.uri())
            .fetch_versions("APP1", 20)
            .await
            .unwrap();
        assert_eq!(versions.len(), 3);

        let first = &versions[0];
        assert_eq!(first.id, "ver-1");
        assert_eq!(first.app_id, "APP1");
        assert_eq!(first.platform.as_deref(), Some("IOS"));
        assert_eq!(first.app_store_state.as_deref(), Some("READY_FOR_SALE"));
        assert_eq!(first.app_version_state.as_deref(), Some("ACCEPTED"));
        assert_eq!(first.version_string.as_deref(), Some("1.4.0"));
        assert_eq!(first.copyright.as_deref(), Some("2026 Acme"));
        assert_eq!(first.release_type.as_deref(), Some("MANUAL"));
        assert_eq!(first.created_date.as_deref(), Some("2026-01-02T03:04:05Z"));

        let second = &versions[1];
        assert_eq!(second.id, "ver-2");
        assert_eq!(second.app_id, "APP1");
        assert_eq!(second.version_string.as_deref(), Some("1.5.0"));
        assert_eq!(second.release_type.as_deref(), Some("AFTER_APPROVAL"));
        assert!(second.app_version_state.is_none());
        assert!(second.copyright.is_none());

        // Absent, null and set.
        assert!(first.earliest_release_date.is_none());
        assert!(second.earliest_release_date.is_none());
        assert_eq!(versions[2].release_type.as_deref(), Some("SCHEDULED"));
        assert_eq!(
            versions[2].earliest_release_date.as_deref(),
            Some("2026-03-10T09:00:00-07:00")
        );
    }

    #[tokio::test]
    async fn fetch_versions_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps/APP1/appStoreVersions"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_versions("APP1", 20)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn create_version_posts_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/appStoreVersions"))
            // Assert the request carries platform/versionString/releaseType and the
            // app relationship id, without over-constraining the envelope.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appStoreVersions",
                    "attributes": {
                        "platform": "IOS",
                        "versionString": "2.0.0",
                        "releaseType": "MANUAL"
                    },
                    "relationships": {
                        "app": { "data": { "type": "apps", "id": "APP1" } }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "appStoreVersions",
                    "id": "ver-new",
                    "attributes": {
                        "platform": "IOS",
                        "appStoreState": "PREPARE_FOR_SUBMISSION",
                        "versionString": "2.0.0",
                        "releaseType": "MANUAL",
                        "createdDate": "2026-03-01T12:00:00Z"
                    }
                }
            })))
            .mount(&server)
            .await;

        let version = client(server.uri())
            .create_version("APP1", "IOS", "2.0.0")
            .await
            .unwrap();

        assert_eq!(version.id, "ver-new");
        assert_eq!(version.app_id, "APP1");
        assert_eq!(version.platform.as_deref(), Some("IOS"));
        assert_eq!(
            version.app_store_state.as_deref(),
            Some("PREPARE_FOR_SUBMISSION")
        );
        assert_eq!(version.version_string.as_deref(), Some("2.0.0"));
        assert_eq!(version.release_type.as_deref(), Some("MANUAL"));
        assert_eq!(
            version.created_date.as_deref(),
            Some("2026-03-01T12:00:00Z")
        );
    }

    #[tokio::test]
    async fn create_version_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/appStoreVersions"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_version("APP1", "IOS", "2.0.0")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn update_version_sends_only_provided_attributes() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/appStoreVersions/V1"))
            // The provided attributes (versionString, releaseType) must be present.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appStoreVersions",
                    "id": "V1",
                    "attributes": {
                        "versionString": "3.1.0",
                        "releaseType": "MANUAL"
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "appStoreVersions",
                    "id": "V1",
                    "attributes": {}
                }
            })))
            .mount(&server)
            .await;

        let result = client(server.uri())
            .update_version("V1", Some("3.1.0"), None, Some("MANUAL"), None)
            .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn update_version_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/appStoreVersions/V1"))
            .respond_with(ResponseTemplate::new(422).set_body_string("unprocessable"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .update_version("V1", Some("3.1.0"), None, None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 422, .. }));
    }

    #[tokio::test]
    async fn delete_version_succeeds_on_204() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/appStoreVersions/V1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri()).delete_version("V1").await.is_ok());
    }

    #[tokio::test]
    async fn delete_version_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/appStoreVersions/V1"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri()).delete_version("V1").await.unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[test]
    fn md5_hex_matches_known_vector() {
        // MD5("abc") = 900150983cd24fb0d6963f7d28e17f72 (RFC 1321 test vector).
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[tokio::test]
    async fn create_screenshot_set_posts_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/appScreenshotSets"))
            // Assert the request carries the display type and the localization
            // relationship id, without over-constraining the envelope.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appScreenshotSets",
                    "attributes": {
                        "screenshotDisplayType": "APP_IPHONE_67"
                    },
                    "relationships": {
                        "appStoreVersionLocalization": {
                            "data": {
                                "type": "appStoreVersionLocalizations",
                                "id": "vloc-1"
                            }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "appScreenshotSets",
                    "id": "set-new",
                    "attributes": { "screenshotDisplayType": "APP_IPHONE_67" }
                }
            })))
            .mount(&server)
            .await;

        let set = client(server.uri())
            .create_screenshot_set("vloc-1", "APP_IPHONE_67")
            .await
            .unwrap();

        assert_eq!(set.id, "set-new");
        assert_eq!(set.display_type.as_deref(), Some("APP_IPHONE_67"));
        assert!(set.screenshots.is_empty());
    }

    #[tokio::test]
    async fn create_screenshot_set_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/appScreenshotSets"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_screenshot_set("vloc-1", "APP_IPHONE_67")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn upload_screenshot_reserves_uploads_and_commits() {
        let server = MockServer::start().await;
        let image = b"the-raw-image-bytes".to_vec();
        // The pre-signed upload URL points back at the same mock server so the
        // PUT can be asserted; ASC returns absolute URLs, matching this shape.
        let upload_url = format!("{}/upload/0", server.uri());
        let expected_checksum = md5_hex(&image);

        // 1. Reserve → returns the screenshot id and one full-file upload op.
        Mock::given(method("POST"))
            .and(path("/v1/appScreenshots"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appScreenshots",
                    "attributes": {
                        "fileName": "shot.png",
                        "fileSize": image.len()
                    },
                    "relationships": {
                        "appScreenshotSet": {
                            "data": { "type": "appScreenshotSets", "id": "set-1" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "appScreenshots",
                    "id": "shot-1",
                    "attributes": {
                        "uploadOperations": [{
                            "method": "PUT",
                            "url": upload_url,
                            "length": image.len(),
                            "offset": 0,
                            "requestHeaders": [
                                { "name": "Content-Type", "value": "image/png" }
                            ]
                        }]
                    }
                }
            })))
            .mount(&server)
            .await;

        // 2. Upload → the pre-signed PUT carrying the raw bytes.
        Mock::given(method("PUT"))
            .and(path("/upload/0"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        // 3. Commit → PATCH marking uploaded with the whole-file MD5 checksum.
        Mock::given(method("PATCH"))
            .and(path("/v1/appScreenshots/shot-1"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appScreenshots",
                    "id": "shot-1",
                    "attributes": {
                        "uploaded": true,
                        "sourceFileChecksum": expected_checksum
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "appScreenshots",
                    "id": "shot-1",
                    "attributes": {
                        "fileName": "shot.png",
                        "fileSize": image.len(),
                        "imageAsset": {
                            "templateUrl": "https://cdn.example.com/{w}x{h}.{f}",
                            "width": 1290,
                            "height": 2796
                        }
                    }
                }
            })))
            .mount(&server)
            .await;

        let info = client(server.uri())
            .upload_screenshot("set-1", "shot.png", &image)
            .await
            .unwrap();

        assert_eq!(info.id, "shot-1");
        assert_eq!(info.file_name.as_deref(), Some("shot.png"));
        assert_eq!(info.file_size, Some(image.len() as i32));
        assert_eq!(info.width, Some(1290));
        assert_eq!(info.height, Some(2796));
        assert_eq!(
            info.image_url.as_deref(),
            Some("https://cdn.example.com/1290x2796.png")
        );

        // Inspect the recorded PUT: its body must equal the chunk, it must carry
        // the provided request header, and it must NOT carry a bearer token
        // (the URL is pre-signed).
        let requests = server.received_requests().await.unwrap();
        let put = requests
            .iter()
            .find(|r| r.url.path() == "/upload/0")
            .expect("the pre-signed PUT must have been sent");
        assert_eq!(put.body, image, "the PUT body must equal the image chunk");
        assert_eq!(
            put.headers.get("content-type").map(|v| v.to_str().unwrap()),
            Some("image/png"),
            "the provided requestHeaders must be applied to the upload"
        );
        assert!(
            put.headers.get("authorization").is_none(),
            "the pre-signed upload must not carry a bearer token"
        );
    }

    #[tokio::test]
    async fn upload_screenshot_surfaces_reserve_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/appScreenshots"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .upload_screenshot("set-1", "shot.png", b"bytes")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn delete_screenshot_succeeds_on_204() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/appScreenshots/shot-1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .delete_screenshot("shot-1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn delete_screenshot_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/appScreenshots/shot-1"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .delete_screenshot("shot-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn delete_screenshot_set_succeeds_on_204() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/appScreenshotSets/set-1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .delete_screenshot_set("set-1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn delete_screenshot_set_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/appScreenshotSets/set-1"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .delete_screenshot_set("set-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn fetch_phased_release_maps_all_fields() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path(
                "/v1/appStoreVersions/ver-1/appStoreVersionPhasedRelease",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "appStoreVersionPhasedReleases",
                    "id": "phr-1",
                    "attributes": {
                        "phasedReleaseState": "ACTIVE",
                        "startDate": "2026-03-01T12:00:00Z",
                        "totalPauseDuration": 2,
                        "currentDayNumber": 3
                    }
                }
            })))
            .mount(&server)
            .await;

        let release = client(server.uri())
            .fetch_phased_release("ver-1")
            .await
            .unwrap()
            .expect("expected a phased release");

        assert_eq!(release.id, "phr-1");
        // The ASC `phasedReleaseState` attribute maps onto the record's `state`.
        assert_eq!(release.state.as_deref(), Some("ACTIVE"));
        assert_eq!(release.start_date.as_deref(), Some("2026-03-01T12:00:00Z"));
        assert_eq!(release.total_pause_duration, Some(2));
        assert_eq!(release.current_day_number, Some(3));
    }

    #[tokio::test]
    async fn fetch_phased_release_returns_none_when_data_null() {
        let server = MockServer::start().await;

        // ASC may return a document with a null `data` when no phased release
        // is attached to the version.
        Mock::given(method("GET"))
            .and(path(
                "/v1/appStoreVersions/ver-1/appStoreVersionPhasedRelease",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": null
            })))
            .mount(&server)
            .await;

        let release = client(server.uri())
            .fetch_phased_release("ver-1")
            .await
            .unwrap();
        assert!(release.is_none());
    }

    #[tokio::test]
    async fn fetch_phased_release_returns_none_on_404() {
        let server = MockServer::start().await;

        // A 404 (no phased-release relationship) resolves to `Ok(None)`.
        Mock::given(method("GET"))
            .and(path(
                "/v1/appStoreVersions/ver-1/appStoreVersionPhasedRelease",
            ))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let release = client(server.uri())
            .fetch_phased_release("ver-1")
            .await
            .unwrap();
        assert!(release.is_none());
    }

    #[tokio::test]
    async fn create_phased_release_posts_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/appStoreVersionPhasedReleases"))
            // Assert the request carries the phasedReleaseState attribute and the
            // appStoreVersion relationship id.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appStoreVersionPhasedReleases",
                    "attributes": { "phasedReleaseState": "ACTIVE" },
                    "relationships": {
                        "appStoreVersion": {
                            "data": { "type": "appStoreVersions", "id": "ver-1" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "appStoreVersionPhasedReleases",
                    "id": "phr-new",
                    "attributes": {
                        "phasedReleaseState": "ACTIVE",
                        "currentDayNumber": 1
                    }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let release = client(server.uri())
            .create_phased_release("ver-1", "ACTIVE")
            .await
            .unwrap();

        assert_eq!(release.id, "phr-new");
        assert_eq!(release.state.as_deref(), Some("ACTIVE"));
        assert_eq!(release.current_day_number, Some(1));
    }

    #[tokio::test]
    async fn delete_phased_release_succeeds_on_204() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/appStoreVersionPhasedReleases/phr-1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .delete_phased_release("phr-1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn update_phased_release_state_patches_state() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/appStoreVersionPhasedReleases/phr-1"))
            // The phasedReleaseState attribute must be patched.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appStoreVersionPhasedReleases",
                    "id": "phr-1",
                    "attributes": { "phasedReleaseState": "PAUSED" }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "appStoreVersionPhasedReleases",
                    "id": "phr-1",
                    "attributes": { "phasedReleaseState": "PAUSED" }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let release = client(server.uri())
            .update_phased_release_state("phr-1", "PAUSED")
            .await
            .unwrap();

        assert_eq!(release.id, "phr-1");
        assert_eq!(release.state.as_deref(), Some("PAUSED"));
    }

    #[tokio::test]
    async fn create_phased_release_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/appStoreVersionPhasedReleases"))
            .respond_with(
                ResponseTemplate::new(403)
                    .set_body_string("There are pending agreements that must be accepted"),
            )
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_phased_release("ver-1", "ACTIVE")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::PendingAgreements { .. }));
    }

    #[tokio::test]
    async fn submit_for_review_chains_three_calls_with_platform() {
        let server = MockServer::start().await;

        // 0. Reuse lookup: no reusable READY_FOR_REVIEW draft exists, so the flow
        //    falls through to creating a new submission below.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .and(query_param("filter[state]", "READY_FOR_REVIEW"))
            .and(query_param("filter[platform]", "IOS"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": [] })),
            )
            .expect(1)
            .mount(&server)
            .await;

        // 1. Create submission — platform present, app relationship set.
        Mock::given(method("POST"))
            .and(path("/v1/reviewSubmissions"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "attributes": { "platform": "IOS" },
                    "relationships": {
                        "app": { "data": { "type": "apps", "id": "APP1" } }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "sub-1" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 2. Attach the version as a submission item.
        Mock::given(method("POST"))
            .and(path("/v1/reviewSubmissionItems"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissionItems",
                    "relationships": {
                        "reviewSubmission": {
                            "data": { "type": "reviewSubmissions", "id": "sub-1" }
                        },
                        "appStoreVersion": {
                            "data": { "type": "appStoreVersions", "id": "VER1" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissionItems", "id": "item-1" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 3. Mark the submission submitted (ASC attribute key is `submitted`).
        Mock::given(method("PATCH"))
            .and(path("/v1/reviewSubmissions/sub-1"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "sub-1",
                    "attributes": { "submitted": true }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "sub-1" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let result = client(server.uri())
            .submit_for_review("APP1", "VER1", Some("IOS"))
            .await;
        assert!(result.is_ok());
        // Each `.expect(1)` is verified on server drop.
    }

    #[tokio::test]
    async fn submit_for_review_omits_attributes_when_platform_absent() {
        let server = MockServer::start().await;

        // 0. Reuse lookup: platform is None, so the lookup omits filter[platform];
        //    no reusable draft exists → fall through to create.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .and(query_param("filter[state]", "READY_FOR_REVIEW"))
            .and(wiremock::matchers::query_param_is_missing(
                "filter[platform]",
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": [] })),
            )
            .expect(1)
            .mount(&server)
            .await;

        // The create body must omit `attributes` entirely when platform is None.
        Mock::given(method("POST"))
            .and(path("/v1/reviewSubmissions"))
            .and(|req: &wiremock::Request| {
                let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
                body["data"].get("attributes").is_none()
            })
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "sub-2" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/v1/reviewSubmissionItems"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissionItems", "id": "item-2" }
            })))
            .mount(&server)
            .await;

        Mock::given(method("PATCH"))
            .and(path("/v1/reviewSubmissions/sub-2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "sub-2" }
            })))
            .mount(&server)
            .await;

        let result = client(server.uri())
            .submit_for_review("APP1", "VER1", None)
            .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn submit_for_review_surfaces_pending_agreements_on_create() {
        let server = MockServer::start().await;

        // Reuse lookup finds no reusable draft, so the flow creates a new
        // submission — which is where the pending-agreements 403 surfaces.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": [] })),
            )
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/v1/reviewSubmissions"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .submit_for_review("APP1", "VER1", Some("IOS"))
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::PendingAgreements { .. }));
    }

    #[tokio::test]
    async fn submit_for_review_reuses_existing_empty_draft() {
        // An empty READY_FOR_REVIEW draft exists → it is reused: no new
        // reviewSubmission is created; the version is attached to the existing id
        // and that submission is submitted.
        let server = MockServer::start().await;

        // Reuse lookup returns one candidate draft.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .and(query_param("filter[state]", "READY_FOR_REVIEW"))
            .and(query_param("filter[platform]", "IOS"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "reviewSubmissions",
                    "id": "draft-reuse",
                    "attributes": { "state": "READY_FOR_REVIEW" }
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // The candidate has ZERO items → it is an empty shell, reusable.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/draft-reuse/items"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": [] })),
            )
            .expect(1)
            .mount(&server)
            .await;

        // The version is attached to the EXISTING draft id (not a new submission).
        Mock::given(method("POST"))
            .and(path("/v1/reviewSubmissionItems"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissionItems",
                    "relationships": {
                        "reviewSubmission": {
                            "data": { "type": "reviewSubmissions", "id": "draft-reuse" }
                        },
                        "appStoreVersion": {
                            "data": { "type": "appStoreVersions", "id": "VER1" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissionItems", "id": "item-1" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // The existing draft is submitted.
        Mock::given(method("PATCH"))
            .and(path("/v1/reviewSubmissions/draft-reuse"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "draft-reuse",
                    "attributes": { "submitted": true }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "draft-reuse" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // Crucially, NO `POST /v1/reviewSubmissions` mock is mounted: if the code
        // tried to create a new submission it would 404 and fail this assertion.
        assert!(client(server.uri())
            .submit_for_review("APP1", "VER1", Some("IOS"))
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn submit_for_review_creates_new_when_only_non_empty_drafts() {
        // A READY_FOR_REVIEW draft exists but it already HAS items, so it is not a
        // reusable shell — the flow creates a fresh submission instead.
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[state]", "READY_FOR_REVIEW"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "reviewSubmissions",
                    "id": "draft-nonempty",
                    "attributes": { "state": "READY_FOR_REVIEW" }
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // The candidate is NOT empty → skipped for reuse.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/draft-nonempty/items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "reviewSubmissionItems", "id": "existing-item" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // A brand-new submission is created and driven to submitted.
        Mock::given(method("POST"))
            .and(path("/v1/reviewSubmissions"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "sub-new" }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/reviewSubmissionItems"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissionItems", "id": "item-new" }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/v1/reviewSubmissions/sub-new"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "sub-new" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .submit_for_review("APP1", "VER1", Some("IOS"))
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn submit_for_review_falls_back_to_create_when_reuse_attach_fails() {
        // Self-healing: the reuse path is chosen but attaching the item to the
        // stale draft fails (e.g. the draft's stale version rejects the new item).
        // The flow must fall back to creating a fresh submission rather than error.
        let server = MockServer::start().await;

        // Reuse lookup returns an empty draft.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[state]", "READY_FOR_REVIEW"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "reviewSubmissions",
                    "id": "draft-bad",
                    "attributes": { "state": "READY_FOR_REVIEW" }
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/draft-bad/items"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": [] })),
            )
            .expect(1)
            .mount(&server)
            .await;

        // Reuse attach to the stale draft fails (409 conflict). Attach targets the
        // reuse id; the fallback attach (below) targets the newly-created id, so a
        // single unbounded item mock cannot serve both — scope this one to the
        // reuse draft by matching its reviewSubmission id in the body.
        Mock::given(method("POST"))
            .and(path("/v1/reviewSubmissionItems"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "relationships": {
                        "reviewSubmission": {
                            "data": { "id": "draft-bad" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .expect(1)
            .mount(&server)
            .await;

        // Fallback: a fresh submission is created and driven to submitted.
        Mock::given(method("POST"))
            .and(path("/v1/reviewSubmissions"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "sub-fallback" }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/reviewSubmissionItems"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "relationships": {
                        "reviewSubmission": {
                            "data": { "id": "sub-fallback" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissionItems", "id": "item-fallback" }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/v1/reviewSubmissions/sub-fallback"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "sub-fallback" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .submit_for_review("APP1", "VER1", Some("IOS"))
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn cancel_review_patches_active_submission() {
        let server = MockServer::start().await;

        // GET filtered by the active states returns one submission.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[state]", "WAITING_FOR_REVIEW,IN_REVIEW"))
            .and(query_param("filter[app]", "APP1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "reviewSubmissions", "id": "sub-9" }]
            })))
            .mount(&server)
            .await;

        // PATCH sets `canceled: true`.
        Mock::given(method("PATCH"))
            .and(path("/v1/reviewSubmissions/sub-9"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "sub-9",
                    "attributes": { "canceled": true }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "sub-9" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri()).cancel_review("APP1").await.is_ok());
    }

    #[tokio::test]
    async fn cancel_review_is_noop_when_no_active_submission() {
        let server = MockServer::start().await;

        // Empty page → no PATCH issued. The absence of a PATCH mock proves no
        // PATCH is attempted (any unmatched request would 404 and fail).
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": []
            })))
            .mount(&server)
            .await;

        assert!(client(server.uri()).cancel_review("APP1").await.is_ok());
    }

    #[tokio::test]
    async fn release_version_posts_release_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/appStoreVersionReleaseRequests"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appStoreVersionReleaseRequests",
                    "relationships": {
                        "appStoreVersion": {
                            "data": { "type": "appStoreVersions", "id": "VER1" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "appStoreVersionReleaseRequests", "id": "rel-1" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri()).release_version("VER1").await.is_ok());
    }

    #[tokio::test]
    async fn release_version_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/appStoreVersionReleaseRequests"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .release_version("VER1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn cancel_submission_patches_in_review_submission() {
        let server = MockServer::start().await;

        // GET is filtered to active/cancellable states.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .and(query_param(
                "filter[state]",
                "READY_FOR_REVIEW,WAITING_FOR_REVIEW,IN_REVIEW,UNRESOLVED_ISSUES",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "reviewSubmissions",
                    "id": "sub-r",
                    "attributes": { "state": "IN_REVIEW" }
                }]
            })))
            .mount(&server)
            .await;

        // An IN_REVIEW submission is canceled via PATCH { canceled: true }.
        Mock::given(method("PATCH"))
            .and(path("/v1/reviewSubmissions/sub-r"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "sub-r",
                    "attributes": { "canceled": true }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "sub-r" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri()).cancel_submission("APP1").await.is_ok());
    }

    #[tokio::test]
    async fn cancel_submission_deletes_items_of_ready_for_review_submission() {
        let server = MockServer::start().await;

        // One READY_FOR_REVIEW submission.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .and(query_param(
                "filter[state]",
                "READY_FOR_REVIEW,WAITING_FOR_REVIEW,IN_REVIEW,UNRESOLVED_ISSUES",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "reviewSubmissions",
                    "id": "sub-ready",
                    "attributes": { "state": "READY_FOR_REVIEW" }
                }]
            })))
            .mount(&server)
            .await;

        // Its items list returns two items.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-ready/items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    { "type": "reviewSubmissionItems", "id": "item-1" },
                    { "type": "reviewSubmissionItems", "id": "item-2" }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // Each item is removed via DELETE /v1/reviewSubmissionItems/{itemId}.
        // Exactly two DELETEs are expected (one per item).
        Mock::given(method("DELETE"))
            .and(path("/v1/reviewSubmissionItems/item-1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/v1/reviewSubmissionItems/item-2"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        // Verify-after: once emptied, the draft is gone (404) → honest success.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-ready"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .expect(1)
            .mount(&server)
            .await;

        // A DELETE on /v1/reviewSubmissions/* (forbidden by Apple) or a PATCH
        // would hit no mock, 404, and fail the `is_ok()` assertion below.
        assert!(client(server.uri()).cancel_submission("APP1").await.is_ok());
        // `.expect(1)` on each mock is verified on server drop: two item DELETEs,
        // one items GET, one verify-after GET, and no other mutating request.
    }

    #[tokio::test]
    async fn cancel_submission_deletes_items_of_all_ready_for_review_submissions() {
        let server = MockServer::start().await;

        // The page contains TWO stale READY_FOR_REVIEW submissions; both must be
        // cleared (production has been seen with several).
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .and(query_param(
                "filter[state]",
                "READY_FOR_REVIEW,WAITING_FOR_REVIEW,IN_REVIEW,UNRESOLVED_ISSUES",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    {
                        "type": "reviewSubmissions",
                        "id": "sub-a",
                        "attributes": { "state": "READY_FOR_REVIEW" }
                    },
                    {
                        "type": "reviewSubmissions",
                        "id": "sub-b",
                        "attributes": { "state": "READY_FOR_REVIEW" }
                    }
                ]
            })))
            .mount(&server)
            .await;

        // Each submission's items are listed and its single item deleted.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-a/items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "reviewSubmissionItems", "id": "item-a" }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-b/items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "reviewSubmissionItems", "id": "item-b" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("DELETE"))
            .and(path("/v1/reviewSubmissionItems/item-a"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/v1/reviewSubmissionItems/item-b"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        // Verify-after on each: both drafts are gone (404) once emptied.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-a"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-b"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri()).cancel_submission("APP1").await.is_ok());
    }

    #[tokio::test]
    async fn cancel_submission_empty_draft_reports_not_removable() {
        // App-scoped Part A guard: an EMPTY READY_FOR_REVIEW draft (zero items)
        // cannot be cleared, so cancel_submission must surface
        // SubmissionNotRemovable instead of a false Ok(()).
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "reviewSubmissions",
                    "id": "sub-empty",
                    "attributes": { "state": "READY_FOR_REVIEW" }
                }]
            })))
            .mount(&server)
            .await;

        // Items list is empty — nothing to delete.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-empty/items"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": [] })),
            )
            .expect(1)
            .mount(&server)
            .await;

        // Verify-after: the empty draft still lingers in READY_FOR_REVIEW.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-empty"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "sub-empty",
                    "attributes": { "state": "READY_FOR_REVIEW" }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let err = client(server.uri())
            .cancel_submission("APP1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::SubmissionNotRemovable { .. }));
    }

    #[tokio::test]
    async fn cancel_submission_clears_removable_drafts_before_reporting_not_removable() {
        // Mixed page: one clearable draft (has an item) and one empty draft. The
        // empty one must not abort the loop — the clearable draft is still emptied,
        // and only afterwards is SubmissionNotRemovable surfaced.
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    {
                        "type": "reviewSubmissions",
                        "id": "sub-empty",
                        "attributes": { "state": "READY_FOR_REVIEW" }
                    },
                    {
                        "type": "reviewSubmissions",
                        "id": "sub-has-item",
                        "attributes": { "state": "READY_FOR_REVIEW" }
                    }
                ]
            })))
            .mount(&server)
            .await;

        // Empty draft: no items, lingers after removal → not removable.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-empty/items"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": [] })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-empty"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "sub-empty",
                    "attributes": { "state": "READY_FOR_REVIEW" }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // Clearable draft: has one item, which IS deleted, then it is gone (404).
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-has-item/items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "reviewSubmissionItems", "id": "item-x" }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/v1/reviewSubmissionItems/item-x"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-has-item"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .expect(1)
            .mount(&server)
            .await;

        let err = client(server.uri())
            .cancel_submission("APP1")
            .await
            .unwrap_err();
        // The clearable draft's item DELETE (.expect(1)) is verified on drop:
        // proof the empty draft did not short-circuit the loop.
        assert!(matches!(err, StackError::SubmissionNotRemovable { .. }));
    }

    #[tokio::test]
    async fn cancel_submission_surfaces_pending_agreements_on_item_delete() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "reviewSubmissions",
                    "id": "sub-ready",
                    "attributes": { "state": "READY_FOR_REVIEW" }
                }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-ready/items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "reviewSubmissionItems", "id": "item-1" }]
            })))
            .mount(&server)
            .await;

        // The item DELETE comes back as a pending-agreements 403.
        Mock::given(method("DELETE"))
            .and(path("/v1/reviewSubmissionItems/item-1"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending acceptance." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .cancel_submission("APP1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::PendingAgreements { .. }));
    }

    #[tokio::test]
    async fn cancel_submission_is_noop_when_no_submission() {
        let server = MockServer::start().await;
        // GET returns an empty page; no PATCH/DELETE mock is mounted, so any
        // mutating request would fail the test.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .and(query_param(
                "filter[state]",
                "READY_FOR_REVIEW,WAITING_FOR_REVIEW,IN_REVIEW,UNRESOLVED_ISSUES",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": []
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri()).cancel_submission("APP1").await.is_ok());
    }

    #[tokio::test]
    async fn cancel_submission_is_noop_for_non_cancellable_state() {
        let server = MockServer::start().await;
        // A submission in a state we don't act on (e.g. COMPLETING) must not be
        // PATCHed or DELETEd — that is what previously caused a 409. No mutating
        // mock is mounted, so any such request would fail the test.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "reviewSubmissions",
                    "id": "sub-x",
                    "attributes": { "state": "COMPLETING" }
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri()).cancel_submission("APP1").await.is_ok());
    }

    #[tokio::test]
    async fn cancel_submission_is_noop_when_state_missing() {
        let server = MockServer::start().await;
        // A submission with no `state` attribute is treated as non-cancellable.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .and(query_param("filter[app]", "APP1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "reviewSubmissions", "id": "sub-n" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri()).cancel_submission("APP1").await.is_ok());
    }

    #[tokio::test]
    async fn reject_version_deletes_resolved_submission() {
        let server = MockServer::start().await;

        // The version's singular appStoreVersionSubmission relationship resolves
        // to a single resource.
        Mock::given(method("GET"))
            .and(path("/v1/appStoreVersions/VER1/appStoreVersionSubmission"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "appStoreVersionSubmissions", "id": "sub-1" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // The resolved submission is rejected via DELETE (Apple returns 204).
        Mock::given(method("DELETE"))
            .and(path("/v1/appStoreVersionSubmissions/sub-1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri()).reject_version("VER1").await.is_ok());
    }

    #[tokio::test]
    async fn reject_version_is_noop_when_no_submission() {
        let server = MockServer::start().await;
        // A null `data` means there is no submission to reject; no DELETE mock is
        // mounted, so any DELETE request would 404 and fail the assertion.
        Mock::given(method("GET"))
            .and(path("/v1/appStoreVersions/VER1/appStoreVersionSubmission"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": null
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri()).reject_version("VER1").await.is_ok());
    }

    #[tokio::test]
    async fn reject_version_is_noop_when_relationship_is_404() {
        let server = MockServer::start().await;
        // A 404 on the relationship endpoint is treated as absent → no-op.
        Mock::given(method("GET"))
            .and(path("/v1/appStoreVersions/VER1/appStoreVersionSubmission"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "errors": [{ "status": "404", "code": "NOT_FOUND" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri()).reject_version("VER1").await.is_ok());
    }

    #[tokio::test]
    async fn reject_version_surfaces_http_error() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/appStoreVersions/VER1/appStoreVersionSubmission"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "appStoreVersionSubmissions", "id": "sub-1" }
            })))
            .mount(&server)
            .await;

        // The DELETE comes back as a non-2xx (e.g. 409 STATE_ERROR).
        Mock::given(method("DELETE"))
            .and(path("/v1/appStoreVersionSubmissions/sub-1"))
            .respond_with(ResponseTemplate::new(409).set_body_json(serde_json::json!({
                "errors": [{ "status": "409", "code": "STATE_ERROR" }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .reject_version("VER1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn reject_version_surfaces_pending_agreements_on_get() {
        let server = MockServer::start().await;
        // The relationship GET comes back as a pending-agreements 403.
        Mock::given(method("GET"))
            .and(path("/v1/appStoreVersions/VER1/appStoreVersionSubmission"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending acceptance." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .reject_version("VER1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::PendingAgreements { .. }));
    }

    #[tokio::test]
    async fn cancel_review_surfaces_pending_agreements_on_get() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending acceptance." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .cancel_review("APP1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::PendingAgreements { .. }));
    }

    #[tokio::test]
    async fn submit_review_submission_patches_submitted() {
        let server = MockServer::start().await;

        // The draft is resubmitted via PATCH { submitted: true }.
        Mock::given(method("PATCH"))
            .and(path("/v1/reviewSubmissions/sub-1"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "sub-1",
                    "attributes": { "submitted": true }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "sub-1" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .submit_review_submission("sub-1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn submit_review_submission_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/reviewSubmissions/sub-1"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .submit_review_submission("sub-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn discard_review_submission_deletes_items_when_ready_for_review() {
        let server = MockServer::start().await;

        // The first GET on the submission resolves the branch: a not-yet-submitted
        // draft. `up_to_n_times(1)` scopes this response to that first call so the
        // later verify-after GET (below) can return a different (gone) response.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-ready"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "sub-ready",
                    "attributes": { "state": "READY_FOR_REVIEW" }
                }
            })))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;

        // Its items list returns one item.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-ready/items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "reviewSubmissionItems", "id": "item-1" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // The item is removed via DELETE /v1/reviewSubmissionItems/{itemId}.
        Mock::given(method("DELETE"))
            .and(path("/v1/reviewSubmissionItems/item-1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        // Verify-after: the re-GET now finds the submission gone (404), so the
        // discard is an honest success. This 404 mock is registered after the
        // one-shot 200 above, so it only serves the second GET.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-ready"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .expect(1)
            .mount(&server)
            .await;

        // A DELETE on /v1/reviewSubmissions/* or a PATCH would hit no mock, 404,
        // and fail the `is_ok()` assertion below.
        assert!(client(server.uri())
            .discard_review_submission("sub-ready")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn discard_review_submission_empty_draft_is_not_removable() {
        // Regression guard for the silent-false-success bug: an EMPTY
        // READY_FOR_REVIEW draft (zero items) survives item removal and cannot be
        // cleared via the API, so the discard must return SubmissionNotRemovable
        // rather than a false Ok(()). This test FAILS on the pre-fix code.
        let server = MockServer::start().await;

        // The submission is a not-yet-submitted draft, both on the branch GET and
        // on the verify-after GET (it never goes away — there are no items to
        // remove). A single unbounded mock serves both GETs identically.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-empty"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "sub-empty",
                    "attributes": { "state": "READY_FOR_REVIEW" }
                }
            })))
            .expect(2)
            .mount(&server)
            .await;

        // Its items list is EMPTY — nothing to delete.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-empty/items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": []
            })))
            .expect(1)
            .mount(&server)
            .await;

        // No DELETE on reviewSubmissionItems and no PATCH are mounted: any such
        // request would 404. The absence of an item DELETE proves the loop had
        // nothing to remove.
        let err = client(server.uri())
            .discard_review_submission("sub-empty")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::SubmissionNotRemovable { .. }));
    }

    #[tokio::test]
    async fn discard_review_submission_ready_for_review_lingers_is_not_removable() {
        // Variant of Part A: even a draft that HAD an item is reported honestly if
        // the verify-after re-GET still finds it in READY_FOR_REVIEW (the empty
        // parent lingered instead of disappearing).
        let server = MockServer::start().await;

        // Both the branch GET and the verify-after GET return READY_FOR_REVIEW.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-linger"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "sub-linger",
                    "attributes": { "state": "READY_FOR_REVIEW" }
                }
            })))
            .expect(2)
            .mount(&server)
            .await;

        // The items list returns one item, which is deleted.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-linger/items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "reviewSubmissionItems", "id": "item-1" }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/v1/reviewSubmissionItems/item-1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let err = client(server.uri())
            .discard_review_submission("sub-linger")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::SubmissionNotRemovable { .. }));
    }

    #[tokio::test]
    async fn discard_review_submission_cancels_when_in_review() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-r"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "sub-r",
                    "attributes": { "state": "IN_REVIEW" }
                }
            })))
            .mount(&server)
            .await;

        // An IN_REVIEW submission is canceled via PATCH { canceled: true }.
        Mock::given(method("PATCH"))
            .and(path("/v1/reviewSubmissions/sub-r"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "sub-r",
                    "attributes": { "canceled": true }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "reviewSubmissions", "id": "sub-r" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .discard_review_submission("sub-r")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn discard_review_submission_is_noop_for_complete() {
        let server = MockServer::start().await;

        // A COMPLETE submission resolves to a no-op: only the GET is served and
        // no mutating mock is mounted, so any PATCH/DELETE would 404 and fail.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-c"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "reviewSubmissions",
                    "id": "sub-c",
                    "attributes": { "state": "COMPLETE" }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .discard_review_submission("sub-c")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn discard_review_submission_is_noop_on_404() {
        let server = MockServer::start().await;

        // The submission is already gone: GET 404, no further calls.
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-gone"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .expect(1)
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .discard_review_submission("sub-gone")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn discard_review_submission_surfaces_pending_agreements_on_get() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/reviewSubmissions/sub-1"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending acceptance." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .discard_review_submission("sub-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::PendingAgreements { .. }));
    }

    #[tokio::test]
    async fn fetch_builds_maps_and_paginates() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/builds?cursor=PAGE2", server.uri());

        // Page 1: a fully-populated build with enrichment relationships resolved
        // from `included[]`, plus the `links.next` cursor. The first request must
        // carry the app filter, the newest-first sort, the limit, and the
        // enrichment `include`.
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("filter[app]", "APP1"))
            .and(query_param("sort", "-uploadedDate"))
            .and(query_param("limit", "20"))
            .and(query_param(
                "include",
                "preReleaseVersion,buildBetaDetail,betaAppReviewSubmission",
            ))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "builds",
                    "id": "build-1",
                    "attributes": {
                        "version": "42",
                        "uploadedDate": "2026-03-01T12:00:00Z",
                        "expired": false,
                        "processingState": "VALID",
                        "minOsVersion": "17.0",
                        "expirationDate": "2026-06-01T12:00:00Z",
                        "buildAudienceType": "APP_STORE_ELIGIBLE",
                        "usesNonExemptEncryption": false,
                        "iconAssetToken": {
                            "templateUrl": "https://cdn.example.com/icon/{w}x{h}.{f}",
                            "width": 1024,
                            "height": 1024
                        }
                    },
                    "relationships": {
                        "preReleaseVersion": { "data": { "type": "preReleaseVersions", "id": "prv-1" } },
                        "buildBetaDetail": { "data": { "type": "buildBetaDetails", "id": "bbd-1" } },
                        "betaAppReviewSubmission": { "data": { "type": "betaAppReviewSubmissions", "id": "bars-1" } }
                    }
                }],
                "included": [
                    {
                        "type": "preReleaseVersions",
                        "id": "prv-1",
                        "attributes": { "version": "1.2.3", "platform": "IOS" }
                    },
                    {
                        "type": "buildBetaDetails",
                        "id": "bbd-1",
                        "attributes": {
                            "externalBuildState": "READY_FOR_BETA_TESTING",
                            "internalBuildState": "IN_BETA_TESTING",
                            "autoNotifyEnabled": true
                        }
                    },
                    {
                        "type": "betaAppReviewSubmissions",
                        "id": "bars-1",
                        "attributes": {
                            "betaReviewState": "APPROVED",
                            "submittedDate": "2026-03-02T09:00:00Z"
                        }
                    }
                ],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a sparse build (only the upload date present) and no further page.
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "builds",
                    "id": "build-2",
                    "attributes": {
                        "uploadedDate": "2026-02-01T00:00:00Z"
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let builds = client(server.uri()).fetch_builds("APP1", 20).await.unwrap();
        assert_eq!(builds.len(), 2);

        let first = &builds[0];
        assert_eq!(first.id, "build-1");
        assert_eq!(first.app_id, "APP1");
        assert_eq!(first.version.as_deref(), Some("42"));
        assert_eq!(first.uploaded_date.as_deref(), Some("2026-03-01T12:00:00Z"));
        assert_eq!(first.expired, Some(false));
        assert_eq!(first.processing_state.as_deref(), Some("VALID"));
        assert_eq!(first.min_os_version.as_deref(), Some("17.0"));
        assert_eq!(
            first.expiration_date.as_deref(),
            Some("2026-06-01T12:00:00Z")
        );
        // Enrichment resolved from `included[]` and the icon-token attribute.
        assert_eq!(first.marketing_version.as_deref(), Some("1.2.3"));
        assert_eq!(first.platform.as_deref(), Some("IOS"));
        assert_eq!(
            first.external_build_state.as_deref(),
            Some("READY_FOR_BETA_TESTING")
        );
        assert_eq!(
            first.internal_build_state.as_deref(),
            Some("IN_BETA_TESTING")
        );
        assert_eq!(first.auto_notify_enabled, Some(true));
        assert_eq!(first.beta_review_state.as_deref(), Some("APPROVED"));
        assert_eq!(
            first.submitted_date.as_deref(),
            Some("2026-03-02T09:00:00Z")
        );
        assert_eq!(
            first.build_audience_type.as_deref(),
            Some("APP_STORE_ELIGIBLE")
        );
        assert_eq!(first.uses_non_exempt_encryption, Some(false));
        assert_eq!(
            first.icon_url.as_deref(),
            Some("https://cdn.example.com/icon/1024x1024.png")
        );

        let second = &builds[1];
        assert_eq!(second.id, "build-2");
        assert_eq!(second.app_id, "APP1");
        assert_eq!(
            second.uploaded_date.as_deref(),
            Some("2026-02-01T00:00:00Z")
        );
        assert!(second.version.is_none());
        assert!(second.expired.is_none());
        assert!(second.processing_state.is_none());
        assert!(second.min_os_version.is_none());
        assert!(second.expiration_date.is_none());
        // No relationships / included on the sparse build → enrichment is absent.
        assert!(second.marketing_version.is_none());
        assert!(second.platform.is_none());
        assert!(second.external_build_state.is_none());
        assert!(second.beta_review_state.is_none());
        assert!(second.icon_url.is_none());
    }

    /// A `GET /v1/builds` page holding builds `ids`, with `next` as `links.next`.
    fn builds_page(ids: &[&str], next: Option<&str>) -> serde_json::Value {
        let data: Vec<serde_json::Value> = ids
            .iter()
            .map(|id| serde_json::json!({ "type": "builds", "id": id, "attributes": {} }))
            .collect();
        let links = next.map_or_else(
            || serde_json::json!({}),
            |n| serde_json::json!({ "next": n }),
        );
        serde_json::json!({ "data": data, "links": links })
    }

    /// Mounts a two-page `GET /v1/builds` listing: page 1 (no cursor, sent with
    /// `limit={first_limit}`) holds `first`, page 2 (`cursor=PAGE2`) holds
    /// `second` and ends the listing. Page 1 expects one request and page 2
    /// `hits_second`, verified when the server drops.
    async fn mount_two_build_pages(
        server: &MockServer,
        first_limit: &str,
        first: &[&str],
        second: &[&str],
        hits_second: u64,
    ) {
        let next = format!("{}/v1/builds?cursor=PAGE2", server.uri());
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("filter[app]", "APP1"))
            .and(query_param("sort", "-uploadedDate"))
            .and(query_param("limit", first_limit))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(builds_page(first, Some(&next))))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(builds_page(second, None)))
            .expect(hits_second)
            .mount(server)
            .await;
    }

    fn build_ids(builds: &[BuildInfo]) -> Vec<&str> {
        builds.iter().map(|b| b.id.as_str()).collect()
    }

    #[tokio::test]
    async fn fetch_builds_stops_mid_second_page_at_limit() {
        let server = MockServer::start().await;
        mount_two_build_pages(&server, "3", &["b1", "b2"], &["b3", "b4"], 1).await;

        let builds = client(server.uri()).fetch_builds("APP1", 3).await.unwrap();

        assert_eq!(build_ids(&builds), ["b1", "b2", "b3"]);
    }

    #[tokio::test]
    async fn fetch_builds_does_not_follow_next_once_limit_is_read() {
        let server = MockServer::start().await;
        mount_two_build_pages(&server, "2", &["b1", "b2"], &["b3"], 0).await;

        let builds = client(server.uri()).fetch_builds("APP1", 2).await.unwrap();

        assert_eq!(build_ids(&builds), ["b1", "b2"]);
    }

    #[tokio::test]
    async fn fetch_builds_returns_all_when_limit_exceeds_total() {
        let server = MockServer::start().await;
        mount_two_build_pages(&server, "10", &["b1", "b2"], &["b3"], 1).await;

        let builds = client(server.uri()).fetch_builds("APP1", 10).await.unwrap();

        assert_eq!(build_ids(&builds), ["b1", "b2", "b3"]);
    }

    #[tokio::test]
    async fn fetch_builds_truncates_an_oversized_page_to_limit() {
        // A server that ignores `limit` and answers with more builds than asked.
        let server = MockServer::start().await;
        mount_two_build_pages(&server, "2", &["b1", "b2", "b3"], &["b4"], 0).await;

        let builds = client(server.uri()).fetch_builds("APP1", 2).await.unwrap();

        assert_eq!(build_ids(&builds), ["b1", "b2"]);
    }

    #[tokio::test]
    async fn fetch_builds_caps_page_size_at_api_maximum() {
        let server = MockServer::start().await;
        mount_two_build_pages(&server, "200", &["b1"], &["b2"], 1).await;

        let builds = client(server.uri())
            .fetch_builds("APP1", 500)
            .await
            .unwrap();

        assert_eq!(build_ids(&builds), ["b1", "b2"]);
    }

    #[tokio::test]
    async fn fetch_builds_with_zero_limit_sends_no_request() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(builds_page(&["b1"], None)))
            .expect(0)
            .mount(&server)
            .await;

        let builds = client(server.uri()).fetch_builds("APP1", 0).await.unwrap();

        assert!(builds.is_empty());
    }

    #[tokio::test]
    async fn fetch_builds_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_builds("APP1", 20)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn fetch_builds_page_applies_filters_and_returns_next_token() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/builds?cursor=PAGE2", server.uri());

        // First page: must carry the app filter, sort, limit, enrichment include,
        // the platform filter, and the comma-joined processing-state filter.
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("filter[app]", "APP1"))
            .and(query_param("sort", "-uploadedDate"))
            .and(query_param("limit", "10"))
            .and(query_param(
                "include",
                "preReleaseVersion,buildBetaDetail,betaAppReviewSubmission",
            ))
            .and(query_param("filter[preReleaseVersion.platform]", "IOS"))
            .and(query_param("filter[processingState]", "VALID,PROCESSING"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "builds",
                    "id": "build-1",
                    "attributes": { "version": "7" },
                    "relationships": {
                        "preReleaseVersion": { "data": { "type": "preReleaseVersions", "id": "prv-1" } }
                    }
                }],
                "included": [{
                    "type": "preReleaseVersions",
                    "id": "prv-1",
                    "attributes": { "version": "3.0.0", "platform": "IOS" }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        let page = client(server.uri())
            .fetch_builds_page(
                "APP1",
                Some("IOS"),
                &["VALID".to_string(), "PROCESSING".to_string()],
                10,
                None,
            )
            .await
            .unwrap();

        assert_eq!(page.builds.len(), 1);
        assert_eq!(page.builds[0].id, "build-1");
        assert_eq!(page.builds[0].app_id, "APP1");
        assert_eq!(page.builds[0].marketing_version.as_deref(), Some("3.0.0"));
        assert_eq!(page.builds[0].platform.as_deref(), Some("IOS"));
        // `next_token` is the opaque `links.next` cursor URL, returned verbatim.
        assert_eq!(
            page.next_token.as_deref(),
            Some(format!("{}/v1/builds?cursor=PAGE2", server.uri()).as_str())
        );
    }

    #[tokio::test]
    async fn fetch_builds_page_follows_opaque_cursor_token() {
        let server = MockServer::start().await;

        // The page_token path fetches the cursor URL verbatim — no filters are
        // re-applied, and the last page reports no `next_token`.
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "builds",
                    "id": "build-2",
                    "attributes": { "version": "8" }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let token = format!("{}/v1/builds?cursor=PAGE2", server.uri());
        let page = client(server.uri())
            .fetch_builds_page("APP1", None, &[], 10, Some(&token))
            .await
            .unwrap();

        assert_eq!(page.builds.len(), 1);
        assert_eq!(page.builds[0].id, "build-2");
        assert!(page.next_token.is_none());
    }

    #[tokio::test]
    async fn fetch_builds_page_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_builds_page("APP1", None, &[], 10, None)
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn fetch_builds_for_group_maps_and_paginates() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/builds?cursor=GPAGE2", server.uri());

        // First page: filtered by beta group, newest first, with enrichment.
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("filter[betaGroups]", "group-1"))
            .and(query_param("sort", "-uploadedDate"))
            .and(query_param("limit", "25"))
            .and(query_param(
                "include",
                "preReleaseVersion,buildBetaDetail,betaAppReviewSubmission",
            ))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "builds",
                    "id": "build-1",
                    "attributes": { "version": "10" },
                    "relationships": {
                        "buildBetaDetail": { "data": { "type": "buildBetaDetails", "id": "bbd-1" } }
                    }
                }],
                "included": [{
                    "type": "buildBetaDetails",
                    "id": "bbd-1",
                    "attributes": { "externalBuildState": "IN_BETA_TESTING" }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Second page: another build and no further page.
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("cursor", "GPAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "builds",
                    "id": "build-2",
                    "attributes": { "version": "11" }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let builds = client(server.uri())
            .fetch_builds_for_group("group-1", 25)
            .await
            .unwrap();

        assert_eq!(builds.len(), 2);
        assert_eq!(builds[0].id, "build-1");
        // The owning app id is unknown from this call site → empty.
        assert_eq!(builds[0].app_id, "");
        assert_eq!(
            builds[0].external_build_state.as_deref(),
            Some("IN_BETA_TESTING")
        );
        assert_eq!(builds[1].id, "build-2");
    }

    #[tokio::test]
    async fn fetch_build_detail_maps_build_groups_and_localizations() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/builds/build-1"))
            .and(query_param(
                "include",
                "preReleaseVersion,buildBetaDetail,betaAppReviewSubmission,betaGroups,betaBuildLocalizations",
            ))
            .and(query_param("limit[betaBuildLocalizations]", "50"))
            .and(query_param("limit[betaGroups]", "50"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "builds",
                    "id": "build-1",
                    "attributes": { "version": "42", "processingState": "VALID" },
                    "relationships": {
                        "preReleaseVersion": { "data": { "type": "preReleaseVersions", "id": "prv-1" } },
                        "betaGroups": { "data": [
                            { "type": "betaGroups", "id": "group-1" },
                            { "type": "betaGroups", "id": "group-2" }
                        ] },
                        "betaBuildLocalizations": { "data": [
                            { "type": "betaBuildLocalizations", "id": "loc-1" }
                        ] }
                    }
                },
                "included": [
                    {
                        "type": "preReleaseVersions",
                        "id": "prv-1",
                        "attributes": { "version": "4.5.6", "platform": "IOS" }
                    },
                    {
                        "type": "betaGroups",
                        "id": "group-1",
                        "attributes": { "name": "Internal", "isInternalGroup": true }
                    },
                    {
                        "type": "betaGroups",
                        "id": "group-2",
                        "attributes": { "name": "External", "isInternalGroup": false }
                    },
                    {
                        "type": "betaBuildLocalizations",
                        "id": "loc-1",
                        "attributes": { "locale": "en-US", "whatsNew": "Bug fixes" }
                    }
                ]
            })))
            .mount(&server)
            .await;

        let detail = client(server.uri())
            .fetch_build_detail("build-1")
            .await
            .unwrap();

        assert_eq!(detail.build.id, "build-1");
        assert_eq!(detail.build.app_id, "");
        assert_eq!(detail.build.marketing_version.as_deref(), Some("4.5.6"));
        assert_eq!(detail.build.platform.as_deref(), Some("IOS"));

        assert_eq!(detail.beta_groups.len(), 2);
        assert_eq!(detail.beta_groups[0].id, "group-1");
        assert_eq!(detail.beta_groups[0].name.as_deref(), Some("Internal"));
        assert_eq!(detail.beta_groups[0].is_internal_group, Some(true));
        assert_eq!(detail.beta_groups[1].id, "group-2");

        assert_eq!(detail.localizations.len(), 1);
        assert_eq!(detail.localizations[0].id, "loc-1");
        assert_eq!(detail.localizations[0].locale, "en-US");
        assert_eq!(
            detail.localizations[0].whats_new.as_deref(),
            Some("Bug fixes")
        );
    }

    #[tokio::test]
    async fn fetch_current_build_maps_attached_build() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/appStoreVersions/ver-1/build"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "builds",
                    "id": "build-99",
                    "attributes": {
                        "version": "99",
                        "processingState": "VALID"
                    }
                }
            })))
            .mount(&server)
            .await;

        let build = client(server.uri())
            .fetch_current_build("ver-1")
            .await
            .unwrap();

        let build = build.expect("expected an attached build");
        assert_eq!(build.id, "build-99");
        assert_eq!(build.app_id, "");
        assert_eq!(build.version.as_deref(), Some("99"));
        assert_eq!(build.processing_state.as_deref(), Some("VALID"));
        // No `include` on this path → enrichment is absent.
        assert!(build.marketing_version.is_none());
        assert!(build.icon_url.is_none());
    }

    #[tokio::test]
    async fn fetch_current_build_returns_none_when_data_null() {
        let server = MockServer::start().await;

        // ASC may return a document with a null `data` when no build is attached.
        Mock::given(method("GET"))
            .and(path("/v1/appStoreVersions/ver-1/build"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": null
            })))
            .mount(&server)
            .await;

        let build = client(server.uri())
            .fetch_current_build("ver-1")
            .await
            .unwrap();
        assert!(build.is_none());
    }

    #[tokio::test]
    async fn fetch_current_build_returns_none_on_404() {
        let server = MockServer::start().await;

        // A 404 (no build relationship) resolves to `Ok(None)`, not an error.
        Mock::given(method("GET"))
            .and(path("/v1/appStoreVersions/ver-1/build"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let build = client(server.uri())
            .fetch_current_build("ver-1")
            .await
            .unwrap();
        assert!(build.is_none());
    }

    #[tokio::test]
    async fn expire_build_patches_expired_attribute() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/builds/build-1"))
            // The ASC attribute key is `expired` (boolean), not `isExpired`.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "builds",
                    "id": "build-1",
                    "attributes": { "expired": true }
                }
            })))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        assert!(client(server.uri()).expire_build("build-1").await.is_ok());
    }

    #[tokio::test]
    async fn expire_build_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/builds/build-1"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .expire_build("build-1")
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn attach_build_patches_single_relationship_object() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/appStoreVersions/version-1/relationships/build"))
            // The linkage is a single to-one relationship object, NOT an array.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": { "type": "builds", "id": "build-1" }
            })))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .attach_build("version-1", "build-1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn attach_build_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/appStoreVersions/version-1/relationships/build"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .attach_build("version-1", "build-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn submit_build_for_beta_review_posts_relationship() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/betaAppReviewSubmissions"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "betaAppReviewSubmissions",
                    "relationships": {
                        "build": {
                            "data": { "type": "builds", "id": "build-1" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .submit_build_for_beta_review("build-1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn add_build_to_groups_posts_to_many_linkage() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/builds/build-1/relationships/betaGroups"))
            // One linkage entry per group id.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": [
                    { "type": "betaGroups", "id": "group-1" },
                    { "type": "betaGroups", "id": "group-2" }
                ]
            })))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .add_build_to_groups("build-1", &["group-1".to_string(), "group-2".to_string()])
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn remove_build_from_group_deletes_with_body() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/betaGroups/group-1/relationships/builds"))
            // Array carrying the single build to unlink.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": [{ "type": "builds", "id": "build-1" }]
            })))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .remove_build_from_group("build-1", "group-1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn fetch_beta_groups_maps_and_paginates() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/betaGroups?cursor=PAGE2", server.uri());

        // Page 1: a fully-populated group, plus the `links.next` cursor. The first
        // request must carry the app filter and the limit.
        Mock::given(method("GET"))
            .and(path("/v1/betaGroups"))
            .and(query_param("filter[app]", "APP1"))
            .and(query_param("limit", "20"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "betaGroups",
                    "id": "group-1",
                    "attributes": {
                        "name": "External Testers",
                        "createdDate": "2026-01-02T03:04:05Z",
                        "isInternalGroup": false,
                        "hasAccessToAllBuilds": true,
                        "publicLinkEnabled": true,
                        "publicLink": "https://testflight.apple.com/join/ABC123",
                        "feedbackEnabled": true
                    }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a sparse group (only the name present) and no further page.
        Mock::given(method("GET"))
            .and(path("/v1/betaGroups"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "betaGroups",
                    "id": "group-2",
                    "attributes": {
                        "name": "Internal"
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let groups = client(server.uri())
            .fetch_beta_groups("APP1", 20)
            .await
            .unwrap();
        assert_eq!(groups.len(), 2);

        let first = &groups[0];
        assert_eq!(first.id, "group-1");
        assert_eq!(first.app_id, "APP1");
        assert_eq!(first.name.as_deref(), Some("External Testers"));
        assert_eq!(first.created_date.as_deref(), Some("2026-01-02T03:04:05Z"));
        assert_eq!(first.is_internal_group, Some(false));
        assert_eq!(first.has_access_to_all_builds, Some(true));
        assert_eq!(first.public_link_enabled, Some(true));
        assert_eq!(
            first.public_link.as_deref(),
            Some("https://testflight.apple.com/join/ABC123")
        );
        assert_eq!(first.feedback_enabled, Some(true));

        let second = &groups[1];
        assert_eq!(second.id, "group-2");
        assert_eq!(second.app_id, "APP1");
        assert_eq!(second.name.as_deref(), Some("Internal"));
        assert!(second.created_date.is_none());
        assert!(second.is_internal_group.is_none());
        assert!(second.has_access_to_all_builds.is_none());
        assert!(second.public_link_enabled.is_none());
        assert!(second.public_link.is_none());
        assert!(second.feedback_enabled.is_none());
    }

    #[tokio::test]
    async fn fetch_beta_groups_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/betaGroups"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_beta_groups("APP1", 20)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn fetch_beta_testers_maps_fields() {
        let server = MockServer::start().await;

        // The request must carry the group filter and the limit.
        Mock::given(method("GET"))
            .and(path("/v1/betaTesters"))
            .and(query_param("filter[betaGroups]", "group-1"))
            .and(query_param("limit", "20"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    {
                        "type": "betaTesters",
                        "id": "tester-1",
                        "attributes": {
                            "firstName": "Jane",
                            "lastName": "Doe",
                            "email": "jane@example.com",
                            "inviteType": "EMAIL",
                            "state": "ACCEPTED"
                        }
                    },
                    {
                        "type": "betaTesters",
                        "id": "tester-2",
                        "attributes": {
                            "email": "bob@example.com"
                        }
                    }
                ],
                "links": {}
            })))
            .mount(&server)
            .await;

        let testers = client(server.uri())
            .fetch_beta_testers("group-1", 20)
            .await
            .unwrap();
        assert_eq!(testers.len(), 2);

        let first = &testers[0];
        assert_eq!(first.id, "tester-1");
        assert_eq!(first.first_name.as_deref(), Some("Jane"));
        assert_eq!(first.last_name.as_deref(), Some("Doe"));
        assert_eq!(first.email.as_deref(), Some("jane@example.com"));
        assert_eq!(first.invite_type.as_deref(), Some("EMAIL"));
        assert_eq!(first.state.as_deref(), Some("ACCEPTED"));

        let second = &testers[1];
        assert_eq!(second.id, "tester-2");
        assert_eq!(second.email.as_deref(), Some("bob@example.com"));
        assert!(second.first_name.is_none());
        assert!(second.last_name.is_none());
        assert!(second.invite_type.is_none());
        assert!(second.state.is_none());
    }

    #[tokio::test]
    async fn fetch_beta_testers_follows_next() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/betaTesters?cursor=PAGE2", server.uri());

        // Page 1: one tester plus the `links.next` cursor.
        Mock::given(method("GET"))
            .and(path("/v1/betaTesters"))
            .and(query_param("filter[betaGroups]", "group-1"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "betaTesters",
                    "id": "tester-1",
                    "attributes": { "email": "a@example.com" }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: the cursor encoded in `links.next` must be fetched verbatim.
        Mock::given(method("GET"))
            .and(path("/v1/betaTesters"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "betaTesters",
                    "id": "tester-2",
                    "attributes": { "email": "b@example.com" }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let testers = client(server.uri())
            .fetch_beta_testers("group-1", 50)
            .await
            .unwrap();
        assert_eq!(testers.len(), 2);
        assert_eq!(testers[0].id, "tester-1");
        assert_eq!(testers[1].id, "tester-2");
        assert_eq!(testers[1].email.as_deref(), Some("b@example.com"));
    }

    #[tokio::test]
    async fn fetch_beta_testers_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/betaTesters"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_beta_testers("group-1", 20)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn create_beta_group_posts_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/betaGroups"))
            // Assert the request carries the attributes and the app relationship,
            // without over-constraining the rest of the JSON:API envelope.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "betaGroups",
                    "attributes": {
                        "name": "External Testers",
                        "isInternalGroup": false,
                        "hasAccessToAllBuilds": true,
                        "isPublicLinkEnabled": true,
                        "isFeedbackEnabled": true
                    },
                    "relationships": {
                        "app": { "data": { "type": "apps", "id": "APP1" } }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "betaGroups",
                    "id": "group-1",
                    "attributes": {
                        "name": "External Testers",
                        "createdDate": "2026-03-01T12:00:00Z",
                        "isInternalGroup": false,
                        "hasAccessToAllBuilds": true,
                        "publicLinkEnabled": true,
                        "publicLink": "https://testflight.apple.com/join/ABC123",
                        "feedbackEnabled": true
                    }
                }
            })))
            .mount(&server)
            .await;

        let group = client(server.uri())
            .create_beta_group("APP1", "External Testers", false, true, true)
            .await
            .unwrap();

        assert_eq!(group.id, "group-1");
        assert_eq!(group.app_id, "APP1");
        assert_eq!(group.name.as_deref(), Some("External Testers"));
        assert_eq!(group.created_date.as_deref(), Some("2026-03-01T12:00:00Z"));
        assert_eq!(group.is_internal_group, Some(false));
        assert_eq!(group.has_access_to_all_builds, Some(true));
        assert_eq!(group.public_link_enabled, Some(true));
        assert_eq!(
            group.public_link.as_deref(),
            Some("https://testflight.apple.com/join/ABC123")
        );
        assert_eq!(group.feedback_enabled, Some(true));
    }

    #[tokio::test]
    async fn create_beta_group_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/betaGroups"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_beta_group("APP1", "Dupe", false, false, false)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn create_beta_group_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/betaGroups"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_beta_group("APP1", "Group", false, false, false)
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn update_beta_group_sends_only_provided_attributes() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/betaGroups/group-1"))
            // Only `name` and `publicLinkLimit` were provided; assert they are
            // present. (Absent attrs are simply omitted from the request map.)
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "betaGroups",
                    "id": "group-1",
                    "attributes": {
                        "name": "Renamed",
                        "publicLinkLimit": 250
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "betaGroups",
                    "id": "group-1",
                    "attributes": {
                        "name": "Renamed",
                        "publicLinkEnabled": true,
                        "feedbackEnabled": true
                    },
                    "relationships": {
                        "app": { "data": { "type": "apps", "id": "APP1" } }
                    }
                }
            })))
            .mount(&server)
            .await;

        let group = client(server.uri())
            .update_beta_group("group-1", Some("Renamed"), None, Some(250), None)
            .await
            .unwrap();

        assert_eq!(group.id, "group-1");
        // `app_id` is recovered from the PATCH response's app relationship.
        assert_eq!(group.app_id, "APP1");
        assert_eq!(group.name.as_deref(), Some("Renamed"));
        assert_eq!(group.public_link_enabled, Some(true));
        assert_eq!(group.feedback_enabled, Some(true));
    }

    #[tokio::test]
    async fn update_beta_group_app_id_empty_when_no_relationship() {
        let server = MockServer::start().await;

        // A PATCH response with no `app` relationship → `app_id` falls back to "".
        Mock::given(method("PATCH"))
            .and(path("/v1/betaGroups/group-2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "betaGroups",
                    "id": "group-2",
                    "attributes": { "feedbackEnabled": false }
                }
            })))
            .mount(&server)
            .await;

        let group = client(server.uri())
            .update_beta_group("group-2", None, None, None, Some(false))
            .await
            .unwrap();

        assert_eq!(group.id, "group-2");
        assert_eq!(group.app_id, "");
        assert_eq!(group.feedback_enabled, Some(false));
    }

    #[tokio::test]
    async fn update_beta_group_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/betaGroups/group-1"))
            .respond_with(ResponseTemplate::new(422).set_body_string("unprocessable"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .update_beta_group("group-1", Some("x"), None, None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 422, .. }));
    }

    #[tokio::test]
    async fn delete_beta_group_succeeds_on_204() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/betaGroups/group-1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .delete_beta_group("group-1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn delete_beta_group_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/betaGroups/group-1"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .delete_beta_group("group-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn add_beta_tester_posts_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/betaTesters"))
            // Assert the email + name attrs and the betaGroups linkage are carried.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "betaTesters",
                    "attributes": {
                        "firstName": "Jane",
                        "lastName": "Doe",
                        "email": "jane@example.com"
                    },
                    "relationships": {
                        "betaGroups": {
                            "data": [{ "type": "betaGroups", "id": "group-1" }]
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "betaTesters",
                    "id": "tester-1",
                    "attributes": {
                        "firstName": "Jane",
                        "lastName": "Doe",
                        "email": "jane@example.com",
                        "inviteType": "EMAIL",
                        "state": "INVITED"
                    }
                }
            })))
            .mount(&server)
            .await;

        let tester = client(server.uri())
            .add_beta_tester("group-1", "jane@example.com", Some("Jane"), Some("Doe"))
            .await
            .unwrap();

        assert_eq!(tester.id, "tester-1");
        assert_eq!(tester.first_name.as_deref(), Some("Jane"));
        assert_eq!(tester.last_name.as_deref(), Some("Doe"));
        assert_eq!(tester.email.as_deref(), Some("jane@example.com"));
        assert_eq!(tester.invite_type.as_deref(), Some("EMAIL"));
        assert_eq!(tester.state.as_deref(), Some("INVITED"));
    }

    #[tokio::test]
    async fn add_beta_tester_omits_absent_name_parts() {
        let server = MockServer::start().await;

        // With no name parts, only `email` is sent in attributes.
        Mock::given(method("POST"))
            .and(path("/v1/betaTesters"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "betaTesters",
                    "attributes": { "email": "bob@example.com" }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "betaTesters",
                    "id": "tester-2",
                    "attributes": { "email": "bob@example.com" }
                }
            })))
            .mount(&server)
            .await;

        let tester = client(server.uri())
            .add_beta_tester("group-1", "bob@example.com", None, None)
            .await
            .unwrap();

        assert_eq!(tester.id, "tester-2");
        assert_eq!(tester.email.as_deref(), Some("bob@example.com"));
        assert!(tester.first_name.is_none());
        assert!(tester.last_name.is_none());
    }

    #[tokio::test]
    async fn add_beta_tester_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/betaTesters"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .add_beta_tester("group-1", "x@example.com", None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn remove_beta_tester_succeeds_on_204() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/betaGroups/group-1/relationships/betaTesters"))
            // Assert the to-many linkage body carries the tester id.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": [{ "type": "betaTesters", "id": "tester-1" }]
            })))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .remove_beta_tester("group-1", "tester-1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn remove_beta_tester_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/betaGroups/group-1/relationships/betaTesters"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .remove_beta_tester("group-1", "tester-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn fetch_tester_count_reads_meta_paging_total() {
        let server = MockServer::start().await;

        // The request must cap the page at one item and not fetch the list; the
        // count comes from `meta.paging.total` (42) even though `data` carries a
        // single tester.
        Mock::given(method("GET"))
            .and(path("/v1/betaGroups/group-1/betaTesters"))
            .and(query_param("limit", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    { "type": "betaTesters", "id": "tester-1", "attributes": {} }
                ],
                "meta": { "paging": { "total": 42, "limit": 1 } }
            })))
            .mount(&server)
            .await;

        let count = client(server.uri())
            .fetch_tester_count("group-1")
            .await
            .unwrap();
        assert_eq!(count, 42);
    }

    #[tokio::test]
    async fn fetch_tester_count_defaults_to_zero_without_meta() {
        let server = MockServer::start().await;

        // No `meta` block at all → the count falls back to 0.
        Mock::given(method("GET"))
            .and(path("/v1/betaGroups/group-1/betaTesters"))
            .and(query_param("limit", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": []
            })))
            .mount(&server)
            .await;

        let count = client(server.uri())
            .fetch_tester_count("group-1")
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn fetch_tester_count_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/betaGroups/group-1/betaTesters"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_tester_count("group-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 500, .. }));
    }

    #[tokio::test]
    async fn resend_invite_posts_invitation() {
        let server = MockServer::start().await;

        // Assert the betaTesterInvitations POST body shape: the betaTester and
        // app relationships are both carried.
        Mock::given(method("POST"))
            .and(path("/v1/betaTesterInvitations"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "betaTesterInvitations",
                    "relationships": {
                        "betaTester": {
                            "data": { "type": "betaTesters", "id": "tester-1" }
                        },
                        "app": {
                            "data": { "type": "apps", "id": "APP1" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .resend_invite("tester-1", "APP1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn resend_invite_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/betaTesterInvitations"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .resend_invite("tester-1", "APP1")
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn resend_invite_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/betaTesterInvitations"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .resend_invite("tester-1", "APP1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn fetch_beta_build_localizations_maps_and_paginates() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/betaBuildLocalizations?cursor=PAGE2", server.uri());

        // Page 1: a fully-populated localization, plus the `links.next` cursor.
        // The first request must carry the build filter and the limit.
        Mock::given(method("GET"))
            .and(path("/v1/betaBuildLocalizations"))
            .and(query_param("filter[build]", "build-1"))
            .and(query_param("limit", "20"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "betaBuildLocalizations",
                    "id": "loc-1",
                    "attributes": {
                        "locale": "en-US",
                        "whatsNew": "Bug fixes and improvements."
                    }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a sparse localization (only the locale present) and no further
        // page, exercising the `whatsNew`-absent path.
        Mock::given(method("GET"))
            .and(path("/v1/betaBuildLocalizations"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "betaBuildLocalizations",
                    "id": "loc-2",
                    "attributes": {
                        "locale": "pt-BR"
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let localizations = client(server.uri())
            .fetch_beta_build_localizations("build-1", 20)
            .await
            .unwrap();
        assert_eq!(localizations.len(), 2);

        let first = &localizations[0];
        assert_eq!(first.id, "loc-1");
        assert_eq!(first.locale, "en-US");
        assert_eq!(
            first.whats_new.as_deref(),
            Some("Bug fixes and improvements.")
        );

        let second = &localizations[1];
        assert_eq!(second.id, "loc-2");
        assert_eq!(second.locale, "pt-BR");
        assert!(second.whats_new.is_none());
    }

    #[tokio::test]
    async fn fetch_beta_build_localizations_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/betaBuildLocalizations"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_beta_build_localizations("build-1", 20)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn create_beta_build_localization_posts_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/betaBuildLocalizations"))
            // Assert the request carries the attributes and the build
            // relationship, without over-constraining the rest of the envelope.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "betaBuildLocalizations",
                    "attributes": {
                        "whatsNew": "First beta!",
                        "locale": "en-US"
                    },
                    "relationships": {
                        "build": { "data": { "type": "builds", "id": "build-1" } }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "betaBuildLocalizations",
                    "id": "loc-1",
                    "attributes": {
                        "locale": "en-US",
                        "whatsNew": "First beta!"
                    }
                }
            })))
            .mount(&server)
            .await;

        let localization = client(server.uri())
            .create_beta_build_localization("build-1", "en-US", "First beta!")
            .await
            .unwrap();

        assert_eq!(localization.id, "loc-1");
        assert_eq!(localization.locale, "en-US");
        assert_eq!(localization.whats_new.as_deref(), Some("First beta!"));
    }

    #[tokio::test]
    async fn create_beta_build_localization_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/betaBuildLocalizations"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_beta_build_localization("build-1", "en-US", "Notes")
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn create_beta_build_localization_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/betaBuildLocalizations"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_beta_build_localization("build-1", "en-US", "Notes")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn update_beta_build_localization_patches_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/betaBuildLocalizations/loc-1"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "betaBuildLocalizations",
                    "id": "loc-1",
                    "attributes": {
                        "whatsNew": "Updated notes."
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "betaBuildLocalizations",
                    "id": "loc-1",
                    "attributes": {
                        "locale": "en-US",
                        "whatsNew": "Updated notes."
                    }
                }
            })))
            .mount(&server)
            .await;

        let localization = client(server.uri())
            .update_beta_build_localization("loc-1", "Updated notes.")
            .await
            .unwrap();

        assert_eq!(localization.id, "loc-1");
        assert_eq!(localization.locale, "en-US");
        assert_eq!(localization.whats_new.as_deref(), Some("Updated notes."));
    }

    #[tokio::test]
    async fn update_beta_build_localization_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/betaBuildLocalizations/loc-1"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .update_beta_build_localization("loc-1", "Notes")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    #[tokio::test]
    async fn fetch_beta_app_localizations_maps_and_paginates() {
        let server = MockServer::start().await;
        let next = format!(
            "{}/v1/apps/app-1/betaAppLocalizations?cursor=PAGE2",
            server.uri()
        );

        // Page 1: a fully-populated localization, plus the `links.next` cursor.
        // The first request hits the app-relationship endpoint and carries the
        // limit.
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/betaAppLocalizations"))
            .and(query_param("limit", "20"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "betaAppLocalizations",
                    "id": "loc-1",
                    "attributes": {
                        "locale": "en-US",
                        "feedbackEmail": "beta@example.com",
                        "description": "Try the new flows."
                    }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a sparse localization (only the locale present) and no further
        // page, exercising the `feedbackEmail`/`description`-absent path.
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/betaAppLocalizations"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "betaAppLocalizations",
                    "id": "loc-2",
                    "attributes": {
                        "locale": "pt-BR"
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let localizations = client(server.uri())
            .fetch_beta_app_localizations("app-1", 20)
            .await
            .unwrap();
        assert_eq!(localizations.len(), 2);

        let first = &localizations[0];
        assert_eq!(first.id, "loc-1");
        assert_eq!(first.locale, "en-US");
        assert_eq!(first.feedback_email.as_deref(), Some("beta@example.com"));
        assert_eq!(first.description.as_deref(), Some("Try the new flows."));

        let second = &localizations[1];
        assert_eq!(second.id, "loc-2");
        assert_eq!(second.locale, "pt-BR");
        assert!(second.feedback_email.is_none());
        assert!(second.description.is_none());
    }

    #[tokio::test]
    async fn fetch_beta_app_localizations_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/betaAppLocalizations"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_beta_app_localizations("app-1", 20)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn create_beta_app_localization_posts_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/betaAppLocalizations"))
            // Assert the request always carries `locale`, includes the provided
            // optional attributes, and wires the app relationship, without
            // over-constraining the rest of the envelope.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "betaAppLocalizations",
                    "attributes": {
                        "locale": "en-US",
                        "feedbackEmail": "beta@example.com",
                        "description": "Try the new flows."
                    },
                    "relationships": {
                        "app": { "data": { "type": "apps", "id": "app-1" } }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "betaAppLocalizations",
                    "id": "loc-1",
                    "attributes": {
                        "locale": "en-US",
                        "feedbackEmail": "beta@example.com",
                        "description": "Try the new flows."
                    }
                }
            })))
            .mount(&server)
            .await;

        let localization = client(server.uri())
            .create_beta_app_localization(
                "app-1",
                "en-US",
                Some("beta@example.com"),
                Some("Try the new flows."),
            )
            .await
            .unwrap();

        assert_eq!(localization.id, "loc-1");
        assert_eq!(localization.locale, "en-US");
        assert_eq!(
            localization.feedback_email.as_deref(),
            Some("beta@example.com")
        );
        assert_eq!(
            localization.description.as_deref(),
            Some("Try the new flows.")
        );
    }

    #[tokio::test]
    async fn create_beta_app_localization_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/betaAppLocalizations"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_beta_app_localization("app-1", "en-US", None, None)
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn update_beta_app_localization_patches_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/betaAppLocalizations/loc-1"))
            // Only the provided attribute should be present; no relationships.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "betaAppLocalizations",
                    "id": "loc-1",
                    "attributes": {
                        "description": "Updated description."
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "betaAppLocalizations",
                    "id": "loc-1",
                    "attributes": {
                        "locale": "en-US",
                        "feedbackEmail": "beta@example.com",
                        "description": "Updated description."
                    }
                }
            })))
            .mount(&server)
            .await;

        let localization = client(server.uri())
            .update_beta_app_localization("loc-1", None, Some("Updated description."))
            .await
            .unwrap();

        assert_eq!(localization.id, "loc-1");
        assert_eq!(localization.locale, "en-US");
        assert_eq!(
            localization.feedback_email.as_deref(),
            Some("beta@example.com")
        );
        assert_eq!(
            localization.description.as_deref(),
            Some("Updated description.")
        );
    }

    #[tokio::test]
    async fn update_beta_app_localization_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/betaAppLocalizations/loc-1"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .update_beta_app_localization("loc-1", Some("beta@example.com"), None)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    #[tokio::test]
    async fn fetch_accessibility_declarations_maps_and_paginates() {
        let server = MockServer::start().await;
        let next = format!(
            "{}/v1/apps/app-1/accessibilityDeclarations?cursor=PAGE2",
            server.uri()
        );

        // Page 1: a fully-populated declaration with all nine flags true (note the
        // `supportsDifferentiateWithoutColorAlone` wire key), plus a `state` and
        // the `links.next` cursor. The first request hits the app-relationship
        // endpoint and carries the limit.
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/accessibilityDeclarations"))
            .and(query_param("limit", "20"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "accessibilityDeclarations",
                    "id": "decl-1",
                    "attributes": {
                        "deviceFamily": "IPHONE",
                        "state": "PUBLISHED",
                        "supportsAudioDescriptions": true,
                        "supportsCaptions": true,
                        "supportsDarkInterface": true,
                        "supportsDifferentiateWithoutColorAlone": true,
                        "supportsLargerText": true,
                        "supportsReducedMotion": true,
                        "supportsSufficientContrast": true,
                        "supportsVoiceControl": true,
                        "supportsVoiceover": true
                    }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a sparse declaration (only the device family present) and no
        // further page, exercising the all-flags-absent default path.
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/accessibilityDeclarations"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "accessibilityDeclarations",
                    "id": "decl-2",
                    "attributes": {
                        "deviceFamily": "IPAD"
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let declarations = client(server.uri())
            .fetch_accessibility_declarations("app-1", 20)
            .await
            .unwrap();
        assert_eq!(declarations.len(), 2);

        let first = &declarations[0];
        assert_eq!(first.id, "decl-1");
        assert_eq!(first.device_family, "IPHONE");
        assert_eq!(first.state.as_deref(), Some("PUBLISHED"));
        assert!(first.supports_audio_descriptions);
        assert!(first.supports_captions);
        assert!(first.supports_dark_interface);
        // The `...Alone` wire key maps onto the suffix-less host field.
        assert!(first.supports_differentiate_without_color);
        assert!(first.supports_larger_text);
        assert!(first.supports_reduced_motion);
        assert!(first.supports_sufficient_contrast);
        assert!(first.supports_voice_control);
        assert!(first.supports_voiceover);

        let second = &declarations[1];
        assert_eq!(second.id, "decl-2");
        assert_eq!(second.device_family, "IPAD");
        assert!(second.state.is_none());
        // Every missing bool defaults to false.
        assert!(!second.supports_audio_descriptions);
        assert!(!second.supports_captions);
        assert!(!second.supports_dark_interface);
        assert!(!second.supports_differentiate_without_color);
        assert!(!second.supports_larger_text);
        assert!(!second.supports_reduced_motion);
        assert!(!second.supports_sufficient_contrast);
        assert!(!second.supports_voice_control);
        assert!(!second.supports_voiceover);
    }

    #[tokio::test]
    async fn create_accessibility_declaration_posts_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/accessibilityDeclarations"))
            // Assert the request carries the `deviceFamily` attribute and wires the
            // app relationship, without over-constraining the rest of the envelope.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "accessibilityDeclarations",
                    "attributes": { "deviceFamily": "IPHONE" },
                    "relationships": {
                        "app": { "data": { "type": "apps", "id": "app-1" } }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "accessibilityDeclarations",
                    "id": "decl-1",
                    "attributes": {
                        "deviceFamily": "IPHONE",
                        "state": "DRAFT"
                    }
                }
            })))
            .mount(&server)
            .await;

        let declaration = client(server.uri())
            .create_accessibility_declaration("app-1", "IPHONE")
            .await
            .unwrap();

        assert_eq!(declaration.id, "decl-1");
        assert_eq!(declaration.device_family, "IPHONE");
        assert_eq!(declaration.state.as_deref(), Some("DRAFT"));
        assert!(!declaration.supports_voiceover);
    }

    #[tokio::test]
    async fn update_accessibility_declaration_with_publish_patches_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/accessibilityDeclarations/decl-1"))
            // With publish=true the body must carry `publish: true` plus all nine
            // supports flags, including the `...Alone` wire key.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "accessibilityDeclarations",
                    "id": "decl-1",
                    "attributes": {
                        "publish": true,
                        "supportsAudioDescriptions": true,
                        "supportsCaptions": true,
                        "supportsDarkInterface": true,
                        "supportsDifferentiateWithoutColorAlone": true,
                        "supportsLargerText": true,
                        "supportsReducedMotion": true,
                        "supportsSufficientContrast": true,
                        "supportsVoiceControl": true,
                        "supportsVoiceover": true
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "accessibilityDeclarations",
                    "id": "decl-1",
                    "attributes": {
                        "deviceFamily": "IPHONE",
                        "state": "PUBLISHED",
                        "supportsVoiceover": true
                    }
                }
            })))
            .mount(&server)
            .await;

        let declaration = client(server.uri())
            .update_accessibility_declaration(
                "decl-1", true, true, true, true, true, true, true, true, true, true,
            )
            .await
            .unwrap();

        assert_eq!(declaration.id, "decl-1");
        assert_eq!(declaration.state.as_deref(), Some("PUBLISHED"));
        assert!(declaration.supports_voiceover);
    }

    #[tokio::test]
    async fn update_accessibility_declaration_without_publish_omits_publish_key() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/accessibilityDeclarations/decl-1"))
            // The supports flags are still all present even when not publishing.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "attributes": {
                        "supportsAudioDescriptions": false,
                        "supportsVoiceover": false
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "accessibilityDeclarations",
                    "id": "decl-1",
                    "attributes": { "deviceFamily": "IPHONE", "state": "DRAFT" }
                }
            })))
            .mount(&server)
            .await;

        let declaration = client(server.uri())
            .update_accessibility_declaration(
                "decl-1", false, false, false, false, false, false, false, false, false, false,
            )
            .await
            .unwrap();
        assert_eq!(declaration.state.as_deref(), Some("DRAFT"));

        // Inspect the recorded request body to assert the `publish` key is absent
        // entirely (a partial-json matcher cannot assert absence).
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        let attributes = &body["data"]["attributes"];
        assert!(
            attributes.get("publish").is_none(),
            "publish key must be omitted when publish is false, got: {attributes}"
        );
    }

    #[tokio::test]
    async fn delete_accessibility_declaration_succeeds_on_204() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/accessibilityDeclarations/decl-1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        client(server.uri())
            .delete_accessibility_declaration("decl-1")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn create_accessibility_declaration_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/accessibilityDeclarations"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_accessibility_declaration("app-1", "IPHONE")
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn fetch_app_info_localizations_maps_and_paginates() {
        let server = MockServer::start().await;
        let next = format!(
            "{}/v1/appInfos/info-1/appInfoLocalizations?cursor=PAGE2",
            server.uri()
        );

        // Page 1: a fully-populated localization (name, subtitle, and all three
        // privacy attributes), plus the `links.next` cursor. The first request
        // hits the appInfo-relationship endpoint.
        Mock::given(method("GET"))
            .and(path("/v1/appInfos/info-1/appInfoLocalizations"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "appInfoLocalizations",
                    "id": "aloc-1",
                    "attributes": {
                        "locale": "en-US",
                        "name": "My App",
                        "subtitle": "The best app",
                        "privacyPolicyUrl": "https://example.com/privacy",
                        "privacyChoicesUrl": "https://example.com/choices",
                        "privacyPolicyText": "We respect your privacy."
                    }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a sparse localization (only the locale present) and no further
        // page, exercising the all-attributes-absent path.
        Mock::given(method("GET"))
            .and(path("/v1/appInfos/info-1/appInfoLocalizations"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "appInfoLocalizations",
                    "id": "aloc-2",
                    "attributes": {
                        "locale": "pt-BR"
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let localizations = client(server.uri())
            .fetch_app_info_localizations("info-1")
            .await
            .unwrap();
        assert_eq!(localizations.len(), 2);

        let first = &localizations[0];
        assert_eq!(first.id, "aloc-1");
        assert_eq!(first.locale, "en-US");
        assert_eq!(first.name.as_deref(), Some("My App"));
        assert_eq!(first.subtitle.as_deref(), Some("The best app"));
        assert_eq!(
            first.privacy_policy_url.as_deref(),
            Some("https://example.com/privacy")
        );
        assert_eq!(
            first.privacy_choices_url.as_deref(),
            Some("https://example.com/choices")
        );
        assert_eq!(
            first.privacy_policy_text.as_deref(),
            Some("We respect your privacy.")
        );

        let second = &localizations[1];
        assert_eq!(second.id, "aloc-2");
        assert_eq!(second.locale, "pt-BR");
        assert!(second.name.is_none());
        assert!(second.subtitle.is_none());
        assert!(second.privacy_policy_url.is_none());
        assert!(second.privacy_choices_url.is_none());
        assert!(second.privacy_policy_text.is_none());
    }

    #[tokio::test]
    async fn fetch_app_info_localizations_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/appInfos/info-1/appInfoLocalizations"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_app_info_localizations("info-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 500, .. }));
    }

    #[tokio::test]
    async fn update_app_info_localization_patches_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/appInfoLocalizations/aloc-1"))
            // `name` is always present; `subtitle` is included only when
            // provided. No relationships.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appInfoLocalizations",
                    "id": "aloc-1",
                    "attributes": {
                        "name": "New Name",
                        "subtitle": "New Subtitle"
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "appInfoLocalizations",
                    "id": "aloc-1",
                    "attributes": {
                        "locale": "en-US",
                        "name": "New Name",
                        "subtitle": "New Subtitle"
                    }
                }
            })))
            .mount(&server)
            .await;

        let localization = client(server.uri())
            .update_app_info_localization("aloc-1", "New Name", Some("New Subtitle"))
            .await
            .unwrap();

        assert_eq!(localization.id, "aloc-1");
        assert_eq!(localization.locale, "en-US");
        assert_eq!(localization.name.as_deref(), Some("New Name"));
        assert_eq!(localization.subtitle.as_deref(), Some("New Subtitle"));
    }

    #[tokio::test]
    async fn update_app_info_localization_privacy_sends_only_privacy_attrs() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/appInfoLocalizations/aloc-1"))
            // Only the provided privacy attributes should be present; no name /
            // subtitle and no relationships.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appInfoLocalizations",
                    "id": "aloc-1",
                    "attributes": {
                        "privacyPolicyUrl": "https://example.com/privacy",
                        "privacyPolicyText": "Updated privacy text."
                    }
                }
            })))
            // Reject any body that leaks a `name` attribute: this asserts the
            // privacy update does not send the product-page attributes.
            .and(|req: &wiremock::Request| {
                let value: serde_json::Value = match serde_json::from_slice(&req.body) {
                    Ok(value) => value,
                    Err(_) => return false,
                };
                value
                    .get("data")
                    .and_then(|d| d.get("attributes"))
                    .and_then(|a| a.as_object())
                    .map(|attrs| {
                        !attrs.contains_key("name")
                            && !attrs.contains_key("subtitle")
                            && !attrs.contains_key("privacyChoicesUrl")
                    })
                    .unwrap_or(false)
            })
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "appInfoLocalizations",
                    "id": "aloc-1",
                    "attributes": {
                        "locale": "en-US",
                        "name": "My App",
                        "privacyPolicyUrl": "https://example.com/privacy",
                        "privacyPolicyText": "Updated privacy text."
                    }
                }
            })))
            .mount(&server)
            .await;

        let localization = client(server.uri())
            .update_app_info_localization_privacy(
                "aloc-1",
                Some("https://example.com/privacy"),
                None,
                Some("Updated privacy text."),
            )
            .await
            .unwrap();

        assert_eq!(localization.id, "aloc-1");
        assert_eq!(
            localization.privacy_policy_url.as_deref(),
            Some("https://example.com/privacy")
        );
        assert_eq!(
            localization.privacy_policy_text.as_deref(),
            Some("Updated privacy text.")
        );
    }

    #[tokio::test]
    async fn create_app_info_localization_posts_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/appInfoLocalizations"))
            // Assert the request always carries `locale` + `name`, includes the
            // provided optional `subtitle`, and wires the appInfo relationship.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appInfoLocalizations",
                    "attributes": {
                        "locale": "fr-FR",
                        "name": "Mon App",
                        "subtitle": "La meilleure app"
                    },
                    "relationships": {
                        "appInfo": { "data": { "type": "appInfos", "id": "info-1" } }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "appInfoLocalizations",
                    "id": "aloc-9",
                    "attributes": {
                        "locale": "fr-FR",
                        "name": "Mon App",
                        "subtitle": "La meilleure app"
                    }
                }
            })))
            .mount(&server)
            .await;

        let localization = client(server.uri())
            .create_app_info_localization("info-1", "fr-FR", "Mon App", Some("La meilleure app"))
            .await
            .unwrap();

        assert_eq!(localization.id, "aloc-9");
        assert_eq!(localization.locale, "fr-FR");
        assert_eq!(localization.name.as_deref(), Some("Mon App"));
        assert_eq!(localization.subtitle.as_deref(), Some("La meilleure app"));
    }

    #[tokio::test]
    async fn create_app_info_localization_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/appInfoLocalizations"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_app_info_localization("info-1", "en-US", "My App", None)
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn delete_app_info_localization_succeeds_on_2xx() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/appInfoLocalizations/aloc-1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        client(server.uri())
            .delete_app_info_localization("aloc-1")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn delete_app_info_localization_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/appInfoLocalizations/aloc-1"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .delete_app_info_localization("aloc-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    #[tokio::test]
    async fn fetch_localizations_maps_and_paginates() {
        let server = MockServer::start().await;
        let next = format!(
            "{}/v1/appStoreVersions/ver-1/appStoreVersionLocalizations?cursor=PAGE2",
            server.uri()
        );

        // Page 1: a fully-populated localization, plus the `links.next` cursor.
        // The first request hits the version-relationship endpoint.
        Mock::given(method("GET"))
            .and(path(
                "/v1/appStoreVersions/ver-1/appStoreVersionLocalizations",
            ))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "appStoreVersionLocalizations",
                    "id": "vloc-1",
                    "attributes": {
                        "locale": "en-US",
                        "description": "An amazing app.",
                        "keywords": "amazing,app",
                        "promotionalText": "Now even better!",
                        "supportUrl": "https://example.com/support",
                        "marketingUrl": "https://example.com/marketing",
                        "whatsNew": "Bug fixes."
                    }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a sparse localization (only the locale present) and no further
        // page, exercising the all-attributes-absent path.
        Mock::given(method("GET"))
            .and(path(
                "/v1/appStoreVersions/ver-1/appStoreVersionLocalizations",
            ))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "appStoreVersionLocalizations",
                    "id": "vloc-2",
                    "attributes": {
                        "locale": "pt-BR"
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let localizations = client(server.uri())
            .fetch_localizations("ver-1")
            .await
            .unwrap();
        assert_eq!(localizations.len(), 2);

        let first = &localizations[0];
        assert_eq!(first.id, "vloc-1");
        assert_eq!(first.locale.as_deref(), Some("en-US"));
        assert_eq!(first.description.as_deref(), Some("An amazing app."));
        assert_eq!(first.keywords.as_deref(), Some("amazing,app"));
        assert_eq!(first.promotional_text.as_deref(), Some("Now even better!"));
        assert_eq!(
            first.support_url.as_deref(),
            Some("https://example.com/support")
        );
        assert_eq!(
            first.marketing_url.as_deref(),
            Some("https://example.com/marketing")
        );
        assert_eq!(first.whats_new.as_deref(), Some("Bug fixes."));

        let second = &localizations[1];
        assert_eq!(second.id, "vloc-2");
        assert_eq!(second.locale.as_deref(), Some("pt-BR"));
        assert!(second.description.is_none());
        assert!(second.keywords.is_none());
        assert!(second.promotional_text.is_none());
        assert!(second.support_url.is_none());
        assert!(second.marketing_url.is_none());
        assert!(second.whats_new.is_none());
    }

    #[tokio::test]
    async fn fetch_localizations_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(
                "/v1/appStoreVersions/ver-1/appStoreVersionLocalizations",
            ))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_localizations("ver-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 500, .. }));
    }

    #[tokio::test]
    async fn fetch_localizations_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(
                "/v1/appStoreVersions/ver-1/appStoreVersionLocalizations",
            ))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_localizations("ver-1")
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn update_localization_sends_only_provided_attributes() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/appStoreVersionLocalizations/vloc-1"))
            // Only the provided attributes should be present; no relationships.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appStoreVersionLocalizations",
                    "id": "vloc-1",
                    "attributes": {
                        "description": "Updated description.",
                        "whatsNew": "New stuff."
                    }
                }
            })))
            // Reject any body that leaks an unset attribute: this asserts the
            // update sends only the `Some` attributes.
            .and(|req: &wiremock::Request| {
                let value: serde_json::Value = match serde_json::from_slice(&req.body) {
                    Ok(value) => value,
                    Err(_) => return false,
                };
                value
                    .get("data")
                    .and_then(|d| d.get("attributes"))
                    .and_then(|a| a.as_object())
                    .map(|attrs| {
                        !attrs.contains_key("keywords")
                            && !attrs.contains_key("promotionalText")
                            && !attrs.contains_key("supportUrl")
                            && !attrs.contains_key("marketingUrl")
                    })
                    .unwrap_or(false)
            })
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        client(server.uri())
            .update_localization(
                "vloc-1",
                Some("Updated description."),
                None,
                None,
                None,
                None,
                Some("New stuff."),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn change_localization_sends_a_cleared_url_as_null() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/appStoreVersionLocalizations/vloc-1"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "data": {
                    "type": "appStoreVersionLocalizations",
                    "id": "vloc-1",
                    "attributes": {
                        "keywords": "notes,sync",
                        "supportUrl": null,
                        "marketingUrl": null
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let update = AppStoreLocalizationUpdate {
            keywords: AttributeChange::set(Some("notes,sync")),
            support_url: Some(AttributeChange::Clear),
            marketing_url: Some(AttributeChange::Clear),
            ..Default::default()
        };
        client(server.uri())
            .change_localization("vloc-1", &update)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn change_app_info_localization_privacy_sends_a_cleared_url_as_null() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/appInfoLocalizations/aloc-1"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "data": {
                    "type": "appInfoLocalizations",
                    "id": "aloc-1",
                    "attributes": {
                        "privacyPolicyUrl": "https://example.com/privacy",
                        "privacyChoicesUrl": null
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "appInfoLocalizations",
                    "id": "aloc-1",
                    "attributes": {
                        "locale": "en-US",
                        "name": "Aurora Notes",
                        "privacyPolicyUrl": "https://example.com/privacy",
                        "privacyChoicesUrl": null
                    }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let update = AppInfoLocalizationPrivacyUpdate {
            privacy_policy_url: AttributeChange::set(Some("https://example.com/privacy")),
            privacy_choices_url: Some(AttributeChange::Clear),
            privacy_policy_text: None,
        };
        let localization = client(server.uri())
            .change_app_info_localization_privacy("aloc-1", &update)
            .await
            .unwrap();
        assert_eq!(
            localization.privacy_policy_url.as_deref(),
            Some("https://example.com/privacy")
        );
        assert!(localization.privacy_choices_url.is_none());
    }

    #[tokio::test]
    async fn update_localization_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/appStoreVersionLocalizations/vloc-1"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .update_localization("vloc-1", Some("x"), None, None, None, None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn fetch_screenshot_sets_maps_sets_and_screenshots_from_included() {
        let server = MockServer::start().await;

        // A single page: one set with two screenshots resolved from `included[]`.
        // The first request must carry the `appScreenshots` include.
        Mock::given(method("GET"))
            .and(path(
                "/v1/appStoreVersionLocalizations/vloc-1/appScreenshotSets",
            ))
            .and(query_param("include", "appScreenshots"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "appScreenshotSets",
                    "id": "set-1",
                    "attributes": {
                        "screenshotDisplayType": "APP_IPHONE_67"
                    },
                    "relationships": {
                        "appScreenshots": {
                            "data": [
                                { "type": "appScreenshots", "id": "shot-1" },
                                { "type": "appScreenshots", "id": "shot-2" }
                            ]
                        }
                    }
                }],
                "included": [
                    {
                        "type": "appScreenshots",
                        "id": "shot-1",
                        "attributes": {
                            "fileName": "screen1.png",
                            "fileSize": 204800,
                            "imageAsset": {
                                "templateUrl": "https://cdn.example.com/shot/{w}x{h}.{f}",
                                "width": 1290,
                                "height": 2796
                            }
                        }
                    },
                    {
                        "type": "appScreenshots",
                        "id": "shot-2",
                        "attributes": {
                            "fileName": "screen2.png"
                        }
                    }
                ],
                "links": {}
            })))
            .mount(&server)
            .await;

        let sets = client(server.uri())
            .fetch_screenshot_sets("vloc-1")
            .await
            .unwrap();
        assert_eq!(sets.len(), 1);

        let set = &sets[0];
        assert_eq!(set.id, "set-1");
        assert_eq!(set.display_type.as_deref(), Some("APP_IPHONE_67"));
        // Screenshots resolved in relationship order.
        assert_eq!(set.screenshots.len(), 2);

        let first = &set.screenshots[0];
        assert_eq!(first.id, "shot-1");
        assert_eq!(first.file_name.as_deref(), Some("screen1.png"));
        assert_eq!(first.file_size, Some(204800));
        assert_eq!(first.width, Some(1290));
        assert_eq!(first.height, Some(2796));
        assert_eq!(
            first.image_url.as_deref(),
            Some("https://cdn.example.com/shot/1290x2796.png")
        );

        // A sparse screenshot (no image asset) → computed url absent.
        let second = &set.screenshots[1];
        assert_eq!(second.id, "shot-2");
        assert_eq!(second.file_name.as_deref(), Some("screen2.png"));
        assert!(second.file_size.is_none());
        assert!(second.width.is_none());
        assert!(second.height.is_none());
        assert!(second.image_url.is_none());
    }

    #[tokio::test]
    async fn fetch_screenshot_sets_paginates() {
        let server = MockServer::start().await;
        let next = format!(
            "{}/v1/appStoreVersionLocalizations/vloc-1/appScreenshotSets?cursor=PAGE2",
            server.uri()
        );

        Mock::given(method("GET"))
            .and(path(
                "/v1/appStoreVersionLocalizations/vloc-1/appScreenshotSets",
            ))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "appScreenshotSets",
                    "id": "set-1",
                    "attributes": { "screenshotDisplayType": "APP_IPHONE_67" },
                    "relationships": { "appScreenshots": { "data": [] } }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a set with no display type and no screenshots; no further page.
        Mock::given(method("GET"))
            .and(path(
                "/v1/appStoreVersionLocalizations/vloc-1/appScreenshotSets",
            ))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "appScreenshotSets",
                    "id": "set-2",
                    "attributes": {},
                    "relationships": {}
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let sets = client(server.uri())
            .fetch_screenshot_sets("vloc-1")
            .await
            .unwrap();
        assert_eq!(sets.len(), 2);
        assert_eq!(sets[0].id, "set-1");
        assert!(sets[0].screenshots.is_empty());
        assert_eq!(sets[1].id, "set-2");
        assert!(sets[1].display_type.is_none());
        assert!(sets[1].screenshots.is_empty());
    }

    #[tokio::test]
    async fn fetch_screenshot_sets_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(
                "/v1/appStoreVersionLocalizations/vloc-1/appScreenshotSets",
            ))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_screenshot_sets("vloc-1")
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn fetch_app_info_merges_two_requests() {
        let server = MockServer::start().await;

        // Request 1: the app-info resource with category/age-rating ids in its
        // relationships, the appStoreAgeRating attribute, and `included[]`
        // carrying the localizations + the age-rating declaration.
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/appInfos"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "appInfos",
                    "id": "info-1",
                    "attributes": { "appStoreAgeRating": "FOUR_PLUS" },
                    "relationships": {
                        "primaryCategory": { "data": { "type": "appCategories", "id": "CAT_PRIMARY" } },
                        "primarySubcategoryOne": { "data": { "type": "appCategories", "id": "SUB_PRIMARY" } },
                        "secondaryCategory": { "data": { "type": "appCategories", "id": "CAT_SECONDARY" } },
                        "secondarySubcategoryOne": { "data": { "type": "appCategories", "id": "SUB_SECONDARY" } },
                        "ageRatingDeclaration": { "data": { "type": "ageRatingDeclarations", "id": "decl-1" } }
                    }
                }],
                "included": [
                    {
                        "type": "appInfoLocalizations",
                        "id": "aloc-1",
                        "attributes": { "locale": "en-US", "name": "My App", "subtitle": "Best" }
                    },
                    {
                        "type": "ageRatingDeclarations",
                        "id": "decl-1",
                        "attributes": {
                            "gamblingSimulated": "NONE",
                            "violenceRealistic": "INFREQUENT_OR_MILD",
                            "isAdvertising": true,
                            "isGambling": false,
                            "isUnrestrictedWebAccess": true,
                            "isUserGeneratedContent": false,
                            "ageRatingOverrideV2": "NONE"
                        }
                    },
                    {
                        "type": "appCategories",
                        "id": "CAT_PRIMARY",
                        "attributes": {}
                    }
                ]
            })))
            .mount(&server)
            .await;

        // Request 2: the owning app's sku / primaryLocale / contentRightsDeclaration.
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1"))
            .and(query_param(
                "fields[apps]",
                "sku,primaryLocale,contentRightsDeclaration",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "apps",
                    "id": "app-1",
                    "attributes": {
                        "sku": "SKU123",
                        "primaryLocale": "en-US",
                        "contentRightsDeclaration": "DOES_NOT_USE_THIRD_PARTY_CONTENT"
                    }
                }
            })))
            .mount(&server)
            .await;

        let detail = client(server.uri()).fetch_app_info("app-1").await.unwrap();

        assert_eq!(detail.app_info_id, "info-1");
        assert_eq!(detail.app_id, "app-1");
        assert_eq!(detail.app_store_age_rating.as_deref(), Some("FOUR_PLUS"));

        // Category ids come from the app-info RELATIONSHIPS.
        assert_eq!(detail.primary_category_id.as_deref(), Some("CAT_PRIMARY"));
        assert_eq!(
            detail.primary_subcategory_one_id.as_deref(),
            Some("SUB_PRIMARY")
        );
        assert_eq!(
            detail.secondary_category_id.as_deref(),
            Some("CAT_SECONDARY")
        );
        assert_eq!(
            detail.secondary_subcategory_one_id.as_deref(),
            Some("SUB_SECONDARY")
        );
        assert_eq!(detail.age_rating_declaration_id.as_deref(), Some("decl-1"));

        // Localizations come from `included[]`.
        assert_eq!(detail.localizations.len(), 1);
        assert_eq!(detail.localizations[0].id, "aloc-1");
        assert_eq!(detail.localizations[0].name.as_deref(), Some("My App"));

        // Age rating resolved from `included[]` by the relationship id.
        let age_rating = detail.age_rating.expect("age rating present");
        assert_eq!(age_rating.id, "decl-1");
        assert_eq!(age_rating.gambling_simulated.as_deref(), Some("NONE"));
        assert_eq!(
            age_rating.violence_realistic.as_deref(),
            Some("INFREQUENT_OR_MILD")
        );
        assert_eq!(age_rating.is_advertising, Some(true));
        assert_eq!(age_rating.is_gambling, Some(false));
        assert_eq!(age_rating.is_unrestricted_web_access, Some(true));
        assert_eq!(age_rating.is_user_generated_content, Some(false));
        assert_eq!(age_rating.age_rating_override_v2.as_deref(), Some("NONE"));

        // App attributes come from the SECOND request.
        assert_eq!(detail.sku.as_deref(), Some("SKU123"));
        assert_eq!(detail.primary_locale.as_deref(), Some("en-US"));
        assert_eq!(
            detail.content_rights_declaration.as_deref(),
            Some("DOES_NOT_USE_THIRD_PARTY_CONTENT")
        );
    }

    #[tokio::test]
    async fn fetch_app_info_errors_when_no_app_info() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/appInfos"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [], "included": []
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_app_info("app-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    #[tokio::test]
    async fn fetch_app_info_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/appInfos"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_app_info("app-1")
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    /// The Stores listings read: ONE request, only the localizations
    /// included, every app info kept with its state and its own
    /// localizations (no `limit=1`, no second `/v1/apps/{id}` request; an
    /// unmounted request fails the test).
    #[tokio::test]
    async fn fetch_app_info_listings_is_one_light_request() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/appInfos"))
            .and(query_param("include", "appInfoLocalizations"))
            .and(query_param("limit[appInfoLocalizations]", "50"))
            .and(wiremock::matchers::query_param_is_missing("limit"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    {
                        "type": "appInfos",
                        "id": "ai-live",
                        "attributes": { "state": "READY_FOR_DISTRIBUTION", "appStoreState": "READY_FOR_SALE" },
                        "relationships": { "appInfoLocalizations": { "data": [
                            { "type": "appInfoLocalizations", "id": "l-live-en" }
                        ] } }
                    },
                    {
                        "type": "appInfos",
                        "id": "ai-edit",
                        "attributes": { "state": "PREPARE_FOR_SUBMISSION" },
                        "relationships": { "appInfoLocalizations": { "data": [
                            { "type": "appInfoLocalizations", "id": "l-edit-en" },
                            { "type": "appInfoLocalizations", "id": "l-edit-de" }
                        ] } }
                    }
                ],
                "included": [
                    { "type": "appInfoLocalizations", "id": "l-edit-de",
                      "attributes": { "locale": "de-DE", "name": "Entwurf" } },
                    { "type": "appInfoLocalizations", "id": "l-live-en",
                      "attributes": { "locale": "en-US", "name": "Live", "subtitle": "Sub" } },
                    { "type": "appInfoLocalizations", "id": "l-edit-en",
                      "attributes": { "locale": "en-US", "name": "Draft" } }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let infos = client(server.uri())
            .fetch_app_info_listings("app-1")
            .await
            .unwrap();

        let got: Vec<_> = infos
            .iter()
            .map(|i| {
                (
                    i.id.as_str(),
                    i.state.as_deref(),
                    i.app_store_state.as_deref(),
                    i.localizations
                        .iter()
                        .map(|l| (l.locale.as_str(), l.name.as_deref()))
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (
                    "ai-live",
                    Some("READY_FOR_DISTRIBUTION"),
                    Some("READY_FOR_SALE"),
                    vec![("en-US", Some("Live"))]
                ),
                (
                    "ai-edit",
                    Some("PREPARE_FOR_SUBMISSION"),
                    None,
                    vec![("de-DE", Some("Entwurf")), ("en-US", Some("Draft"))]
                ),
            ]
        );
    }

    /// A single app info without relationship linkage still gets every
    /// included localization; no app info is an empty list, not an error.
    #[tokio::test]
    async fn fetch_app_info_listings_without_linkage_or_app_infos() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps/one/appInfos"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "appInfos", "id": "ai", "attributes": {} }],
                "included": [{ "type": "appInfoLocalizations", "id": "l",
                               "attributes": { "locale": "en-US" } }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/apps/none/appInfos"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": [] })),
            )
            .mount(&server)
            .await;

        let client = client(server.uri());
        let one = client.fetch_app_info_listings("one").await.unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].localizations.len(), 1);
        assert!(client
            .fetch_app_info_listings("none")
            .await
            .unwrap()
            .is_empty());
    }

    /// Finding: the Stores facet followed every builds page although its docs
    /// said one page of 50. Page 2 is mounted with `expect(0)`.
    #[tokio::test]
    async fn stores_builds_read_a_single_newest_first_page() {
        use crate::providers::appstore::stores::AppStoreSource;

        let server = MockServer::start().await;
        let next = format!("{}/v1/builds?cursor=PAGE2", server.uri());
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("filter[app]", "APP1"))
            .and(query_param("sort", "-uploadedDate"))
            .and(query_param("limit", "50"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "builds", "id": "build-1", "attributes": { "version": "7" } }],
                "links": { "next": next }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "builds", "id": "build-2", "attributes": {} }]
            })))
            .expect(0)
            .mount(&server)
            .await;

        let builds = AppStoreSource::builds(&client(server.uri()), "APP1")
            .await
            .unwrap();
        let ids: Vec<_> = builds.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["build-1"]);
    }

    #[tokio::test]
    async fn fetch_app_categories_maps_subcategory_ids() {
        let server = MockServer::start().await;
        let next = format!(
            "{}/v1/appCategories?filter[platforms]=IOS&exists[parent]=false&include=subcategories&cursor=PAGE2",
            server.uri()
        );

        // Page 1: a top-level category with two subcategory relationships.
        Mock::given(method("GET"))
            .and(path("/v1/appCategories"))
            .and(query_param("filter[platforms]", "IOS"))
            .and(query_param("exists[parent]", "false"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "appCategories",
                    "id": "GAMES",
                    "relationships": {
                        "subcategories": {
                            "data": [
                                { "type": "appCategories", "id": "GAMES_ACTION" },
                                { "type": "appCategories", "id": "GAMES_PUZZLE" }
                            ]
                        }
                    }
                }],
                "included": [
                    { "type": "appCategories", "id": "GAMES_ACTION", "attributes": {} },
                    { "type": "appCategories", "id": "GAMES_PUZZLE", "attributes": {} }
                ],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a category with no subcategories, and no further page.
        Mock::given(method("GET"))
            .and(path("/v1/appCategories"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "appCategories",
                    "id": "UTILITIES",
                    "relationships": { "subcategories": { "data": [] } }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let categories = client(server.uri()).fetch_app_categories().await.unwrap();
        assert_eq!(categories.len(), 2);
        assert_eq!(categories[0].id, "GAMES");
        assert_eq!(
            categories[0].subcategory_ids,
            vec!["GAMES_ACTION".to_string(), "GAMES_PUZZLE".to_string()]
        );
        assert_eq!(categories[1].id, "UTILITIES");
        assert!(categories[1].subcategory_ids.is_empty());
    }

    #[tokio::test]
    async fn update_app_info_category_sends_only_some_relationships() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/appInfos/info-1"))
            // Provided relationships must be present.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appInfos",
                    "id": "info-1",
                    "relationships": {
                        "primaryCategory": { "data": { "type": "appCategories", "id": "GAMES" } },
                        "secondaryCategory": { "data": { "type": "appCategories", "id": "UTILITIES" } }
                    }
                }
            })))
            // Omitted relationships must NOT be present (not sent as null).
            .and(|req: &wiremock::Request| {
                let value: serde_json::Value = match serde_json::from_slice(&req.body) {
                    Ok(value) => value,
                    Err(_) => return false,
                };
                value
                    .get("data")
                    .and_then(|d| d.get("relationships"))
                    .and_then(|r| r.as_object())
                    .map(|rels| {
                        !rels.contains_key("primarySubcategoryOne")
                            && !rels.contains_key("secondarySubcategoryOne")
                    })
                    .unwrap_or(false)
            })
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        client(server.uri())
            .update_app_info_category("info-1", Some("GAMES"), None, Some("UTILITIES"), None)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn update_app_sends_only_some_attributes() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/apps/app-1"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "apps",
                    "id": "app-1",
                    "attributes": { "primaryLocale": "pt-BR" }
                }
            })))
            // `contentRightsDeclaration` must be absent when `None`.
            .and(|req: &wiremock::Request| {
                let value: serde_json::Value = match serde_json::from_slice(&req.body) {
                    Ok(value) => value,
                    Err(_) => return false,
                };
                value
                    .get("data")
                    .and_then(|d| d.get("attributes"))
                    .and_then(|a| a.as_object())
                    .map(|attrs| !attrs.contains_key("contentRightsDeclaration"))
                    .unwrap_or(false)
            })
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        client(server.uri())
            .update_app("app-1", None, Some("pt-BR"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn update_age_rating_sends_all_eighteen_attributes() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/ageRatingDeclarations/decl-1"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "ageRatingDeclarations",
                    "id": "decl-1",
                    "attributes": {
                        "alcoholTobaccoOrDrugUseOrReferences": "NONE",
                        "contests": "NONE",
                        "gamblingSimulated": "NONE",
                        "gunsOrOtherWeapons": "NONE",
                        "medicalOrTreatmentInformation": "NONE",
                        "profanityOrCrudeHumor": "NONE",
                        "sexualContentGraphicAndNudity": "NONE",
                        "sexualContentOrNudity": "NONE",
                        "horrorOrFearThemes": "NONE",
                        "matureOrSuggestiveThemes": "NONE",
                        "violenceCartoonOrFantasy": "NONE",
                        "violenceRealistic": "NONE",
                        "violenceRealisticProlongedGraphicOrSadistic": "NONE",
                        "isAdvertising": true,
                        "isGambling": false,
                        "isUnrestrictedWebAccess": true,
                        "isUserGeneratedContent": false,
                        "ageRatingOverrideV2": "NONE"
                    }
                }
            })))
            // Assert all 18 attribute keys are present.
            .and(|req: &wiremock::Request| {
                let value: serde_json::Value = match serde_json::from_slice(&req.body) {
                    Ok(value) => value,
                    Err(_) => return false,
                };
                value
                    .get("data")
                    .and_then(|d| d.get("attributes"))
                    .and_then(|a| a.as_object())
                    .map(|attrs| attrs.len() == 18)
                    .unwrap_or(false)
            })
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        client(server.uri())
            .update_age_rating(
                "decl-1", "NONE", "NONE", "NONE", "NONE", "NONE", "NONE", "NONE", "NONE", "NONE",
                "NONE", "NONE", "NONE", "NONE", true, false, true, false, "NONE",
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn fetch_icon_url_computes_from_latest_build() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("filter[app]", "app-1"))
            .and(query_param("sort", "-uploadedDate"))
            .and(query_param("limit", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "builds",
                    "id": "build-1",
                    "attributes": {
                        "iconAssetToken": {
                            "templateUrl": "https://img.example.com/{w}x{h}.{f}",
                            "width": 1024,
                            "height": 1024
                        }
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let url = client(server.uri()).fetch_icon_url("app-1").await.unwrap();
        assert_eq!(
            url.as_deref(),
            Some("https://img.example.com/1024x1024.png")
        );
    }

    #[tokio::test]
    async fn fetch_icon_url_returns_none_when_no_build() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("filter[app]", "app-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [], "links": {}
            })))
            .mount(&server)
            .await;

        let url = client(server.uri()).fetch_icon_url("app-1").await.unwrap();
        assert!(url.is_none());
    }

    #[tokio::test]
    async fn fetch_beta_app_review_detail_maps_all_fields() {
        let server = MockServer::start().await;

        // The singular app-relationship endpoint returns a single-resource
        // document with every attribute populated.
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/betaAppReviewDetail"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "betaAppReviewDetails",
                    "id": "detail-1",
                    "attributes": {
                        "contactFirstName": "Ada",
                        "contactLastName": "Lovelace",
                        "contactEmail": "ada@example.com",
                        "contactPhone": "+15551234567",
                        "demoAccountName": "demo-user",
                        "demoAccountPassword": "s3cr3t",
                        "demoAccountRequired": true,
                        "notes": "Use the demo account to reach the paywall."
                    }
                }
            })))
            .mount(&server)
            .await;

        let detail = client(server.uri())
            .fetch_beta_app_review_detail("app-1")
            .await
            .unwrap();

        assert_eq!(detail.id, "detail-1");
        assert_eq!(detail.contact_first_name.as_deref(), Some("Ada"));
        assert_eq!(detail.contact_last_name.as_deref(), Some("Lovelace"));
        assert_eq!(detail.contact_email.as_deref(), Some("ada@example.com"));
        assert_eq!(detail.contact_phone.as_deref(), Some("+15551234567"));
        assert_eq!(detail.demo_account_name.as_deref(), Some("demo-user"));
        assert_eq!(detail.demo_account_password.as_deref(), Some("s3cr3t"));
        assert_eq!(detail.is_demo_account_required, Some(true));
        assert_eq!(
            detail.notes.as_deref(),
            Some("Use the demo account to reach the paywall.")
        );
    }

    #[tokio::test]
    async fn fetch_beta_app_review_detail_handles_missing_attributes() {
        let server = MockServer::start().await;

        // A sparse detail: only `id` present, attributes object empty/absent,
        // exercising the all-`None` mapping path.
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/betaAppReviewDetail"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "betaAppReviewDetails",
                    "id": "detail-2"
                }
            })))
            .mount(&server)
            .await;

        let detail = client(server.uri())
            .fetch_beta_app_review_detail("app-1")
            .await
            .unwrap();

        assert_eq!(detail.id, "detail-2");
        assert!(detail.contact_first_name.is_none());
        assert!(detail.contact_last_name.is_none());
        assert!(detail.contact_email.is_none());
        assert!(detail.contact_phone.is_none());
        assert!(detail.demo_account_name.is_none());
        assert!(detail.demo_account_password.is_none());
        assert!(detail.is_demo_account_required.is_none());
        assert!(detail.notes.is_none());
    }

    #[tokio::test]
    async fn fetch_beta_app_review_detail_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/betaAppReviewDetail"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_beta_app_review_detail("app-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    #[tokio::test]
    async fn update_beta_app_review_detail_patches_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/betaAppReviewDetails/detail-1"))
            // Only the provided attributes should be present; no relationships.
            // `demoAccountRequired` is sent as a bool.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "betaAppReviewDetails",
                    "id": "detail-1",
                    "attributes": {
                        "contactEmail": "ada@example.com",
                        "demoAccountRequired": false
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "betaAppReviewDetails",
                    "id": "detail-1",
                    "attributes": {
                        "contactFirstName": "Ada",
                        "contactLastName": "Lovelace",
                        "contactEmail": "ada@example.com",
                        "contactPhone": "+15551234567",
                        "demoAccountName": "demo-user",
                        "demoAccountPassword": "s3cr3t",
                        "demoAccountRequired": false,
                        "notes": "No demo account needed."
                    }
                }
            })))
            .mount(&server)
            .await;

        let detail = client(server.uri())
            .update_beta_app_review_detail(
                "detail-1",
                None,
                None,
                Some("ada@example.com"),
                None,
                None,
                None,
                Some(false),
                None,
            )
            .await
            .unwrap();

        assert_eq!(detail.id, "detail-1");
        assert_eq!(detail.contact_email.as_deref(), Some("ada@example.com"));
        assert_eq!(detail.is_demo_account_required, Some(false));
        assert_eq!(detail.notes.as_deref(), Some("No demo account needed."));
    }

    #[tokio::test]
    async fn update_beta_app_review_detail_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/betaAppReviewDetails/detail-1"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .update_beta_app_review_detail(
                "detail-1", None, None, None, None, None, None, None, None,
            )
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn update_beta_app_review_detail_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/betaAppReviewDetails/detail-1"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .update_beta_app_review_detail(
                "detail-1",
                Some("Ada"),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    #[tokio::test]
    async fn fetch_app_review_detail_maps_all_fields() {
        let server = MockServer::start().await;

        // The version's singular relationship endpoint returns a single-resource
        // document with every attribute populated.
        Mock::given(method("GET"))
            .and(path("/v1/appStoreVersions/ver-1/appStoreReviewDetail"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "appStoreReviewDetails",
                    "id": "detail-1",
                    "attributes": {
                        "contactFirstName": "Ada",
                        "contactLastName": "Lovelace",
                        "contactEmail": "ada@example.com",
                        "contactPhone": "+15551234567",
                        "notes": "Use the demo account to reach the paywall.",
                        "demoAccountName": "demo-user",
                        "demoAccountPassword": "s3cr3t",
                        "demoAccountRequired": true
                    }
                }
            })))
            .mount(&server)
            .await;

        let detail = client(server.uri())
            .fetch_app_review_detail("ver-1")
            .await
            .unwrap()
            .expect("expected an app review detail");

        assert_eq!(detail.id, "detail-1");
        assert_eq!(detail.contact_first_name.as_deref(), Some("Ada"));
        assert_eq!(detail.contact_last_name.as_deref(), Some("Lovelace"));
        assert_eq!(detail.contact_email.as_deref(), Some("ada@example.com"));
        assert_eq!(detail.contact_phone.as_deref(), Some("+15551234567"));
        assert_eq!(
            detail.notes.as_deref(),
            Some("Use the demo account to reach the paywall.")
        );
        assert_eq!(detail.demo_account_name.as_deref(), Some("demo-user"));
        assert_eq!(detail.demo_account_password.as_deref(), Some("s3cr3t"));
        assert_eq!(detail.is_demo_account_required, Some(true));
    }

    #[tokio::test]
    async fn fetch_app_review_detail_returns_none_when_data_null() {
        let server = MockServer::start().await;

        // ASC may return a document with a null `data` when no app review detail
        // is attached to the version.
        Mock::given(method("GET"))
            .and(path("/v1/appStoreVersions/ver-1/appStoreReviewDetail"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": null
            })))
            .mount(&server)
            .await;

        let detail = client(server.uri())
            .fetch_app_review_detail("ver-1")
            .await
            .unwrap();
        assert!(detail.is_none());
    }

    #[tokio::test]
    async fn fetch_app_review_detail_returns_none_on_404() {
        let server = MockServer::start().await;

        // A 404 (no app-review-detail relationship) resolves to `Ok(None)`.
        Mock::given(method("GET"))
            .and(path("/v1/appStoreVersions/ver-1/appStoreReviewDetail"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let detail = client(server.uri())
            .fetch_app_review_detail("ver-1")
            .await
            .unwrap();
        assert!(detail.is_none());
    }

    #[tokio::test]
    async fn update_app_review_detail_patches_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            // Note the PLURAL path resource, distinct from the singular
            // relationship segment used by the fetch.
            .and(path("/v1/appStoreReviewDetails/detail-1"))
            // Only the provided attributes should be present; no relationships.
            // `demoAccountRequired` is sent as a bool.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "appStoreReviewDetails",
                    "id": "detail-1",
                    "attributes": {
                        "contactEmail": "ada@example.com",
                        "notes": "No demo account needed.",
                        "demoAccountRequired": false
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "appStoreReviewDetails",
                    "id": "detail-1",
                    "attributes": {
                        "contactFirstName": "Ada",
                        "contactLastName": "Lovelace",
                        "contactEmail": "ada@example.com",
                        "contactPhone": "+15551234567",
                        "notes": "No demo account needed.",
                        "demoAccountName": "demo-user",
                        "demoAccountPassword": "s3cr3t",
                        "demoAccountRequired": false
                    }
                }
            })))
            .mount(&server)
            .await;

        let detail = client(server.uri())
            .update_app_review_detail(
                "detail-1",
                None,
                None,
                Some("ada@example.com"),
                None,
                Some("No demo account needed."),
                None,
                None,
                Some(false),
            )
            .await
            .unwrap();

        assert_eq!(detail.id, "detail-1");
        assert_eq!(detail.contact_email.as_deref(), Some("ada@example.com"));
        assert_eq!(detail.notes.as_deref(), Some("No demo account needed."));
        assert_eq!(detail.is_demo_account_required, Some(false));
    }

    #[tokio::test]
    async fn update_app_review_detail_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/appStoreReviewDetails/detail-1"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .update_app_review_detail("detail-1", None, None, None, None, None, None, None, None)
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn update_app_review_detail_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/appStoreReviewDetails/detail-1"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .update_app_review_detail(
                "detail-1",
                Some("Ada"),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    #[tokio::test]
    async fn create_app_review_detail_posts_the_version_and_only_the_given_attributes() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/appStoreReviewDetails"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "data": {
                    "type": "appStoreReviewDetails",
                    "attributes": {
                        "contactFirstName": "Ada",
                        "contactEmail": "ada@example.com",
                        "demoAccountRequired": false
                    },
                    "relationships": {
                        "appStoreVersion": {
                            "data": { "type": "appStoreVersions", "id": "ver-1" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "appStoreReviewDetails",
                    "id": "detail-new",
                    "attributes": {
                        "contactFirstName": "Ada",
                        "contactEmail": "ada@example.com",
                        "demoAccountRequired": false
                    }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let detail = client(server.uri())
            .create_app_review_detail(
                "ver-1",
                Some("Ada"),
                None,
                Some("ada@example.com"),
                None,
                None,
                None,
                None,
                Some(false),
            )
            .await
            .unwrap();

        assert_eq!(detail.id, "detail-new");
        assert_eq!(detail.contact_first_name.as_deref(), Some("Ada"));
        assert_eq!(detail.contact_email.as_deref(), Some("ada@example.com"));
        assert!(detail.contact_last_name.is_none());
        assert_eq!(detail.is_demo_account_required, Some(false));
    }

    #[tokio::test]
    async fn create_app_review_detail_sends_every_attribute_under_its_own_name() {
        let server = MockServer::start().await;
        let attributes = serde_json::json!({
            "contactFirstName": "Ada",
            "contactLastName": "Lovelace",
            "contactEmail": "ada@example.com",
            "contactPhone": "+15551234567",
            "notes": "Use the demo account.",
            "demoAccountName": "demo-user",
            "demoAccountPassword": "fake-demo-pass",
            "demoAccountRequired": true
        });
        Mock::given(method("POST"))
            .and(path("/v1/appStoreReviewDetails"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "appStoreReviewDetails", "id": "detail-new" }
            })))
            .mount(&server)
            .await;

        client(server.uri())
            .create_app_review_detail(
                "ver-1",
                Some("Ada"),
                Some("Lovelace"),
                Some("ada@example.com"),
                Some("+15551234567"),
                Some("Use the demo account."),
                Some("demo-user"),
                Some("fake-demo-pass"),
                Some(true),
            )
            .await
            .unwrap();

        let requests = server.received_requests().await.unwrap();
        let post = requests
            .iter()
            .find(|r| r.url.path() == "/v1/appStoreReviewDetails")
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&post.body).unwrap();
        assert_eq!(body["data"]["attributes"], attributes);
    }

    #[tokio::test]
    async fn create_app_review_detail_surfaces_errors() {
        for (status, body) in [
            (409, "a detail already exists"),
            (403, "The agreement is pending."),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/appStoreReviewDetails"))
                .respond_with(
                    ResponseTemplate::new(status).set_body_json(serde_json::json!({
                        "errors": [{ "detail": body }]
                    })),
                )
                .mount(&server)
                .await;

            let err = client(server.uri())
                .create_app_review_detail("ver-1", None, None, None, None, None, None, None, None)
                .await
                .unwrap_err();
            match status {
                409 => assert!(
                    matches!(err, StackError::Http { status: 409, .. }),
                    "{err:?}"
                ),
                _ => assert!(
                    matches!(err, StackError::PendingAgreements { .. }),
                    "{err:?}"
                ),
            }
        }
    }

    // -----------------------------------------------------------------------
    // Users & user invitations
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn fetch_team_members_maps_basic_fields() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/users"))
            .and(query_param(
                "fields[users]",
                "firstName,lastName,username,roles",
            ))
            .and(query_param("limit", "200"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "users",
                    "id": "user-1",
                    "attributes": {
                        "firstName": "Ada",
                        "lastName": "Lovelace",
                        "username": "ada@example.com",
                        "roles": ["ADMIN", "DEVELOPER"]
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let members = client(server.uri()).fetch_team_members().await.unwrap();
        assert_eq!(
            members,
            vec![TeamMemberInfo {
                id: "user-1".into(),
                first_name: Some("Ada".into()),
                last_name: Some("Lovelace".into()),
                username: Some("ada@example.com".into()),
                roles: vec!["ADMIN".into(), "DEVELOPER".into()],
            }]
        );
    }

    #[tokio::test]
    async fn fetch_team_members_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/users"))
            .respond_with(ResponseTemplate::new(403).set_body_string("You have pending agreements"))
            .mount(&server)
            .await;

        let err = client(server.uri()).fetch_team_members().await.unwrap_err();
        assert!(matches!(err, StackError::PendingAgreements { .. }));
    }

    #[tokio::test]
    async fn fetch_users_merges_active_and_pending() {
        let server = MockServer::start().await;

        // Active members: email comes from `username`, is_pending = false.
        Mock::given(method("GET"))
            .and(path("/v1/users"))
            .and(query_param(
                "fields[users]",
                "firstName,lastName,username,roles,allAppsVisible,provisioningAllowed",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "users",
                    "id": "user-1",
                    "attributes": {
                        "firstName": "Ada",
                        "lastName": "Lovelace",
                        "username": "ada@example.com",
                        "roles": ["ADMIN"],
                        "allAppsVisible": true,
                        "provisioningAllowed": false
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        // Pending invitations: email + expirationDate from the invitation,
        // is_pending = true.
        Mock::given(method("GET"))
            .and(path("/v1/userInvitations"))
            .and(query_param(
                "fields[userInvitations]",
                "firstName,lastName,email,roles,allAppsVisible,provisioningAllowed,expirationDate",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "userInvitations",
                    "id": "invite-1",
                    "attributes": {
                        "firstName": "Grace",
                        "lastName": "Hopper",
                        "email": "grace@example.com",
                        "roles": ["DEVELOPER"],
                        "allAppsVisible": false,
                        "provisioningAllowed": true,
                        "expirationDate": "2026-07-01T00:00:00Z"
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let users = client(server.uri()).fetch_users().await.unwrap();
        assert_eq!(users.len(), 2);
        // Active first, then pending.
        assert_eq!(
            users[0],
            UserInfo {
                id: "user-1".into(),
                first_name: Some("Ada".into()),
                last_name: Some("Lovelace".into()),
                email: Some("ada@example.com".into()),
                roles: vec!["ADMIN".into()],
                all_apps_visible: true,
                provisioning_allowed: false,
                is_pending: false,
                expiration_date: None,
            }
        );
        assert_eq!(
            users[1],
            UserInfo {
                id: "invite-1".into(),
                first_name: Some("Grace".into()),
                last_name: Some("Hopper".into()),
                email: Some("grace@example.com".into()),
                roles: vec!["DEVELOPER".into()],
                all_apps_visible: false,
                provisioning_allowed: true,
                is_pending: true,
                expiration_date: Some("2026-07-01T00:00:00Z".into()),
            }
        );
    }

    #[tokio::test]
    async fn invite_user_posts_expected_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/userInvitations"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "userInvitations",
                    "attributes": {
                        "email": "new@example.com",
                        "firstName": "New",
                        "lastName": "User",
                        "roles": ["APP_MANAGER", "DEVELOPER"],
                        "allAppsVisible": true,
                        "provisioningAllowed": false
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "userInvitations", "id": "invite-9", "attributes": {} }
            })))
            .mount(&server)
            .await;

        let roles = vec!["APP_MANAGER".to_string(), "DEVELOPER".to_string()];
        assert!(client(server.uri())
            .invite_user("new@example.com", "New", "User", &roles, true, false)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn delete_user_active_hits_users_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/users/user-1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .delete_user("user-1", false)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn delete_user_pending_hits_user_invitations_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/userInvitations/invite-1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .delete_user("invite-1", true)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn delete_user_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/users/user-1"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .delete_user("user-1", false)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    #[tokio::test]
    async fn update_user_patches_expected_body() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/users/user-1"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "users",
                    "id": "user-1",
                    "attributes": {
                        "roles": ["APP_MANAGER", "DEVELOPER"],
                        "allAppsVisible": false,
                        "provisioningAllowed": true
                    }
                }
            })))
            // ASC answers 200 with the updated resource; any 2xx is success.
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "users", "id": "user-1", "attributes": {} }
            })))
            .mount(&server)
            .await;

        let roles = vec!["APP_MANAGER".to_string(), "DEVELOPER".to_string()];
        assert!(client(server.uri())
            .update_user("user-1", &roles, false, true)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn update_user_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/users/user-1"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let roles = vec!["DEVELOPER".to_string()];
        let err = client(server.uri())
            .update_user("user-1", &roles, true, false)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn fetch_user_visible_apps_collects_ids_and_paginates() {
        let server = MockServer::start().await;
        let next = format!(
            "{}/v1/users/user-1/relationships/visibleApps?cursor=PAGE2",
            server.uri()
        );

        // Page 1: two linkage ids plus the `links.next` cursor.
        Mock::given(method("GET"))
            .and(path("/v1/users/user-1/relationships/visibleApps"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    { "type": "apps", "id": "app-1" },
                    { "type": "apps", "id": "app-2" }
                ],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: the cursor encoded in `links.next` is fetched verbatim.
        Mock::given(method("GET"))
            .and(path("/v1/users/user-1/relationships/visibleApps"))
            .and(query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [ { "type": "apps", "id": "app-3" } ],
                "links": {}
            })))
            .mount(&server)
            .await;

        let app_ids = client(server.uri())
            .fetch_user_visible_apps("user-1")
            .await
            .unwrap();
        assert_eq!(app_ids, vec!["app-1", "app-2", "app-3"]);
    }

    #[tokio::test]
    async fn fetch_user_visible_apps_returns_empty_when_none() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/users/user-1/relationships/visibleApps"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [],
                "links": {}
            })))
            .mount(&server)
            .await;

        let app_ids = client(server.uri())
            .fetch_user_visible_apps("user-1")
            .await
            .unwrap();
        assert!(app_ids.is_empty());
    }

    #[tokio::test]
    async fn fetch_user_visible_apps_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/users/user-1/relationships/visibleApps"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .fetch_user_visible_apps("user-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn update_user_visible_apps_patches_linkage_array() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/users/user-1/relationships/visibleApps"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": [
                    { "type": "apps", "id": "app-1" },
                    { "type": "apps", "id": "app-2" }
                ]
            })))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        let app_ids = vec!["app-1".to_string(), "app-2".to_string()];
        assert!(client(server.uri())
            .update_user_visible_apps("user-1", &app_ids)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn update_user_visible_apps_clears_with_empty_array() {
        let server = MockServer::start().await;
        // Full-replace with an empty `data` array clears the relationship.
        Mock::given(method("PATCH"))
            .and(path("/v1/users/user-1/relationships/visibleApps"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": []
            })))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .update_user_visible_apps("user-1", &[])
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn update_user_visible_apps_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/users/user-1/relationships/visibleApps"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let app_ids = vec!["app-1".to_string()];
        let err = client(server.uri())
            .update_user_visible_apps("user-1", &app_ids)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    // -----------------------------------------------------------------------
    // Debug logger (HTTP tracing)
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn debug_logger_traces_get_request_and_response() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [], "links": {}
            })))
            .mount(&server)
            .await;

        let logger = Arc::new(CapturingLogger::default());
        let client = client_with_logger(server.uri(), logger.clone());
        client.fetch_apps().await.unwrap();

        let messages = logger.messages();
        // One request line and one response line per HTTP call.
        let request = messages
            .iter()
            .find(|m| m.starts_with("[RustCore] → request"))
            .expect("a request trace line");
        // Runnable cURL: method + full request URL.
        assert!(request.contains("curl -X GET"));
        assert!(request.contains(&format!("{}/v1/apps", server.uri())));
        // The Authorization bearer header is included verbatim (opt-in debug sink).
        assert!(request.contains("authorization: Bearer "));
        // A GET has no body → no `-d` line.
        assert!(!request.contains("-d '"));

        let response = messages
            .iter()
            .find(|m| m.starts_with("[RustCore] ← "))
            .expect("a response trace line");
        assert!(response.contains("200"));
    }

    #[tokio::test]
    async fn debug_logger_traces_post_body_as_pretty_json() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/customerReviewResponses"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "customerReviewResponses",
                    "id": "resp-1",
                    "attributes": { "responseBody": "Thanks!", "state": "PUBLISHED" }
                }
            })))
            .mount(&server)
            .await;

        let logger = Arc::new(CapturingLogger::default());
        let client = client_with_logger(server.uri(), logger.clone());
        client.reply_to_review("rev-1", "Thanks!").await.unwrap();

        let messages = logger.messages();
        let request = messages
            .iter()
            .find(|m| m.starts_with("[RustCore] → request"))
            .expect("a request trace line");
        assert!(request.contains("curl -X POST"));
        assert!(request.contains(&format!("{}/v1/customerReviewResponses", server.uri())));
        // The JSON body is rendered with a `-d` line and pretty-printed (the
        // pretty form spans multiple indented lines and quotes the attribute).
        assert!(request.contains("-d '"));
        assert!(request.contains("\"responseBody\": \"Thanks!\""));

        let response = messages
            .iter()
            .find(|m| m.starts_with("[RustCore] ← "))
            .expect("a response trace line");
        assert!(response.contains("201"));
        // The response body is pretty-printed JSON as well.
        assert!(response.contains("\"id\": \"resp-1\""));
    }

    #[tokio::test]
    async fn no_logger_by_default_works_without_tracing() {
        // The default `new(auth)` path (no logger) must behave exactly as before:
        // the call succeeds and nothing is logged (there is nowhere to log to).
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "apps",
                    "id": "111",
                    "attributes": { "name": "Foo", "bundleId": "com.foo" }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        // `client(..)` uses `with_base_url`, whose `debug_logger` defaults to None.
        let apps = client(server.uri()).fetch_apps().await.unwrap();
        assert_eq!(apps.len(), 1);
    }

    // -----------------------------------------------------------------------
    // Devices
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn fetch_devices_maps_all_fields_and_paginates() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/devices?cursor=PAGE2", server.uri());

        // Page 1: a fully-populated device; assert the sort/limit query is sent.
        Mock::given(prov::method("GET"))
            .and(path("/v1/devices"))
            .and(prov::query_param("sort", "name"))
            .and(prov::query_param("limit", "200"))
            .and(prov::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "devices",
                    "id": "dev-1",
                    "attributes": {
                        "name": "Alice iPhone",
                        "udid": "00008030-ABC",
                        "platform": "IOS",
                        "deviceClass": "IPHONE",
                        "model": "iPhone 15 Pro",
                        "status": "ENABLED",
                        "addedDate": "2026-03-01T12:00:00Z"
                    }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a device with missing `name`/`status` — the fallbacks apply.
        Mock::given(prov::method("GET"))
            .and(path("/v1/devices"))
            .and(prov::query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "devices",
                    "id": "dev-2",
                    "attributes": {
                        "udid": "00008030-DEF",
                        "platform": "MAC_OS"
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let devices = client(server.uri()).fetch_devices().await.unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!(
            devices[0],
            DeviceInfo {
                id: "dev-1".into(),
                name: "Alice iPhone".into(),
                udid: Some("00008030-ABC".into()),
                platform: Some("IOS".into()),
                device_class: Some("IPHONE".into()),
                model: Some("iPhone 15 Pro".into()),
                status: "ENABLED".into(),
                added_date: Some("2026-03-01T12:00:00Z".into()),
            }
        );
        // The second device exercises the non-optional fallbacks.
        assert_eq!(devices[1].id, "dev-2");
        assert_eq!(devices[1].name, "");
        assert_eq!(devices[1].status, "ENABLED");
        assert_eq!(devices[1].udid.as_deref(), Some("00008030-DEF"));
        assert_eq!(devices[1].platform.as_deref(), Some("MAC_OS"));
        assert!(devices[1].device_class.is_none());
        assert!(devices[1].added_date.is_none());
    }

    #[tokio::test]
    async fn fetch_devices_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(prov::method("GET"))
            .and(path("/v1/devices"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending acceptance." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri()).fetch_devices().await.unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn fetch_devices_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(prov::method("GET"))
            .and(path("/v1/devices"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let err = client(server.uri()).fetch_devices().await.unwrap_err();
        assert!(matches!(err, StackError::Http { status: 500, .. }));
    }

    #[tokio::test]
    async fn create_device_posts_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/devices"))
            // Assert the request carries the expected name/platform/udid attributes.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "devices",
                    "attributes": {
                        "name": "Bob iPad",
                        "platform": "IOS",
                        "udid": "00008030-XYZ"
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "devices",
                    "id": "dev-new",
                    "attributes": {
                        "name": "Bob iPad",
                        "udid": "00008030-XYZ",
                        "platform": "IOS",
                        "deviceClass": "IPAD",
                        "model": "iPad Pro",
                        "status": "ENABLED",
                        "addedDate": "2026-03-02T08:00:00Z"
                    }
                }
            })))
            .mount(&server)
            .await;

        let device = client(server.uri())
            .create_device("Bob iPad", "IOS", "00008030-XYZ")
            .await
            .unwrap();

        assert_eq!(device.id, "dev-new");
        assert_eq!(device.name, "Bob iPad");
        assert_eq!(device.udid.as_deref(), Some("00008030-XYZ"));
        assert_eq!(device.platform.as_deref(), Some("IOS"));
        assert_eq!(device.device_class.as_deref(), Some("IPAD"));
        assert_eq!(device.model.as_deref(), Some("iPad Pro"));
        assert_eq!(device.status, "ENABLED");
        assert_eq!(device.added_date.as_deref(), Some("2026-03-02T08:00:00Z"));
    }

    #[tokio::test]
    async fn create_device_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/devices"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_device("Bob iPad", "IOS", "00008030-XYZ")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn update_device_sends_only_name_when_status_absent() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/devices/dev-1"))
            // Only `name` must be present; `status` must be omitted entirely.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "devices",
                    "id": "dev-1",
                    "attributes": { "name": "Renamed" }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "devices", "id": "dev-1", "attributes": {} }
            })))
            .mount(&server)
            .await;

        let result = client(server.uri())
            .update_device("dev-1", Some("Renamed"), None)
            .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn update_device_sends_only_status_when_name_absent() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/devices/dev-1"))
            // Only `status` must be present; `name` must be omitted entirely.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "devices",
                    "id": "dev-1",
                    "attributes": { "status": "DISABLED" }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "devices", "id": "dev-1", "attributes": {} }
            })))
            .mount(&server)
            .await;

        let result = client(server.uri())
            .update_device("dev-1", None, Some("DISABLED"))
            .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn update_device_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/devices/dev-1"))
            .respond_with(ResponseTemplate::new(422).set_body_string("unprocessable"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .update_device("dev-1", Some("Renamed"), None)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 422, .. }));
    }

    // -----------------------------------------------------------------------
    // Bundle IDs
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn fetch_bundle_ids_maps_all_fields_and_paginates() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/bundleIds?cursor=PAGE2", server.uri());

        // Page 1: a fully-populated bundle id; assert the sort/limit query is sent.
        Mock::given(prov::method("GET"))
            .and(path("/v1/bundleIds"))
            .and(prov::query_param("sort", "name"))
            .and(prov::query_param("limit", "200"))
            .and(prov::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "bundleIds",
                    "id": "bid-1",
                    "attributes": {
                        "identifier": "com.example.app",
                        "name": "Example App",
                        "platform": "IOS",
                        "seedId": "SEED123"
                    }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a bundle id with missing identifier/name/platform — the
        // empty-string fallbacks apply, and `seedId` is absent.
        Mock::given(prov::method("GET"))
            .and(path("/v1/bundleIds"))
            .and(prov::query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "bundleIds",
                    "id": "bid-2",
                    "attributes": {}
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let bundle_ids = client(server.uri()).fetch_bundle_ids().await.unwrap();
        assert_eq!(bundle_ids.len(), 2);
        assert_eq!(
            bundle_ids[0],
            BundleIdInfo {
                id: "bid-1".into(),
                identifier: "com.example.app".into(),
                name: "Example App".into(),
                platform: "IOS".into(),
                seed_id: Some("SEED123".into()),
            }
        );
        // The second bundle id exercises the empty-string fallbacks + absent seed.
        assert_eq!(bundle_ids[1].id, "bid-2");
        assert_eq!(bundle_ids[1].identifier, "");
        assert_eq!(bundle_ids[1].name, "");
        assert_eq!(bundle_ids[1].platform, "");
        assert!(bundle_ids[1].seed_id.is_none());
    }

    #[tokio::test]
    async fn fetch_bundle_ids_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(prov::method("GET"))
            .and(path("/v1/bundleIds"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending acceptance." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri()).fetch_bundle_ids().await.unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn fetch_bundle_ids_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(prov::method("GET"))
            .and(path("/v1/bundleIds"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let err = client(server.uri()).fetch_bundle_ids().await.unwrap_err();
        assert!(matches!(err, StackError::Http { status: 500, .. }));
    }

    #[tokio::test]
    async fn create_bundle_id_posts_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/bundleIds"))
            // Assert the request carries name/platform/identifier attributes.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "bundleIds",
                    "attributes": {
                        "name": "Example App",
                        "platform": "IOS",
                        "identifier": "com.example.app"
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "bundleIds",
                    "id": "bid-new",
                    "attributes": {
                        "identifier": "com.example.app",
                        "name": "Example App",
                        "platform": "IOS",
                        "seedId": "SEED999"
                    }
                }
            })))
            .mount(&server)
            .await;

        let bundle_id = client(server.uri())
            .create_bundle_id("com.example.app", "Example App", "IOS")
            .await
            .unwrap();

        assert_eq!(
            bundle_id,
            BundleIdInfo {
                id: "bid-new".into(),
                identifier: "com.example.app".into(),
                name: "Example App".into(),
                platform: "IOS".into(),
                seed_id: Some("SEED999".into()),
            }
        );
    }

    #[tokio::test]
    async fn create_bundle_id_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/bundleIds"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_bundle_id("com.example.app", "Example App", "IOS")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn update_bundle_id_sends_only_name() {
        let server = MockServer::start().await;

        Mock::given(method("PATCH"))
            .and(path("/v1/bundleIds/bid-1"))
            // Only `name` must be present in the attributes.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "bundleIds",
                    "id": "bid-1",
                    "attributes": { "name": "Renamed" }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "bundleIds", "id": "bid-1", "attributes": {} }
            })))
            .mount(&server)
            .await;

        let result = client(server.uri())
            .update_bundle_id("bid-1", "Renamed")
            .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn update_bundle_id_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/bundleIds/bid-1"))
            .respond_with(ResponseTemplate::new(422).set_body_string("unprocessable"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .update_bundle_id("bid-1", "Renamed")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 422, .. }));
    }

    #[tokio::test]
    async fn delete_bundle_id_hits_bundle_ids_endpoint() {
        let server = MockServer::start().await;
        Mock::given(prov::method("DELETE"))
            .and(path("/v1/bundleIds/bid-1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri()).delete_bundle_id("bid-1").await.is_ok());
    }

    #[tokio::test]
    async fn delete_bundle_id_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(prov::method("DELETE"))
            .and(path("/v1/bundleIds/bid-1"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .delete_bundle_id("bid-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    #[tokio::test]
    async fn fetch_bundle_id_capabilities_maps_skips_empty_and_sends_no_limit() {
        let server = MockServer::start().await;
        let next = format!(
            "{}/v1/bundleIds/bid-1/bundleIdCapabilities?cursor=PAGE2",
            server.uri()
        );

        // Page 1: one valid capability + one with empty capabilityType (skipped) +
        // one with the attribute missing entirely (skipped). Assert NO `limit`
        // query param is sent — the relationship endpoint rejects it.
        Mock::given(prov::method("GET"))
            .and(path("/v1/bundleIds/bid-1/bundleIdCapabilities"))
            .and(prov::query_param_is_missing("limit"))
            .and(prov::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    {
                        "type": "bundleIdCapabilities",
                        "id": "cap-1",
                        "attributes": { "capabilityType": "PUSH_NOTIFICATIONS" }
                    },
                    {
                        "type": "bundleIdCapabilities",
                        "id": "cap-empty",
                        "attributes": { "capabilityType": "" }
                    },
                    {
                        "type": "bundleIdCapabilities",
                        "id": "cap-missing",
                        "attributes": {}
                    }
                ],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a newer, non-enum capability type passed through verbatim.
        Mock::given(prov::method("GET"))
            .and(path("/v1/bundleIds/bid-1/bundleIdCapabilities"))
            .and(prov::query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "bundleIdCapabilities",
                    "id": "cap-2",
                    "attributes": { "capabilityType": "FONT_INSTALLATION" }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let capabilities = client(server.uri())
            .fetch_bundle_id_capabilities("bid-1")
            .await
            .unwrap();

        // Only the two non-empty capabilities survive; the empty + missing are skipped.
        assert_eq!(capabilities.len(), 2);
        assert_eq!(
            capabilities[0],
            BundleIdCapabilityInfo {
                id: "cap-1".into(),
                capability_type: "PUSH_NOTIFICATIONS".into(),
            }
        );
        assert_eq!(
            capabilities[1],
            BundleIdCapabilityInfo {
                id: "cap-2".into(),
                capability_type: "FONT_INSTALLATION".into(),
            }
        );
    }

    #[tokio::test]
    async fn enable_capability_posts_and_maps() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/bundleIdCapabilities"))
            // Assert attributes.capabilityType + relationships.bundleId are sent.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "bundleIdCapabilities",
                    "attributes": { "capabilityType": "PUSH_NOTIFICATIONS" },
                    "relationships": {
                        "bundleId": {
                            "data": { "type": "bundleIds", "id": "bid-1" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "bundleIdCapabilities",
                    "id": "cap-new",
                    "attributes": { "capabilityType": "PUSH_NOTIFICATIONS" }
                }
            })))
            .mount(&server)
            .await;

        let capability = client(server.uri())
            .enable_capability("bid-1", "PUSH_NOTIFICATIONS")
            .await
            .unwrap();

        assert_eq!(
            capability,
            BundleIdCapabilityInfo {
                id: "cap-new".into(),
                capability_type: "PUSH_NOTIFICATIONS".into(),
            }
        );
    }

    #[tokio::test]
    async fn enable_capability_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/bundleIdCapabilities"))
            .respond_with(ResponseTemplate::new(422).set_body_string("unprocessable"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .enable_capability("bid-1", "PUSH_NOTIFICATIONS")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 422, .. }));
    }

    #[tokio::test]
    async fn disable_capability_hits_bundle_id_capabilities_endpoint() {
        let server = MockServer::start().await;
        Mock::given(prov::method("DELETE"))
            .and(path("/v1/bundleIdCapabilities/cap-1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .disable_capability("cap-1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn disable_capability_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(prov::method("DELETE"))
            .and(path("/v1/bundleIdCapabilities/cap-1"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .disable_capability("cap-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    // -----------------------------------------------------------------------
    // Certificates
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn fetch_certificates_maps_all_fields_and_paginates() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/certificates?cursor=PAGE2", server.uri());

        // Page 1: a fully-populated certificate; assert the sort/limit query is
        // sent and that the list omits certificate content (→ None).
        Mock::given(prov::method("GET"))
            .and(path("/v1/certificates"))
            .and(prov::query_param("sort", "displayName"))
            .and(prov::query_param("limit", "200"))
            .and(prov::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "certificates",
                    "id": "cert-1",
                    "attributes": {
                        "displayName": "Apple Distribution",
                        "name": "Acme Inc.",
                        "certificateType": "DISTRIBUTION",
                        "platform": "IOS",
                        "serialNumber": "ABC123",
                        "expirationDate": "2027-01-01T00:00:00Z",
                        // NB: wire key is `activated`, not `isActivated`.
                        "activated": true
                    }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a certificate with missing string attributes — the empty-string
        // fallbacks apply, `activated` defaults to false, optionals stay None.
        Mock::given(prov::method("GET"))
            .and(path("/v1/certificates"))
            .and(prov::query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "certificates",
                    "id": "cert-2",
                    "attributes": {}
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let certs = client(server.uri()).fetch_certificates().await.unwrap();
        assert_eq!(certs.len(), 2);
        assert_eq!(
            certs[0],
            CertificateInfo {
                id: "cert-1".into(),
                display_name: "Apple Distribution".into(),
                name: "Acme Inc.".into(),
                certificate_type: "DISTRIBUTION".into(),
                platform: Some("IOS".into()),
                serial_number: Some("ABC123".into()),
                expiration_date: Some("2027-01-01T00:00:00Z".into()),
                is_activated: true,
                // The list never includes certificate content.
                certificate_content: None,
            }
        );
        // The second certificate exercises the fallbacks + `activated` default.
        assert_eq!(certs[1].id, "cert-2");
        assert_eq!(certs[1].display_name, "");
        assert_eq!(certs[1].name, "");
        assert_eq!(certs[1].certificate_type, "");
        assert!(!certs[1].is_activated);
        assert!(certs[1].platform.is_none());
        assert!(certs[1].serial_number.is_none());
        assert!(certs[1].expiration_date.is_none());
        assert!(certs[1].certificate_content.is_none());
    }

    #[tokio::test]
    async fn fetch_certificates_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(prov::method("GET"))
            .and(path("/v1/certificates"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending acceptance." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri()).fetch_certificates().await.unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn fetch_certificates_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(prov::method("GET"))
            .and(path("/v1/certificates"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let err = client(server.uri()).fetch_certificates().await.unwrap_err();
        assert!(matches!(err, StackError::Http { status: 500, .. }));
    }

    #[tokio::test]
    async fn fetch_certificate_content_returns_content_and_sends_fields_query() {
        let server = MockServer::start().await;
        Mock::given(prov::method("GET"))
            .and(path("/v1/certificates/cert-1"))
            // The explicit fields[certificates] selector must be sent so the
            // single-resource doc includes certificateContent.
            .and(prov::query_param(
                "fields[certificates]",
                "certificateContent,displayName,name,certificateType,platform,serialNumber,expirationDate,activated",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "certificates",
                    "id": "cert-1",
                    "attributes": {
                        "certificateContent": "BASE64CONTENT=="
                    }
                }
            })))
            .mount(&server)
            .await;

        let content = client(server.uri())
            .fetch_certificate_content("cert-1")
            .await
            .unwrap();
        assert_eq!(content.as_deref(), Some("BASE64CONTENT=="));
    }

    #[tokio::test]
    async fn fetch_certificate_content_returns_none_when_absent() {
        let server = MockServer::start().await;
        Mock::given(prov::method("GET"))
            .and(path("/v1/certificates/cert-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "certificates",
                    "id": "cert-1",
                    "attributes": {}
                }
            })))
            .mount(&server)
            .await;

        let content = client(server.uri())
            .fetch_certificate_content("cert-1")
            .await
            .unwrap();
        assert!(content.is_none());
    }

    #[tokio::test]
    async fn create_certificate_with_pass_type_id_posts_relationship() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/certificates"))
            // The attributes carry the raw csrContent/certificateType, and the
            // passTypeId relationship is attached.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "certificates",
                    "attributes": {
                        "csrContent": "CSR",
                        "certificateType": "PASS_TYPE_ID"
                    },
                    "relationships": {
                        "passTypeId": {
                            "data": { "type": "passTypeIds", "id": "pass-1" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "certificates",
                    "id": "cert-new",
                    "attributes": {
                        "displayName": "Pass Cert",
                        "name": "Acme",
                        "certificateType": "PASS_TYPE_ID",
                        "activated": true,
                        "certificateContent": "NEWCONTENT=="
                    }
                }
            })))
            .mount(&server)
            .await;

        let cert = client(server.uri())
            .create_certificate("CSR", "PASS_TYPE_ID", Some("pass-1"), None)
            .await
            .unwrap();
        assert_eq!(cert.id, "cert-new");
        assert_eq!(cert.certificate_content.as_deref(), Some("NEWCONTENT=="));
    }

    #[tokio::test]
    async fn create_certificate_with_merchant_id_posts_relationship() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/certificates"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "certificates",
                    "attributes": {
                        "csrContent": "CSR",
                        "certificateType": "APPLE_PAY_MERCHANT_IDENTITY"
                    },
                    "relationships": {
                        "merchantId": {
                            "data": { "type": "merchantIds", "id": "merch-1" }
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "certificates",
                    "id": "cert-merch",
                    "attributes": { "certificateContent": "MERCHCONTENT==" }
                }
            })))
            .mount(&server)
            .await;

        // passTypeId is None, so merchantId is used.
        let cert = client(server.uri())
            .create_certificate("CSR", "APPLE_PAY_MERCHANT_IDENTITY", None, Some("merch-1"))
            .await
            .unwrap();
        assert_eq!(cert.id, "cert-merch");
        assert_eq!(cert.certificate_content.as_deref(), Some("MERCHCONTENT=="));
    }

    #[tokio::test]
    async fn create_certificate_with_neither_posts_no_relationships_and_maps_content() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/certificates"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "certificates",
                    "attributes": {
                        "csrContent": "CSR",
                        "certificateType": "DISTRIBUTION"
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "certificates",
                    "id": "cert-x",
                    "attributes": {
                        "displayName": "Dist",
                        "certificateType": "DISTRIBUTION",
                        "certificateContent": "PLAINCONTENT=="
                    }
                }
            })))
            .mount(&server)
            .await;

        // Empty strings are treated as absent → no relationship attached.
        let cert = client(server.uri())
            .create_certificate("CSR", "DISTRIBUTION", Some(""), Some(""))
            .await
            .unwrap();
        assert_eq!(cert.id, "cert-x");
        assert_eq!(cert.certificate_content.as_deref(), Some("PLAINCONTENT=="));

        // Assert the request body carried NO `relationships` object at all
        // (body_partial_json cannot assert absence, so inspect the request).
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert!(
            body["data"].get("relationships").is_none(),
            "expected no relationships object, got: {body}"
        );
    }

    #[tokio::test]
    async fn create_certificate_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/certificates"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_certificate("CSR", "DISTRIBUTION", None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn revoke_certificate_hits_certificates_endpoint() {
        let server = MockServer::start().await;
        Mock::given(prov::method("DELETE"))
            .and(path("/v1/certificates/cert-1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri())
            .revoke_certificate("cert-1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn revoke_certificate_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(prov::method("DELETE"))
            .and(path("/v1/certificates/cert-1"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .revoke_certificate("cert-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    // -----------------------------------------------------------------------
    // Provisioning profiles
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn fetch_profiles_maps_all_fields_resolves_bundle_id_and_paginates() {
        let server = MockServer::start().await;
        let next = format!("{}/v1/profiles?cursor=PAGE2", server.uri());

        // Page 1: a fully-populated profile whose bundleId relationship resolves
        // to the included bundleIds resource's identifier. Assert the
        // sort/limit/include query is sent and that the list omits content.
        Mock::given(prov::method("GET"))
            .and(path("/v1/profiles"))
            .and(prov::query_param("sort", "name"))
            .and(prov::query_param("limit", "200"))
            .and(prov::query_param("include", "bundleId"))
            .and(prov::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "profiles",
                    "id": "prof-1",
                    "attributes": {
                        "name": "Acme App Store",
                        "profileType": "IOS_APP_STORE",
                        "profileState": "ACTIVE",
                        "platform": "IOS",
                        "uuid": "UUID-1",
                        "createdDate": "2026-01-01T00:00:00Z",
                        "expirationDate": "2027-01-01T00:00:00Z"
                    },
                    "relationships": {
                        "bundleId": {
                            "data": { "type": "bundleIds", "id": "bid-1" }
                        }
                    }
                }],
                "included": [{
                    "type": "bundleIds",
                    "id": "bid-1",
                    "attributes": { "identifier": "com.acme.app" }
                }],
                "links": { "next": next }
            })))
            .mount(&server)
            .await;

        // Page 2: a profile with missing string attributes — the empty-string
        // fallbacks apply, optionals stay None, content stays None. Its bundleId
        // is present in this page's included.
        Mock::given(prov::method("GET"))
            .and(path("/v1/profiles"))
            .and(prov::query_param("cursor", "PAGE2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "profiles",
                    "id": "prof-2",
                    "attributes": {},
                    "relationships": {
                        "bundleId": {
                            "data": { "type": "bundleIds", "id": "bid-2" }
                        }
                    }
                }],
                "included": [{
                    "type": "bundleIds",
                    "id": "bid-2",
                    "attributes": { "identifier": "com.acme.two" }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let profiles = client(server.uri()).fetch_profiles().await.unwrap();
        assert_eq!(profiles.len(), 2);
        assert_eq!(
            profiles[0],
            ProvisioningProfileInfo {
                id: "prof-1".into(),
                name: "Acme App Store".into(),
                profile_type: "IOS_APP_STORE".into(),
                profile_state: "ACTIVE".into(),
                platform: Some("IOS".into()),
                uuid: Some("UUID-1".into()),
                // Resolved from the included bundleIds, NOT the relationship id.
                bundle_id: Some("com.acme.app".into()),
                created_date: Some("2026-01-01T00:00:00Z".into()),
                expiration_date: Some("2027-01-01T00:00:00Z".into()),
                // The list never includes profile content.
                profile_content: None,
            }
        );
        // The second profile exercises the empty-string fallbacks + per-page
        // included resolution.
        assert_eq!(profiles[1].id, "prof-2");
        assert_eq!(profiles[1].name, "");
        assert_eq!(profiles[1].profile_type, "");
        assert_eq!(profiles[1].profile_state, "");
        assert!(profiles[1].platform.is_none());
        assert!(profiles[1].uuid.is_none());
        assert_eq!(profiles[1].bundle_id.as_deref(), Some("com.acme.two"));
        assert!(profiles[1].created_date.is_none());
        assert!(profiles[1].expiration_date.is_none());
        assert!(profiles[1].profile_content.is_none());
    }

    #[tokio::test]
    async fn fetch_profiles_leaves_bundle_id_none_when_missing_from_included() {
        let server = MockServer::start().await;
        // The profile references bid-missing, but it is not present in included[].
        Mock::given(prov::method("GET"))
            .and(path("/v1/profiles"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "profiles",
                    "id": "prof-1",
                    "attributes": { "name": "Orphan" },
                    "relationships": {
                        "bundleId": {
                            "data": { "type": "bundleIds", "id": "bid-missing" }
                        }
                    }
                }],
                "included": [],
                "links": {}
            })))
            .mount(&server)
            .await;

        let profiles = client(server.uri()).fetch_profiles().await.unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].name, "Orphan");
        // Referenced bundle ID absent from included → bundle_id stays None.
        assert!(profiles[0].bundle_id.is_none());
    }

    #[tokio::test]
    async fn fetch_profiles_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(prov::method("GET"))
            .and(path("/v1/profiles"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending acceptance." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri()).fetch_profiles().await.unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn fetch_profiles_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(prov::method("GET"))
            .and(path("/v1/profiles"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let err = client(server.uri()).fetch_profiles().await.unwrap_err();
        assert!(matches!(err, StackError::Http { status: 500, .. }));
    }

    #[tokio::test]
    async fn create_profile_with_devices_posts_expected_relationships() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/profiles"))
            // attributes carry name/profileType; bundleId to-one, certificates
            // to-many, and devices to-many (present because device_ids non-empty).
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "profiles",
                    "attributes": {
                        "name": "Dev Profile",
                        "profileType": "IOS_APP_DEVELOPMENT"
                    },
                    "relationships": {
                        "bundleId": {
                            "data": { "type": "bundleIds", "id": "bid-1" }
                        },
                        "certificates": {
                            "data": [{ "type": "certificates", "id": "cert-1" }]
                        },
                        "devices": {
                            "data": [{ "type": "devices", "id": "dev-1" }]
                        }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "profiles",
                    "id": "prof-new",
                    "attributes": {
                        "name": "Dev Profile",
                        "profileType": "IOS_APP_DEVELOPMENT",
                        "profileContent": "NEWPROFILE=="
                    }
                }
            })))
            .mount(&server)
            .await;

        let profile = client(server.uri())
            .create_profile(
                "Dev Profile",
                "IOS_APP_DEVELOPMENT",
                "bid-1",
                &["cert-1".to_string()],
                &["dev-1".to_string()],
            )
            .await
            .unwrap();
        assert_eq!(profile.id, "prof-new");
        // Content is populated on create; bundle_id is not resolved → None.
        assert_eq!(profile.profile_content.as_deref(), Some("NEWPROFILE=="));
        assert!(profile.bundle_id.is_none());

        // Assert the devices relationship was actually present in the body.
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert!(
            body["data"]["relationships"].get("devices").is_some(),
            "expected devices relationship, got: {body}"
        );
    }

    #[tokio::test]
    async fn create_profile_with_empty_devices_omits_devices_but_keeps_certificates() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/profiles"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "profiles",
                    "attributes": {
                        "name": "Store Profile",
                        "profileType": "IOS_APP_STORE"
                    },
                    "relationships": {
                        "bundleId": {
                            "data": { "type": "bundleIds", "id": "bid-1" }
                        },
                        // certificates is ALWAYS sent, even with an empty array.
                        "certificates": { "data": [] }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "profiles",
                    "id": "prof-store",
                    "attributes": { "profileContent": "STOREPROFILE==" }
                }
            })))
            .mount(&server)
            .await;

        let profile = client(server.uri())
            .create_profile("Store Profile", "IOS_APP_STORE", "bid-1", &[], &[])
            .await
            .unwrap();
        assert_eq!(profile.id, "prof-store");
        assert_eq!(profile.profile_content.as_deref(), Some("STOREPROFILE=="));

        // Assert devices was OMITTED entirely while certificates is present
        // (body_partial_json cannot assert absence, so inspect the request).
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        let relationships = &body["data"]["relationships"];
        assert!(
            relationships.get("devices").is_none(),
            "expected no devices relationship, got: {body}"
        );
        assert!(
            relationships.get("certificates").is_some(),
            "expected certificates relationship, got: {body}"
        );
    }

    #[tokio::test]
    async fn create_profile_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/profiles"))
            .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_profile("P", "IOS_APP_STORE", "bid-1", &[], &[])
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 409, .. }));
    }

    #[tokio::test]
    async fn delete_profile_hits_profiles_endpoint() {
        let server = MockServer::start().await;
        Mock::given(prov::method("DELETE"))
            .and(path("/v1/profiles/prof-1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        assert!(client(server.uri()).delete_profile("prof-1").await.is_ok());
    }

    #[tokio::test]
    async fn delete_profile_surfaces_http_error() {
        let server = MockServer::start().await;
        Mock::given(prov::method("DELETE"))
            .and(path("/v1/profiles/prof-1"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .delete_profile("prof-1")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 404, .. }));
    }

    #[tokio::test]
    async fn fetch_profile_content_returns_content_and_sends_fields_query() {
        let server = MockServer::start().await;
        Mock::given(prov::method("GET"))
            .and(path("/v1/profiles/prof-1"))
            // The explicit fields[profiles] selector must be sent so the
            // single-resource doc includes profileContent.
            .and(prov::query_param(
                "fields[profiles]",
                "profileContent,name,profileType,platform,profileState,uuid,createdDate,expirationDate",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "profiles",
                    "id": "prof-1",
                    "attributes": { "profileContent": "BASE64PROFILE==" }
                }
            })))
            .mount(&server)
            .await;

        let content = client(server.uri())
            .fetch_profile_content("prof-1")
            .await
            .unwrap();
        assert_eq!(content.as_deref(), Some("BASE64PROFILE=="));
    }

    #[tokio::test]
    async fn fetch_profile_content_returns_none_when_absent() {
        let server = MockServer::start().await;
        Mock::given(prov::method("GET"))
            .and(path("/v1/profiles/prof-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "type": "profiles",
                    "id": "prof-1",
                    "attributes": {}
                }
            })))
            .mount(&server)
            .await;

        let content = client(server.uri())
            .fetch_profile_content("prof-1")
            .await
            .unwrap();
        assert!(content.is_none());
    }

    // -- Analytics reports ---------------------------------------------------

    #[tokio::test]
    async fn create_analytics_report_request_posts_and_maps_response() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/v1/analyticsReportRequests"))
            // Assert the JSON:API envelope carries the access type and the app
            // relationship, without over-constraining the rest.
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "data": {
                    "type": "analyticsReportRequests",
                    "attributes": { "accessType": "ONGOING" },
                    "relationships": {
                        "app": { "data": { "type": "apps", "id": "APP1" } }
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": {
                    "type": "analyticsReportRequests",
                    "id": "req-1",
                    "attributes": {
                        "accessType": "ONGOING",
                        "stoppedDueToInactivity": false
                    }
                }
            })))
            .mount(&server)
            .await;

        let request = client(server.uri())
            .create_analytics_report_request("APP1", "ONGOING")
            .await
            .unwrap();

        assert_eq!(request.id, "req-1");
        assert_eq!(request.access_type, "ONGOING");
        assert!(!request.stopped_due_to_inactivity);
    }

    #[tokio::test]
    async fn create_analytics_report_request_surfaces_http_error() {
        let server = MockServer::start().await;
        // A 403 whose body does NOT mention agreements stays a plain HTTP error.
        Mock::given(method("POST"))
            .and(path("/v1/analyticsReportRequests"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_analytics_report_request("APP1", "ONGOING")
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Http { status: 403, .. }));
    }

    #[tokio::test]
    async fn create_analytics_report_request_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        // A 403 mentioning a pending agreement is surfaced as PendingAgreements
        // (the create path routes through `post_json_2xx`, keeping the guard wired).
        Mock::given(method("POST"))
            .and(path("/v1/analyticsReportRequests"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{ "detail": "The agreement is pending." }]
            })))
            .mount(&server)
            .await;

        let err = client(server.uri())
            .create_analytics_report_request("APP1", "ONGOING")
            .await
            .unwrap_err();
        match err {
            StackError::PendingAgreements { message } => {
                assert!(message.contains("pending agreements"))
            }
            other => panic!("expected PendingAgreements, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn fetch_analytics_report_requests_page_returns_next_token_without_following() {
        let server = MockServer::start().await;
        let next = format!(
            "{}/v1/apps/APP1/analyticsReportRequests?cursor=PAGE2",
            server.uri()
        );

        // Only the first page is mounted: the returned `next_token` must be
        // surfaced verbatim and NOT followed (no second request is issued).
        Mock::given(method("GET"))
            .and(path("/v1/apps/APP1/analyticsReportRequests"))
            .and(wiremock::matchers::query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "analyticsReportRequests",
                    "id": "req-1",
                    "attributes": { "accessType": "ONGOING", "stoppedDueToInactivity": false }
                }],
                "links": { "next": next.clone() }
            })))
            .mount(&server)
            .await;

        let page = client(server.uri())
            .fetch_analytics_report_requests_page("APP1", None, 50, None)
            .await
            .unwrap();

        assert_eq!(page.requests.len(), 1);
        assert_eq!(page.requests[0].id, "req-1");
        assert_eq!(page.requests[0].access_type, "ONGOING");
        // `next_token` is the opaque `links.next` cursor URL, returned verbatim.
        assert_eq!(page.next_token, Some(next));
    }

    #[tokio::test]
    async fn fetch_analytics_reports_page_applies_category_filter() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/analyticsReportRequests/req-1/reports"))
            .and(query_param("filter[category]", "APP_USAGE"))
            .and(query_param("limit", "50"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "analyticsReports",
                    "id": "rep-1",
                    "attributes": { "name": "App Sessions", "category": "APP_USAGE" }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let page = client(server.uri())
            .fetch_analytics_reports_page("req-1", Some("APP_USAGE"), 50, None)
            .await
            .unwrap();

        assert_eq!(page.reports.len(), 1);
        assert_eq!(page.reports[0].id, "rep-1");
        assert_eq!(page.reports[0].name, "App Sessions");
        assert_eq!(page.reports[0].category, "APP_USAGE");
        assert_eq!(page.next_token, None);
    }

    #[tokio::test]
    async fn fetch_analytics_report_instances_page_applies_granularity_filter() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/analyticsReports/rep-1/instances"))
            .and(query_param("filter[granularity]", "DAILY"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "analyticsReportInstances",
                    "id": "inst-1",
                    "attributes": { "granularity": "DAILY", "processingDate": "2026-07-01" }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let page = client(server.uri())
            .fetch_analytics_report_instances_page("rep-1", Some("DAILY"), 50, None)
            .await
            .unwrap();

        assert_eq!(page.instances.len(), 1);
        assert_eq!(page.instances[0].id, "inst-1");
        assert_eq!(page.instances[0].granularity, "DAILY");
        assert_eq!(
            page.instances[0].processing_date.as_deref(),
            Some("2026-07-01")
        );
    }

    #[tokio::test]
    async fn fetch_analytics_report_segments_page_maps_segments() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/v1/analyticsReportInstances/inst-1/segments"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "analyticsReportSegments",
                    "id": "seg-1",
                    "attributes": {
                        "url": "https://apple-analytics.example.com/seg-1.gz",
                        "checksum": "abc123",
                        "sizeInBytes": 2048
                    }
                }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let page = client(server.uri())
            .fetch_analytics_report_segments_page("inst-1", 50, None)
            .await
            .unwrap();

        assert_eq!(page.segments.len(), 1);
        let seg = &page.segments[0];
        assert_eq!(seg.id, "seg-1");
        assert_eq!(seg.url, "https://apple-analytics.example.com/seg-1.gz");
        assert_eq!(seg.checksum.as_deref(), Some("abc123"));
        assert_eq!(seg.size_in_bytes, Some(2048));
        assert_eq!(page.next_token, None);
    }

    #[tokio::test]
    async fn download_analytics_segment_gunzips_and_parses_tsv() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write as _;

        let server = MockServer::start().await;

        // gzip a small TSV: one header row + one data row, with a trailing newline.
        let tsv = "col_a\tcol_b\n1\t2\n";
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(tsv.as_bytes()).unwrap();
        let gzipped = encoder.finish().unwrap();

        Mock::given(method("GET"))
            .and(path("/segments/0"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(gzipped))
            .mount(&server)
            .await;

        let url = format!("{}/segments/0", server.uri());
        let data = client(server.uri())
            .download_analytics_segment(&url, 1_000_000)
            .await
            .unwrap();

        assert_eq!(data.headers, vec!["col_a".to_string(), "col_b".to_string()]);
        assert_eq!(data.rows, vec![vec!["1".to_string(), "2".to_string()]]);
        assert_eq!(data.row_count, 1);

        // The pre-signed download must NOT carry a bearer token.
        let requests = server.received_requests().await.unwrap();
        let get = requests
            .iter()
            .find(|r| r.url.path() == "/segments/0")
            .expect("the segment GET must have been sent");
        assert!(
            get.headers.get("authorization").is_none(),
            "the pre-signed download must not carry a bearer token"
        );
    }

    #[tokio::test]
    async fn download_analytics_segment_rejects_oversized() {
        let server = MockServer::start().await;

        // A body larger than the tiny cap we pass. wiremock sets `Content-Length`
        // to the body size, so the early guard rejects before any download.
        let big = vec![0u8; 1024];
        Mock::given(method("GET"))
            .and(path("/segments/big"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(big))
            .mount(&server)
            .await;

        let url = format!("{}/segments/big", server.uri());
        let err = client(server.uri())
            .download_analytics_segment(&url, 16)
            .await
            .unwrap_err();
        assert!(matches!(err, StackError::Unsupported { .. }));
    }

    /// App Store Connect webhooks. API key only, so every test builds an
    /// API-key client whatever `STACK_CORE_TEST_APPSTORE_AUTH` says; the web
    /// session refusal is tested explicitly.
    mod webhook_requests {
        use super::*;
        use crate::domain::webhooks::{WebhookDeliveryState, WebhookEventType};
        use crate::error::WebhookErrorReason;
        use wiremock::matchers::{body_json, header, query_param_is_missing};

        fn webhook_doc(id: &str, enabled: bool) -> serde_json::Value {
            serde_json::json!({
                "data": {
                    "type": "webhooks",
                    "id": id,
                    "attributes": {
                        "name": "StackConnect",
                        "url": "https://relay.example.com/asc/h1",
                        "enabled": enabled,
                        "eventTypes": ["APP_STORE_VERSION_APP_VERSION_STATE_UPDATED"]
                    }
                }
            })
        }

        fn sample_create() -> WebhookCreate {
            WebhookCreate {
                app_id: "app-1".into(),
                name: "StackConnect".into(),
                url: "https://relay.example.com/asc/h1".into(),
                secret: "relay-secret".into(),
                event_types: vec![
                    WebhookEventType::AppStoreVersionAppVersionStateUpdated,
                    WebhookEventType::BuildUploadStateUpdated,
                ],
                enabled: true,
            }
        }

        fn delivery(id: &str, state: &str) -> serde_json::Value {
            serde_json::json!({
                "type": "webhookDeliveries",
                "id": id,
                "attributes": { "deliveryState": state }
            })
        }

        async fn webhook_error(status: u16, body: serde_json::Value) -> StackError {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/webhooks"))
                .respond_with(ResponseTemplate::new(status).set_body_json(body))
                .expect(1)
                .mount(&server)
                .await;
            api_key_client(server.uri())
                .create_webhook(&sample_create())
                .await
                .unwrap_err()
        }

        fn asc_error(status: &str, code: &str, detail: &str) -> serde_json::Value {
            serde_json::json!({ "errors": [{
                "id": "e-1", "status": status, "code": code,
                "title": "The request could not be processed.", "detail": detail
            }] })
        }

        #[tokio::test]
        async fn create_posts_the_json_api_body_with_a_bearer_and_reads_the_201() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/webhooks"))
                .and(header("content-type", "application/json"))
                .and(body_json(serde_json::json!({
                    "data": {
                        "type": "webhooks",
                        "attributes": {
                            "enabled": true,
                            "eventTypes": [
                                "APP_STORE_VERSION_APP_VERSION_STATE_UPDATED",
                                "BUILD_UPLOAD_STATE_UPDATED"
                            ],
                            "name": "StackConnect",
                            "secret": "relay-secret",
                            "url": "https://relay.example.com/asc/h1"
                        },
                        "relationships": {
                            "app": { "data": { "type": "apps", "id": "app-1" } }
                        }
                    }
                })))
                // The 201 omits the secret and the app relationship.
                .respond_with(ResponseTemplate::new(201).set_body_json(webhook_doc("wh-1", true)))
                .expect(1)
                .mount(&server)
                .await;

            let created = api_key_client(server.uri())
                .create_webhook(&sample_create())
                .await
                .unwrap();

            assert_eq!(created.id, "wh-1");
            assert_eq!(created.app_id.as_deref(), Some("app-1"));
            assert_eq!(created.enabled, Some(true));
            assert_eq!(
                created.event_types,
                vec![WebhookEventType::AppStoreVersionAppVersionStateUpdated]
            );
            let requests = server.received_requests().await.unwrap();
            let auth = requests[0].headers.get("authorization").unwrap();
            assert!(auth.to_str().unwrap().starts_with("Bearer "));
        }

        #[tokio::test]
        async fn list_follows_links_next_and_stamps_the_app() {
            let server = MockServer::start().await;
            let next = format!("{}/v1/apps/app-1/webhooks?cursor=AB", server.uri());
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1/webhooks"))
                .and(query_param_is_missing("cursor"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": [webhook_doc("wh-1", true)["data"].clone()],
                    "links": { "next": next }
                })))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1/webhooks"))
                .and(query_param("cursor", "AB"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": [webhook_doc("wh-2", false)["data"].clone()],
                    "links": {}
                })))
                .expect(1)
                .mount(&server)
                .await;

            let hooks = api_key_client(server.uri())
                .fetch_webhooks("app-1")
                .await
                .unwrap();

            let ids: Vec<_> = hooks.iter().map(|h| h.id.as_str()).collect();
            assert_eq!(ids, ["wh-1", "wh-2"]);
            assert!(hooks.iter().all(|h| h.app_id.as_deref() == Some("app-1")));
            assert_eq!(hooks[1].enabled, Some(false));
        }

        #[tokio::test]
        async fn read_gets_one_webhook() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/webhooks/wh-1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(webhook_doc("wh-1", true)))
                .expect(1)
                .mount(&server)
                .await;

            let hook = api_key_client(server.uri())
                .fetch_webhook("wh-1")
                .await
                .unwrap();
            assert_eq!(hook.name.as_deref(), Some("StackConnect"));
            assert_eq!(hook.app_id, None);
        }

        #[tokio::test]
        async fn update_patches_only_the_set_attributes() {
            let server = MockServer::start().await;
            Mock::given(method("PATCH"))
                .and(path("/v1/webhooks/wh-1"))
                .and(body_json(serde_json::json!({
                    "data": {
                        "type": "webhooks",
                        "id": "wh-1",
                        "attributes": {
                            "enabled": false,
                            "url": "https://relay2.example.com/asc/h1"
                        }
                    }
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(webhook_doc("wh-1", false)))
                .expect(1)
                .mount(&server)
                .await;

            let updated = api_key_client(server.uri())
                .update_webhook(
                    "wh-1",
                    &WebhookUpdate {
                        enabled: Some(false),
                        url: Some("https://relay2.example.com/asc/h1".into()),
                        ..WebhookUpdate::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!(updated.enabled, Some(false));
        }

        #[tokio::test]
        async fn an_empty_update_reads_instead_of_patching() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/webhooks/wh-1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(webhook_doc("wh-1", true)))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("PATCH"))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&server)
                .await;

            let hook = api_key_client(server.uri())
                .update_webhook("wh-1", &WebhookUpdate::default())
                .await
                .unwrap();
            assert_eq!(hook.id, "wh-1");
        }

        #[tokio::test]
        async fn delete_sends_a_delete_and_accepts_204() {
            let server = MockServer::start().await;
            Mock::given(method("DELETE"))
                .and(path("/v1/webhooks/wh-1"))
                .respond_with(ResponseTemplate::new(204))
                .expect(1)
                .mount(&server)
                .await;

            api_key_client(server.uri())
                .delete_webhook("wh-1")
                .await
                .unwrap();
        }

        #[tokio::test]
        async fn ping_posts_the_webhook_relationship_and_returns_the_ping_id() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/webhookPings"))
                .and(body_json(serde_json::json!({
                    "data": {
                        "type": "webhookPings",
                        "relationships": {
                            "webhook": { "data": { "type": "webhooks", "id": "wh-1" } }
                        }
                    }
                })))
                .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                    "data": { "type": "webhookPings", "id": "ping-1" }
                })))
                .expect(1)
                .mount(&server)
                .await;

            let ping = api_key_client(server.uri())
                .ping_webhook("wh-1")
                .await
                .unwrap();
            assert_eq!(ping, "ping-1");
        }

        #[tokio::test]
        async fn deliveries_send_the_mandatory_date_filter_and_page_until_the_limit() {
            let server = MockServer::start().await;
            let next = format!(
                "{}/v1/webhooks/wh-1/deliveries?cursor=P2&limit=2",
                server.uri()
            );
            Mock::given(method("GET"))
                .and(path("/v1/webhooks/wh-1/deliveries"))
                .and(query_param(
                    "filter[createdDateGreaterThanOrEqualTo]",
                    "2026-12-10T00:00:00-08:00",
                ))
                .and(query_param("limit", "3"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": [delivery("d-1", "SUCCEEDED"), delivery("d-2", "FAILED")],
                    "links": { "next": next }
                })))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/v1/webhooks/wh-1/deliveries"))
                .and(query_param("cursor", "P2"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": [delivery("d-3", "PENDING"), delivery("d-4", "FAILED")],
                    "links": { "next": format!("{}/never", server.uri()) }
                })))
                .expect(1)
                .mount(&server)
                .await;

            let deliveries = api_key_client(server.uri())
                .fetch_webhook_deliveries("wh-1", "2026-12-10T00:00:00-08:00", 3)
                .await
                .unwrap();

            let states: Vec<_> = deliveries
                .iter()
                .map(|d| (d.id.as_str(), d.delivery_state.clone()))
                .collect();
            assert_eq!(
                states,
                [
                    ("d-1", Some(WebhookDeliveryState::Succeeded)),
                    ("d-2", Some(WebhookDeliveryState::Failed)),
                    ("d-3", Some(WebhookDeliveryState::Pending)),
                ]
            );
            // The offset's `+`/`:` are percent-encoded on the wire, never a
            // raw `+` the server would read as a space.
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 2);
            let first_query = requests[0].url.query().unwrap();
            assert!(
                first_query.contains(
                    "filter[createdDateGreaterThanOrEqualTo]=2026-12-10T00%3A00%3A00-08%3A00"
                ),
                "{first_query}"
            );
        }

        #[tokio::test]
        async fn a_plus_offset_reaches_the_server_intact() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/webhooks/wh-1/deliveries"))
                .and(query_param(
                    "filter[createdDateGreaterThanOrEqualTo]",
                    "2026-12-10T09:00:00+01:00",
                ))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": [] })),
                )
                .expect(1)
                .mount(&server)
                .await;

            let deliveries = api_key_client(server.uri())
                .fetch_webhook_deliveries("wh-1", "2026-12-10T09:00:00+01:00", 50)
                .await
                .unwrap();
            assert!(deliveries.is_empty());
        }

        #[tokio::test]
        async fn deliveries_with_a_zero_limit_make_no_request() {
            let server = MockServer::start().await;
            let deliveries = api_key_client(server.uri())
                .fetch_webhook_deliveries("wh-1", "2026-12-10", 0)
                .await
                .unwrap();
            assert!(deliveries.is_empty());
            assert!(server.received_requests().await.unwrap().is_empty());
        }

        #[tokio::test]
        async fn deliveries_without_the_filter_400_stays_http() {
            // What App Store Connect answers when the filter is missing or
            // malformed: no typed reason, the raw body for the host.
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/webhooks/wh-1/deliveries"))
                .respond_with(ResponseTemplate::new(400).set_body_json(asc_error(
                    "400",
                    "PARAMETER_ERROR.REQUIRED",
                    "filter[createdDateGreaterThanOrEqualTo] is required",
                )))
                .expect(1)
                .mount(&server)
                .await;

            let err = api_key_client(server.uri())
                .fetch_webhook_deliveries("wh-1", "", 10)
                .await
                .unwrap_err();
            assert!(
                matches!(&err, StackError::Http { status: 400, message } if message.contains("PARAMETER_ERROR.REQUIRED")),
                "{err:?}"
            );
        }

        #[tokio::test]
        async fn redeliver_posts_the_template_relationship_and_reads_the_new_delivery() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/webhookDeliveries"))
                .and(body_json(serde_json::json!({
                    "data": {
                        "type": "webhookDeliveries",
                        "relationships": {
                            "template": { "data": { "type": "webhookDeliveries", "id": "d-1" } }
                        }
                    }
                })))
                .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                    "data": {
                        "type": "webhookDeliveries",
                        "id": "d-9",
                        "attributes": { "deliveryState": "PENDING", "redelivery": true }
                    }
                })))
                .expect(1)
                .mount(&server)
                .await;

            let resent = api_key_client(server.uri())
                .redeliver_webhook_delivery("d-1")
                .await
                .unwrap();
            assert_eq!(resent.id, "d-9");
            assert_eq!(resent.redelivery, Some(true));
            assert_eq!(resent.delivery_state, Some(WebhookDeliveryState::Pending));
        }

        #[tokio::test]
        async fn build_upload_reads_version_build_number_and_state() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/buildUploads/bu-1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": {
                        "type": "buildUploads",
                        "id": "bu-1",
                        "attributes": {
                            "cfBundleShortVersionString": "2.6.1",
                            "cfBundleVersion": "1796857730",
                            "platform": "IOS",
                            "state": { "state": "COMPLETE", "errors": [], "warnings": [], "infos": [] }
                        }
                    }
                })))
                .expect(1)
                .mount(&server)
                .await;

            let upload = api_key_client(server.uri())
                .fetch_build_upload("bu-1")
                .await
                .unwrap();
            assert_eq!(upload.version_string.as_deref(), Some("2.6.1"));
            assert_eq!(upload.build_number.as_deref(), Some("1796857730"));
            assert_eq!(upload.state.as_deref(), Some("COMPLETE"));
        }

        #[tokio::test]
        async fn too_many_webhooks_409_is_typed() {
            let err = webhook_error(
                409,
                asc_error(
                    "409",
                    "STATE_ERROR.TOO_MANY_WEBHOOKS",
                    "You've reached the maximum number of webhooks for this app.",
                ),
            )
            .await;
            match err {
                StackError::Webhook {
                    reason,
                    status,
                    message,
                } => {
                    assert_eq!(reason, WebhookErrorReason::TooManyWebhooks);
                    assert_eq!(status, 409);
                    assert!(message.contains("maximum number of webhooks"), "{message}");
                }
                other => panic!("{other:?}"),
            }
        }

        #[tokio::test]
        async fn invalid_attribute_409_is_typed() {
            let err = webhook_error(
                409,
                asc_error(
                    "409",
                    "ENTITY_ERROR.ATTRIBUTE.INVALID",
                    "The url must use https.",
                ),
            )
            .await;
            assert!(
                matches!(
                    &err,
                    StackError::Webhook { reason: WebhookErrorReason::InvalidAttribute, status: 409, message }
                        if message == "The url must use https."
                ),
                "{err:?}"
            );
        }

        #[tokio::test]
        async fn role_403_is_forbidden_but_pending_agreements_wins() {
            let err = webhook_error(
                403,
                asc_error(
                    "403",
                    "FORBIDDEN_ERROR",
                    "The API key in use does not allow this request",
                ),
            )
            .await;
            assert!(
                matches!(
                    err,
                    StackError::Webhook {
                        reason: WebhookErrorReason::Forbidden,
                        status: 403,
                        ..
                    }
                ),
                "{err:?}"
            );

            let err = webhook_error(
                403,
                asc_error(
                    "403",
                    "FORBIDDEN.REQUIRED_AGREEMENTS_MISSING_OR_EXPIRED",
                    "A required agreement is missing or has expired.",
                ),
            )
            .await;
            assert!(
                matches!(err, StackError::PendingAgreements { .. }),
                "{err:?}"
            );
        }

        #[tokio::test]
        async fn status_failures_map_to_their_reasons() {
            for (status, expected) in [
                (401, WebhookErrorReason::Unauthorized),
                (404, WebhookErrorReason::NotFound),
                (429, WebhookErrorReason::RateLimited),
                (500, WebhookErrorReason::ServerError),
                (503, WebhookErrorReason::ServerError),
            ] {
                let err = webhook_error(
                    status,
                    asc_error(&status.to_string(), "SOME_CODE", "details"),
                )
                .await;
                assert!(
                    matches!(&err, StackError::Webhook { reason, status: s, .. } if *reason == expected && *s == status),
                    "{status}: {err:?}"
                );
            }
        }

        #[tokio::test]
        async fn a_5xx_on_patch_is_a_server_error_the_host_reads_back_after() {
            let server = MockServer::start().await;
            Mock::given(method("PATCH"))
                .and(path("/v1/webhooks/wh-1"))
                .respond_with(ResponseTemplate::new(500).set_body_string("Internal Server Error"))
                .expect(1)
                .mount(&server)
                .await;

            let err = api_key_client(server.uri())
                .update_webhook(
                    "wh-1",
                    &WebhookUpdate {
                        enabled: Some(true),
                        ..WebhookUpdate::default()
                    },
                )
                .await
                .unwrap_err();
            assert!(
                matches!(
                    &err,
                    StackError::Webhook { reason: WebhookErrorReason::ServerError, status: 500, message }
                        if message == "Internal Server Error"
                ),
                "{err:?}"
            );
        }

        #[tokio::test]
        async fn a_web_session_is_refused_without_a_request() {
            let server = MockServer::start().await;
            let client =
                session_mode::client_on(&server.uri(), Some(session_mode::TEAM), noop_store());

            for err in [
                client.fetch_webhooks("app-1").await.unwrap_err(),
                client.create_webhook(&sample_create()).await.unwrap_err(),
                client.ping_webhook("wh-1").await.unwrap_err(),
                client.fetch_build_upload("bu-1").await.unwrap_err(),
            ] {
                assert!(matches!(err, StackError::Unsupported { .. }), "{err:?}");
            }
            assert!(server.received_requests().await.unwrap().is_empty());
        }
    }

    /// App Store Server Notifications URLs of an app. API key only, so every
    /// test builds an API-key client whatever `STACK_CORE_TEST_APPSTORE_AUTH`
    /// says; the web session refusal is tested explicitly.
    mod server_notification_requests {
        use super::*;
        use crate::domain::server_notifications::ServerNotificationFieldChange;
        use crate::error::WebhookErrorReason;
        use wiremock::matchers::{body_json, header};

        const FIELDS: &str = "subscriptionStatusUrl,subscriptionStatusUrlVersion,\
                              subscriptionStatusUrlForSandbox,\
                              subscriptionStatusUrlVersionForSandbox";
        const RELAY_URL: &str = "https://relay.example.com/asn/tok-123";

        fn set(value: &str) -> ServerNotificationFieldChange {
            ServerNotificationFieldChange::Set {
                value: value.into(),
            }
        }

        fn app_doc(attributes: serde_json::Value) -> serde_json::Value {
            serde_json::json!({
                "data": { "type": "apps", "id": "app-1", "attributes": attributes }
            })
        }

        fn fill_production() -> AppServerNotificationUrlsUpdate {
            AppServerNotificationUrlsUpdate {
                production_url: set(RELAY_URL),
                production_version: set("V2"),
                ..AppServerNotificationUrlsUpdate::default()
            }
        }

        async fn patch_error(status: u16, body: serde_json::Value) -> StackError {
            let server = MockServer::start().await;
            Mock::given(method("PATCH"))
                .and(path("/v1/apps/app-1"))
                .respond_with(ResponseTemplate::new(status).set_body_json(body))
                .expect(1)
                .mount(&server)
                .await;
            api_key_client(server.uri())
                .update_server_notification_urls("app-1", &fill_production())
                .await
                .unwrap_err()
        }

        fn asc_error(status: &str, code: &str, detail: &str) -> serde_json::Value {
            serde_json::json!({ "errors": [{
                "id": "e-1", "status": status, "code": code,
                "title": "The request could not be processed.", "detail": detail
            }] })
        }

        #[tokio::test]
        async fn read_asks_only_for_the_four_fields_and_decodes_them() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1"))
                .and(query_param("fields[apps]", FIELDS))
                .respond_with(ResponseTemplate::new(200).set_body_json(app_doc(
                    serde_json::json!({
                        "subscriptionStatusUrl": "https://p.example.com/n",
                        "subscriptionStatusUrlVersion": "V2",
                        "subscriptionStatusUrlForSandbox": "https://s.example.com/n",
                        "subscriptionStatusUrlVersionForSandbox": "V1"
                    }),
                )))
                .expect(1)
                .mount(&server)
                .await;

            let urls = api_key_client(server.uri())
                .fetch_server_notification_urls("app-1")
                .await
                .unwrap();
            assert_eq!(
                urls,
                AppServerNotificationUrls {
                    production_url: Some("https://p.example.com/n".into()),
                    production_version: Some("V2".into()),
                    sandbox_url: Some("https://s.example.com/n".into()),
                    sandbox_version: Some("V1".into()),
                }
            );
            let requests = server.received_requests().await.unwrap();
            assert!(requests[0]
                .headers
                .get("authorization")
                .is_some_and(|value| value.to_str().unwrap().starts_with("Bearer ")));
        }

        #[tokio::test]
        async fn read_of_an_app_without_urls_is_all_none() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(app_doc(
                    serde_json::json!({ "subscriptionStatusUrl": null }),
                )))
                .expect(1)
                .mount(&server)
                .await;

            assert_eq!(
                api_key_client(server.uri())
                    .fetch_server_notification_urls("app-1")
                    .await
                    .unwrap(),
                AppServerNotificationUrls::default()
            );
        }

        #[tokio::test]
        async fn update_patches_only_the_changed_attributes_and_reads_the_answer() {
            let server = MockServer::start().await;
            Mock::given(method("PATCH"))
                .and(path("/v1/apps/app-1"))
                .and(header("content-type", "application/json"))
                .and(body_json(serde_json::json!({
                    "data": {
                        "type": "apps",
                        "id": "app-1",
                        "attributes": {
                            "subscriptionStatusUrl": RELAY_URL,
                            "subscriptionStatusUrlVersion": "V2"
                        }
                    }
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(app_doc(
                    serde_json::json!({
                        "name": "My App",
                        "subscriptionStatusUrl": RELAY_URL,
                        "subscriptionStatusUrlVersion": "V2",
                        "subscriptionStatusUrlForSandbox": "https://s.example.com/n"
                    }),
                )))
                .expect(1)
                .mount(&server)
                .await;

            let urls = api_key_client(server.uri())
                .update_server_notification_urls("app-1", &fill_production())
                .await
                .unwrap();
            assert_eq!(urls.production_url.as_deref(), Some(RELAY_URL));
            assert_eq!(urls.production_version.as_deref(), Some("V2"));
            assert_eq!(urls.sandbox_url.as_deref(), Some("https://s.example.com/n"));
            assert_eq!(urls.sandbox_version, None);
        }

        #[tokio::test]
        async fn a_clear_is_sent_as_null() {
            let server = MockServer::start().await;
            Mock::given(method("PATCH"))
                .and(path("/v1/apps/app-1"))
                .and(body_json(serde_json::json!({
                    "data": {
                        "type": "apps",
                        "id": "app-1",
                        "attributes": {
                            "subscriptionStatusUrlForSandbox": null,
                            "subscriptionStatusUrlVersionForSandbox": null
                        }
                    }
                })))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(app_doc(serde_json::json!({}))),
                )
                .expect(1)
                .mount(&server)
                .await;

            let urls = api_key_client(server.uri())
                .update_server_notification_urls(
                    "app-1",
                    &AppServerNotificationUrlsUpdate {
                        sandbox_url: ServerNotificationFieldChange::Clear,
                        sandbox_version: ServerNotificationFieldChange::Clear,
                        ..AppServerNotificationUrlsUpdate::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!(urls, AppServerNotificationUrls::default());
        }

        #[tokio::test]
        async fn an_empty_update_reads_instead_of_patching() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1"))
                .and(query_param("fields[apps]", FIELDS))
                .respond_with(ResponseTemplate::new(200).set_body_json(app_doc(
                    serde_json::json!({ "subscriptionStatusUrlVersion": "V1" }),
                )))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("PATCH"))
                .respond_with(ResponseTemplate::new(500))
                .expect(0)
                .mount(&server)
                .await;

            let urls = api_key_client(server.uri())
                .update_server_notification_urls(
                    "app-1",
                    &AppServerNotificationUrlsUpdate::default(),
                )
                .await
                .unwrap();
            assert_eq!(urls.production_version.as_deref(), Some("V1"));
        }

        #[tokio::test]
        async fn role_403_is_forbidden_but_pending_agreements_wins() {
            let err = patch_error(
                403,
                asc_error(
                    "403",
                    "FORBIDDEN_ERROR",
                    "The API key in use does not allow this request",
                ),
            )
            .await;
            assert!(
                matches!(
                    err,
                    StackError::Webhook {
                        reason: WebhookErrorReason::Forbidden,
                        status: 403,
                        ..
                    }
                ),
                "{err:?}"
            );

            let err = patch_error(
                403,
                asc_error(
                    "403",
                    "FORBIDDEN.REQUIRED_AGREEMENTS_MISSING_OR_EXPIRED",
                    "A required agreement is missing or has expired.",
                ),
            )
            .await;
            assert!(
                matches!(err, StackError::PendingAgreements { .. }),
                "{err:?}"
            );
        }

        #[tokio::test]
        async fn not_found_404_is_typed_on_read() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/missing"))
                .respond_with(ResponseTemplate::new(404).set_body_json(asc_error(
                    "404",
                    "NOT_FOUND",
                    "There is no resource of type 'apps' with id 'missing'",
                )))
                .expect(1)
                .mount(&server)
                .await;

            let err = api_key_client(server.uri())
                .fetch_server_notification_urls("missing")
                .await
                .unwrap_err();
            assert!(
                matches!(
                    err,
                    StackError::Webhook {
                        reason: WebhookErrorReason::NotFound,
                        status: 404,
                        ..
                    }
                ),
                "{err:?}"
            );
        }

        #[tokio::test]
        async fn invalid_attribute_409_and_422_are_typed_without_echoing_the_url() {
            for status in [409_u16, 422] {
                let err = patch_error(
                    status,
                    asc_error(
                        &status.to_string(),
                        "ENTITY_ERROR.ATTRIBUTE.INVALID",
                        &format!("'{RELAY_URL}' is not a valid value for subscriptionStatusUrl"),
                    ),
                )
                .await;
                assert!(
                    matches!(
                        &err,
                        StackError::Webhook { reason: WebhookErrorReason::InvalidAttribute, status: s, .. }
                            if *s == status
                    ),
                    "{status}: {err:?}"
                );
                let shown = err.to_string();
                assert!(!shown.contains("tok-123"), "{status}: {shown}");
                assert!(shown.contains("subscriptionStatusUrl"), "{status}: {shown}");
            }
        }

        #[tokio::test]
        async fn status_failures_map_to_their_reasons() {
            for (status, expected) in [
                (401, WebhookErrorReason::Unauthorized),
                (429, WebhookErrorReason::RateLimited),
                (500, WebhookErrorReason::ServerError),
            ] {
                let err = patch_error(
                    status,
                    asc_error(&status.to_string(), "SOME_CODE", "details"),
                )
                .await;
                assert!(
                    matches!(&err, StackError::Webhook { reason, status: s, .. } if *reason == expected && *s == status),
                    "{status}: {err:?}"
                );
            }
        }

        #[tokio::test]
        async fn an_untyped_failure_stays_http_without_echoing_the_url() {
            let err =
                patch_error(400, asc_error("400", "PARAMETER_ERROR.INVALID", RELAY_URL)).await;
            match err {
                StackError::Http { status, message } => {
                    assert_eq!(status, 400);
                    assert!(!message.contains("tok-123"), "{message}");
                }
                other => panic!("{other:?}"),
            }
        }

        #[tokio::test]
        async fn a_body_that_is_not_an_app_document_is_a_decode_error() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1"))
                .respond_with(ResponseTemplate::new(200).set_body_string("<html/>"))
                .expect(1)
                .mount(&server)
                .await;

            let err = api_key_client(server.uri())
                .fetch_server_notification_urls("app-1")
                .await
                .unwrap_err();
            assert!(matches!(err, StackError::Decode { .. }), "{err:?}");
        }

        #[tokio::test]
        async fn a_web_session_is_refused_without_a_request() {
            let server = MockServer::start().await;
            let client =
                session_mode::client_on(&server.uri(), Some(session_mode::TEAM), noop_store());

            for err in [
                client
                    .fetch_server_notification_urls("app-1")
                    .await
                    .unwrap_err(),
                client
                    .update_server_notification_urls("app-1", &fill_production())
                    .await
                    .unwrap_err(),
            ] {
                assert!(matches!(err, StackError::Unsupported { .. }), "{err:?}");
            }
            assert!(server.received_requests().await.unwrap().is_empty());
        }
    }

    /// TestFlight tester feedback. Every test runs with the suite's client, so
    /// `just test-session-mode` replays them over a web session; the explicit
    /// session tests live in [`session_mode`].
    mod beta_feedback_requests {
        use super::*;
        use wiremock::matchers::query_param_is_missing;

        fn crash_page(ids: &[&str], next: Option<String>) -> serde_json::Value {
            let data: Vec<_> = ids
                .iter()
                .map(|id| serde_json::json!({ "type": "betaFeedbackCrashSubmissions", "id": id }))
                .collect();
            serde_json::json!({ "data": data, "links": { "next": next } })
        }

        #[tokio::test]
        async fn screenshot_feedback_asks_for_newest_first_with_build_and_tester() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1/betaFeedbackScreenshotSubmissions"))
                .and(query_param("include", "build,tester"))
                .and(query_param("sort", "-createdDate"))
                .and(query_param("limit", "50"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": [{
                        "type": "betaFeedbackScreenshotSubmissions",
                        "id": "ss-1",
                        "attributes": {
                            "createdDate": "2026-12-08T10:00:00.000-08:00",
                            "comment": "Button is cut off",
                            "deviceModel": "iPhone15,3",
                            "osVersion": "18.1",
                            "batteryPercentage": 54,
                            "screenshots": [{
                                "url": "https://feedback.example.com/a.jpg?sig=1",
                                "width": 1179,
                                "height": 2556,
                                "expirationDate": "2026-12-09T10:00:00.000-08:00"
                            }]
                        },
                        "relationships": {
                            "build": { "data": { "type": "builds", "id": "b-1" } },
                            "tester": { "data": { "type": "betaTesters", "id": "t-1" } }
                        }
                    }],
                    "included": [
                        { "type": "builds", "id": "b-1", "attributes": { "version": "311" } },
                        { "type": "betaTesters", "id": "t-1", "attributes": {
                            "firstName": "Ada", "lastName": "Lovelace", "email": "ada@example.com" } }
                    ],
                    "links": {}
                })))
                .expect(1)
                .mount(&server)
                .await;

            let items = client(server.uri())
                .fetch_screenshot_feedback("app-1", 50)
                .await
                .unwrap();

            assert_eq!(items.len(), 1);
            let item = &items[0];
            assert_eq!(item.feedback.id, "ss-1");
            assert_eq!(item.feedback.comment.as_deref(), Some("Button is cut off"));
            assert_eq!(item.feedback.email.as_deref(), Some("ada@example.com"));
            assert_eq!(item.feedback.tester_first_name.as_deref(), Some("Ada"));
            assert_eq!(item.feedback.tester_last_name.as_deref(), Some("Lovelace"));
            assert_eq!(item.feedback.build_id.as_deref(), Some("b-1"));
            assert_eq!(item.feedback.build_number.as_deref(), Some("311"));
            assert_eq!(item.feedback.battery_percentage, Some(54));
            assert_eq!(item.screenshots.len(), 1);
            assert_eq!(
                item.screenshots[0].url,
                "https://feedback.example.com/a.jpg?sig=1"
            );
            assert_eq!(
                item.screenshots[0].expiration_date.as_deref(),
                Some("2026-12-09T10:00:00.000-08:00")
            );
            // Only the list was requested: the screenshots are passed through,
            // never downloaded.
            assert_eq!(server.received_requests().await.unwrap().len(), 1);
        }

        #[tokio::test]
        async fn crash_feedback_lists_the_crash_submissions_of_the_app() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1/betaFeedbackCrashSubmissions"))
                .and(query_param("include", "build,tester"))
                .and(query_param("sort", "-createdDate"))
                .and(query_param("limit", "20"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(crash_page(&["c-2", "c-1"], None)),
                )
                .expect(1)
                .mount(&server)
                .await;

            let items = client(server.uri())
                .fetch_crash_feedback("app-1", 20)
                .await
                .unwrap();
            let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
            assert_eq!(ids, ["c-2", "c-1"]);
        }

        #[tokio::test]
        async fn follows_next_pages_until_the_limit_and_truncates_to_it() {
            let server = MockServer::start().await;
            let next = format!(
                "{}/v1/apps/app-1/betaFeedbackCrashSubmissions?cursor=Mg&limit=2",
                server.uri()
            );
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1/betaFeedbackCrashSubmissions"))
                .and(query_param("sort", "-createdDate"))
                .and(query_param("limit", "3"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(crash_page(&["c-4", "c-3"], Some(next))),
                )
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1/betaFeedbackCrashSubmissions"))
                .and(query_param("cursor", "Mg"))
                .and(query_param_is_missing("sort"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(crash_page(&["c-2", "c-1"], None)),
                )
                .expect(1)
                .mount(&server)
                .await;

            let items = client(server.uri())
                .fetch_crash_feedback("app-1", 3)
                .await
                .unwrap();
            let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
            assert_eq!(ids, ["c-4", "c-3", "c-2"]);
        }

        #[tokio::test]
        async fn stops_paging_once_the_limit_is_read() {
            let server = MockServer::start().await;
            let next = format!(
                "{}/v1/apps/app-1/betaFeedbackCrashSubmissions?cursor=Mg",
                server.uri()
            );
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1/betaFeedbackCrashSubmissions"))
                .and(query_param("limit", "2"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(crash_page(&["c-4", "c-3"], Some(next))),
                )
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(query_param("cursor", "Mg"))
                .respond_with(ResponseTemplate::new(200).set_body_json(crash_page(&[], None)))
                .expect(0)
                .mount(&server)
                .await;

            let items = client(server.uri())
                .fetch_crash_feedback("app-1", 2)
                .await
                .unwrap();
            assert_eq!(items.len(), 2);
        }

        #[tokio::test]
        async fn a_limit_above_the_api_maximum_asks_for_full_pages() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1/betaFeedbackScreenshotSubmissions"))
                .and(query_param("limit", "200"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({ "data": [], "links": {} })),
                )
                .expect(1)
                .mount(&server)
                .await;

            let items = client(server.uri())
                .fetch_screenshot_feedback("app-1", 1000)
                .await
                .unwrap();
            assert!(items.is_empty());
        }

        #[tokio::test]
        async fn a_zero_limit_returns_nothing_without_a_request() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(500))
                .expect(0)
                .mount(&server)
                .await;

            let c = client(server.uri());
            assert!(c.fetch_crash_feedback("app-1", 0).await.unwrap().is_empty());
            assert!(c
                .fetch_screenshot_feedback("app-1", 0)
                .await
                .unwrap()
                .is_empty());
        }

        #[tokio::test]
        async fn a_failed_list_is_http_and_pending_agreements_is_surfaced() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1/betaFeedbackCrashSubmissions"))
                .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1/betaFeedbackScreenshotSubmissions"))
                .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                    "errors": [{
                        "status": "403",
                        "code": "FORBIDDEN.REQUIRED_AGREEMENTS_MISSING_OR_EXPIRED",
                        "title": "A required agreement is missing or has expired.",
                        "detail": "This request requires an in-effect agreement."
                    }]
                })))
                .mount(&server)
                .await;

            let c = client(server.uri());
            let err = c.fetch_crash_feedback("app-1", 10).await.unwrap_err();
            assert!(
                matches!(err, StackError::Http { status: 404, .. }),
                "{err:?}"
            );
            let err = c.fetch_screenshot_feedback("app-1", 10).await.unwrap_err();
            assert!(
                matches!(err, StackError::PendingAgreements { .. }),
                "{err:?}"
            );
        }

        #[tokio::test]
        async fn a_malformed_list_body_is_a_decode_error() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200).set_body_string("<html>oops</html>"))
                .mount(&server)
                .await;

            let err = client(server.uri())
                .fetch_crash_feedback("app-1", 10)
                .await
                .unwrap_err();
            assert!(matches!(err, StackError::Decode { .. }), "{err:?}");
        }

        #[tokio::test]
        async fn crash_log_reads_the_log_text_of_the_submission() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/betaFeedbackCrashSubmissions/c-1/crashLog"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": {
                        "type": "betaCrashLogs",
                        "id": "log-1",
                        "attributes": { "logText": "Exception Type: EXC_CRASH (SIGABRT)" }
                    },
                    "links": { "self": "https://example.com" }
                })))
                .expect(1)
                .mount(&server)
                .await;

            let log = client(server.uri()).fetch_crash_log("c-1").await.unwrap();
            assert_eq!(log.as_deref(), Some("Exception Type: EXC_CRASH (SIGABRT)"));
        }

        #[tokio::test]
        async fn a_missing_crash_log_is_http_404() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/betaFeedbackCrashSubmissions/c-1/crashLog"))
                .respond_with(ResponseTemplate::new(404).set_body_string("{}"))
                .mount(&server)
                .await;

            let err = client(server.uri())
                .fetch_crash_log("c-1")
                .await
                .unwrap_err();
            assert!(
                matches!(err, StackError::Http { status: 404, .. }),
                "{err:?}"
            );
        }

        #[tokio::test]
        async fn deletes_each_kind_on_its_own_path() {
            let server = MockServer::start().await;
            Mock::given(method("DELETE"))
                .and(path("/v1/betaFeedbackScreenshotSubmissions/ss-1"))
                .respond_with(ResponseTemplate::new(204))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("DELETE"))
                .and(path("/v1/betaFeedbackCrashSubmissions/c-1"))
                .respond_with(ResponseTemplate::new(204))
                .expect(1)
                .mount(&server)
                .await;

            let c = client(server.uri());
            c.delete_screenshot_feedback("ss-1").await.unwrap();
            c.delete_crash_feedback("c-1").await.unwrap();
        }

        #[tokio::test]
        async fn a_refused_delete_is_http_or_pending_agreements() {
            let server = MockServer::start().await;
            Mock::given(method("DELETE"))
                .and(path("/v1/betaFeedbackCrashSubmissions/c-1"))
                .respond_with(ResponseTemplate::new(409).set_body_string("conflict"))
                .mount(&server)
                .await;
            Mock::given(method("DELETE"))
                .and(path("/v1/betaFeedbackScreenshotSubmissions/ss-1"))
                .respond_with(
                    ResponseTemplate::new(403)
                        .set_body_string("A required agreement is missing or has expired."),
                )
                .mount(&server)
                .await;

            let c = client(server.uri());
            let err = c.delete_crash_feedback("c-1").await.unwrap_err();
            assert!(
                matches!(err, StackError::Http { status: 409, .. }),
                "{err:?}"
            );
            let err = c.delete_screenshot_feedback("ss-1").await.unwrap_err();
            assert!(
                matches!(err, StackError::PendingAgreements { .. }),
                "{err:?}"
            );
        }
    }

    /// The client in Apple ID web session mode (see [`super::super::auth`]),
    /// against the mock server: iris paths, session headers, CSRF tokens,
    /// cookie write-back, team selection, expiry and the unsupported
    /// families.
    pub(super) mod session_mode {
        use super::*;
        use crate::auth::apple_session::session::{AppleSession, SessionBlob, SessionJar};
        use crate::auth::apple_session::test_support::olympus_session_body;
        use crate::auth::apple_session::{transport, AppleEndpoints};
        use crate::logging::testing::capture_logs;
        use crate::ports::SessionStore;
        use crate::providers::appstore::auth::SessionAuth;
        use reqwest::cookie::CookieStore as _;
        use reqwest::header::HeaderValue;
        use wiremock::matchers::{body_json, header};

        /// The team the session acts for.
        pub(crate) const TEAM: u64 = 118_291_181;
        const SESSION_COOKIE: &str = "myacinfo-secret-session-value";
        const CSRF: &str = "csrf-secret-token-123";
        const CSRF_TS: &str = "1763550000123";

        /// A [`SessionStore`] that records every save.
        #[derive(Default)]
        pub(crate) struct RecordingStore {
            saved: Mutex<Vec<(String, Vec<u8>)>>,
        }

        impl RecordingStore {
            pub(crate) fn saves(&self) -> Vec<(String, Vec<u8>)> {
                self.saved.lock().unwrap().clone()
            }
        }

        impl SessionStore for RecordingStore {
            fn load(&self, _account_id: String) -> Option<Vec<u8>> {
                None
            }

            fn save(&self, account_id: String, blob: Vec<u8>) {
                self.saved.lock().unwrap().push((account_id, blob));
            }
        }

        /// A session on `base_url` (olympus and iris on the mock server)
        /// holding the session cookie, acting for `team`.
        fn session(base_url: &str, team: Option<u64>) -> AppleSession {
            let endpoints = AppleEndpoints::with_base_urls(base_url, base_url);
            let jar = Arc::new(SessionJar::default());
            let url = reqwest::Url::parse(base_url).unwrap();
            let cookie =
                HeaderValue::from_str(&format!("myacinfo={SESSION_COOKIE}; Path=/; HttpOnly"))
                    .unwrap();
            jar.set_cookies(&mut std::iter::once(&cookie), &url);
            let http = transport::session_client(Arc::clone(&jar)).unwrap();
            AppleSession::from_parts(endpoints, jar, http, None, team)
        }

        /// The Developer Portal team the session-mode client already knows.
        pub(crate) const PORTAL_TEAM: &str = "PORTAL1234";

        /// A session client whose iris and `services-account` bases are the
        /// mock server root (so the API-key tests' `/v1/...` mocks match),
        /// with [`PORTAL_TEAM`] already resolved for [`TEAM`].
        pub(crate) fn client_on(
            base_url: &str,
            team: Option<u64>,
            store: Arc<RecordingStore>,
        ) -> AppStoreClient {
            let mut session = session(base_url, team);
            session.remember_portal_team(TEAM, PORTAL_TEAM.into());
            let auth = SessionAuth::new("acct-1".into(), TEAM, session, store);
            AppStoreClient::with_session_base_url(auth, base_url.to_string())
        }

        fn apps_page() -> serde_json::Value {
            serde_json::json!({
                "data": [{ "type": "apps", "id": "111", "attributes": { "name": "Foo", "bundleId": "com.foo" } }],
                "links": {}
            })
        }

        #[tokio::test]
        async fn with_session_targets_iris_with_session_headers_and_no_bearer() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/iris/v1/apps"))
                .and(header("x-csrf-itc", "[asc-ui]"))
                .respond_with(ResponseTemplate::new(200).set_body_json(apps_page()))
                .expect(1)
                .mount(&server)
                .await;
            let auth = SessionAuth::new(
                "acct-1".into(),
                TEAM,
                session(&server.uri(), Some(TEAM)),
                noop_store(),
            );
            let client = AppStoreClient::with_session(auth);
            assert!(client.is_web_session());

            let apps = client.fetch_apps().await.unwrap();
            assert_eq!(apps[0].id, "111");
            let requests = server.received_requests().await.unwrap();
            let request = &requests[0];
            assert!(request.headers.get("authorization").is_none());
            assert_eq!(
                request.headers.get("cookie").unwrap().to_str().unwrap(),
                format!("myacinfo={SESSION_COOKIE}")
            );
        }

        #[tokio::test]
        async fn beta_feedback_goes_through_iris_with_the_session_and_no_bearer() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path(
                    "/iris/v1/apps/app-1/betaFeedbackScreenshotSubmissions",
                ))
                .and(query_param("include", "build,tester"))
                .and(query_param("sort", "-createdDate"))
                .and(header("x-csrf-itc", "[asc-ui]"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": [{
                        "type": "betaFeedbackScreenshotSubmissions",
                        "id": "ss-1",
                        "attributes": { "screenshots": [{
                            "url": "https://feedback-images.example.com/ss-1.jpg?sig=x",
                            "width": 1, "height": 2
                        }] }
                    }],
                    "links": {}
                })))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/iris/v1/apps/app-1/betaFeedbackCrashSubmissions"))
                .and(header("x-csrf-itc", "[asc-ui]"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": [{ "type": "betaFeedbackCrashSubmissions", "id": "c-1" }]
                })))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/iris/v1/betaFeedbackCrashSubmissions/c-1/crashLog"))
                .and(header("x-csrf-itc", "[asc-ui]"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": { "type": "betaCrashLogs", "id": "l", "attributes": { "logText": "trace" } }
                })))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("DELETE"))
                .and(path("/iris/v1/betaFeedbackScreenshotSubmissions/ss-1"))
                .and(header("x-csrf-itc", "[asc-ui]"))
                .respond_with(ResponseTemplate::new(204))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("DELETE"))
                .and(path("/iris/v1/betaFeedbackCrashSubmissions/c-1"))
                .and(header("x-csrf-itc", "[asc-ui]"))
                .respond_with(ResponseTemplate::new(204))
                .expect(1)
                .mount(&server)
                .await;
            let auth = SessionAuth::new(
                "acct-1".into(),
                TEAM,
                session(&server.uri(), Some(TEAM)),
                noop_store(),
            );
            let client = AppStoreClient::with_session(auth);

            let screenshots = client.fetch_screenshot_feedback("app-1", 10).await.unwrap();
            assert_eq!(
                screenshots[0].screenshots[0].url,
                "https://feedback-images.example.com/ss-1.jpg?sig=x"
            );
            let crashes = client.fetch_crash_feedback("app-1", 10).await.unwrap();
            assert_eq!(crashes[0].id, "c-1");
            assert_eq!(
                client.fetch_crash_log("c-1").await.unwrap().as_deref(),
                Some("trace")
            );
            client.delete_screenshot_feedback("ss-1").await.unwrap();
            client.delete_crash_feedback("c-1").await.unwrap();

            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 5);
            for request in &requests {
                assert!(
                    request.url.path().starts_with("/iris/v1/"),
                    "{}",
                    request.url
                );
                assert!(request.headers.get("authorization").is_none());
                assert_eq!(
                    request.headers.get("cookie").unwrap().to_str().unwrap(),
                    format!("myacinfo={SESSION_COOKIE}")
                );
            }
        }

        #[tokio::test]
        async fn csrf_tokens_of_a_response_are_sent_on_the_next_requests() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps"))
                .and(query_param("limit", "1"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("csrf", CSRF)
                        .insert_header("csrf_ts", CSRF_TS)
                        .set_body_json(apps_page()),
                )
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/v1/betaGroups"))
                .and(header("csrf", CSRF))
                .and(header("csrf_ts", CSRF_TS))
                .and(header("x-csrf-itc", "[asc-ui]"))
                .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                    "data": { "type": "betaGroups", "id": "g1", "attributes": { "name": "QA" } }
                })))
                .expect(1)
                .mount(&server)
                .await;

            let client = client_on(&server.uri(), Some(TEAM), noop_store());
            client.validate().await.unwrap();
            let group = client
                .create_beta_group("app-1", "QA", false, false, true)
                .await
                .unwrap();
            assert_eq!(group.id, "g1");
        }

        #[tokio::test]
        async fn http_401_is_session_expired_but_403_keeps_its_mapping() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps"))
                .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/v1/builds/b1"))
                .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                    "errors": [{ "status": "403", "code": "FORBIDDEN_ERROR", "title": "role" }]
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/v1/apps/app-1/customerReviews"))
                .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                    "errors": [{ "detail": "The agreement is pending acceptance." }]
                })))
                .mount(&server)
                .await;

            let client = client_on(&server.uri(), Some(TEAM), noop_store());
            for err in [
                client.validate().await.unwrap_err(),
                client.fetch_apps().await.unwrap_err(),
            ] {
                assert!(
                    matches!(&err, StackError::SessionExpired { message } if message.contains("401")),
                    "{err:?}"
                );
            }
            assert!(matches!(
                client.fetch_build_detail("b1").await.unwrap_err(),
                StackError::Http { status: 403, .. }
            ));
            assert!(matches!(
                client.fetch_customer_reviews("app-1").await.unwrap_err(),
                StackError::PendingAgreements { .. }
            ));

            // The API-key client keeps its own 401 mapping.
            assert!(!matches!(
                api_key_client(server.uri()).validate().await.unwrap_err(),
                StackError::SessionExpired { .. }
            ));
        }

        #[tokio::test]
        async fn refreshed_cookies_are_saved_back_and_unchanged_ones_are_not() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps"))
                .and(query_param("limit", "1"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("Set-Cookie", "itctx=refreshed-team-ctx; Path=/; HttpOnly")
                        .set_body_json(apps_page()),
                )
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/v1/apps"))
                .and(wiremock::matchers::query_param_is_missing("limit"))
                .respond_with(ResponseTemplate::new(200).set_body_json(apps_page()))
                .mount(&server)
                .await;

            let store = noop_store();
            let client = client_on(&server.uri(), Some(TEAM), Arc::clone(&store));
            client.validate().await.unwrap();
            let saves = store.saves();
            assert_eq!(saves.len(), 1, "one save for the one Set-Cookie");
            assert_eq!(saves[0].0, "acct-1");
            let restored = AppleSession::restore(
                &SessionBlob::from_bytes(saves[0].1.clone()),
                AppleEndpoints::default(),
            )
            .unwrap();
            let mut names = restored.cookie_names();
            names.sort();
            assert_eq!(names, ["itctx", "myacinfo"]);
            assert_eq!(restored.team_id(), Some(TEAM));

            client.fetch_apps().await.unwrap();
            assert_eq!(store.saves().len(), 1, "no Set-Cookie, no save");
        }

        #[tokio::test]
        async fn the_team_is_selected_once_before_the_first_request() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/olympus/v1/session"))
                .respond_with(ResponseTemplate::new(200).set_body_json(olympus_session_body()))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/olympus/v1/session"))
                .and(body_json(
                    serde_json::json!({ "provider": { "providerId": TEAM } }),
                ))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("Set-Cookie", "itctx=team-118291181; Path=/")
                        .set_body_json(serde_json::json!({})),
                )
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/v1/apps"))
                .respond_with(ResponseTemplate::new(200).set_body_json(apps_page()))
                .expect(2)
                .mount(&server)
                .await;

            let store = noop_store();
            // The saved session acts for another team.
            let client = client_on(&server.uri(), Some(222), Arc::clone(&store));
            client.fetch_apps().await.unwrap();
            client.fetch_apps().await.unwrap();

            let routes: Vec<String> = server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .map(|r| format!("{} {}", r.method, r.url.path()))
                .collect();
            assert_eq!(
                routes,
                [
                    "GET /olympus/v1/session",
                    "POST /olympus/v1/session",
                    "GET /v1/apps",
                    "GET /v1/apps"
                ]
            );
            let saves = store.saves();
            assert_eq!(saves.len(), 1, "the switch is saved");
            let restored = AppleSession::restore(
                &SessionBlob::from_bytes(saves[0].1.clone()),
                AppleEndpoints::default(),
            )
            .unwrap();
            assert_eq!(restored.team_id(), Some(TEAM));
        }

        #[tokio::test]
        async fn a_refused_session_while_selecting_the_team_is_session_expired_and_retried() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/olympus/v1/session"))
                .respond_with(ResponseTemplate::new(401))
                .expect(2)
                .mount(&server)
                .await;

            let client = client_on(&server.uri(), None, noop_store());
            for _ in 0..2 {
                assert!(matches!(
                    client.fetch_apps().await.unwrap_err(),
                    StackError::SessionExpired { .. }
                ));
            }
            // No iris request went out.
            assert!(server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| r.url.path().starts_with("/olympus/")));
        }

        #[tokio::test]
        async fn a_team_outside_the_apple_id_is_an_auth_error() {
            let server = MockServer::start().await;
            let mut body = olympus_session_body();
            body["availableProviders"] =
                serde_json::json!([{ "providerId": 999, "name": "Other" }]);
            body["provider"] = serde_json::json!({ "providerId": 999 });
            Mock::given(method("GET"))
                .and(path("/olympus/v1/session"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;

            let client = client_on(&server.uri(), None, noop_store());
            assert!(matches!(
                client.fetch_apps().await.unwrap_err(),
                StackError::Auth { message } if message.contains("118291181")
            ));
        }

        #[tokio::test]
        async fn bundle_id_rename_delete_and_analytics_are_unsupported_without_a_request() {
            let server = MockServer::start().await;
            let c = client_on(&server.uri(), Some(TEAM), noop_store());
            let results: Vec<(&str, Result<(), StackError>)> = vec![
                ("update_bundle_id", c.update_bundle_id("b", "n").await),
                ("delete_bundle_id", c.delete_bundle_id("b").await),
                (
                    "create_analytics_report_request",
                    c.create_analytics_report_request("a", "ONGOING")
                        .await
                        .map(drop),
                ),
                (
                    "fetch_analytics_report_requests_page",
                    c.fetch_analytics_report_requests_page("a", None, 10, None)
                        .await
                        .map(drop),
                ),
                (
                    "fetch_analytics_reports_page",
                    c.fetch_analytics_reports_page("r", None, 10, None)
                        .await
                        .map(drop),
                ),
                (
                    "fetch_analytics_report_instances_page",
                    c.fetch_analytics_report_instances_page("r", None, 10, None)
                        .await
                        .map(drop),
                ),
                (
                    "fetch_analytics_report_segments_page",
                    c.fetch_analytics_report_segments_page("i", 10, None)
                        .await
                        .map(drop),
                ),
                (
                    "download_analytics_segment",
                    c.download_analytics_segment(&format!("{}/seg", server.uri()), 10)
                        .await
                        .map(drop),
                ),
            ];
            for (name, result) in results {
                assert!(
                    matches!(&result, Err(StackError::Unsupported { message }) if message.contains("API key")),
                    "{name}: {result:?}"
                );
            }
            assert!(server.received_requests().await.unwrap().is_empty());
        }

        // --- Provisioning on the Developer Portal --------------------------

        const PORTAL: &str = "ABCDE12345";

        /// A session client on the real layout: iris at `{server}/iris`,
        /// provisioning at `{server}/services-account`, holding `portal` as
        /// the saved Developer Portal team of [`TEAM`] when given.
        fn portal_client(
            server: &MockServer,
            portal: Option<&str>,
            store: Arc<RecordingStore>,
        ) -> AppStoreClient {
            let mut session = session(&server.uri(), Some(TEAM));
            let (endpoints, jar, http, widget) = session.into_parts();
            session = AppleSession::from_parts(
                endpoints.with_developer_base_url(&server.uri()),
                jar,
                http,
                widget,
                Some(TEAM),
            );
            if let Some(portal) = portal {
                session.remember_portal_team(TEAM, portal.into());
            }
            AppStoreClient::with_session(SessionAuth::new("acct-1".into(), TEAM, session, store))
        }

        fn olympus_with(teams: serde_json::Value) -> serde_json::Value {
            serde_json::json!({ "provider": { "providerId": TEAM }, "availableProviders": teams })
        }

        async fn mount_olympus(server: &MockServer, body: serde_json::Value, times: u64) {
            Mock::given(method("GET"))
                .and(path("/olympus/v1/session"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .expect(times)
                .mount(server)
                .await;
        }

        async fn mount_list_teams(server: &MockServer, teams: serde_json::Value, times: u64) {
            Mock::given(method("POST"))
                .and(path("/services-account/QH65B2/account/listTeams.action"))
                .and(header("content-length", "0"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({ "resultCode": 0, "teams": teams })),
                )
                .expect(times)
                .mount(server)
                .await;
        }

        fn empty_page() -> serde_json::Value {
            serde_json::json!({ "data": [], "links": {} })
        }

        async fn requests_to(server: &MockServer, wanted: &str) -> Vec<wiremock::Request> {
            server
                .received_requests()
                .await
                .unwrap()
                .into_iter()
                .filter(|r| r.url.path() == wanted)
                .collect()
        }

        fn header_text<'r>(request: &'r wiremock::Request, name: &str) -> Option<&'r str> {
            request.headers.get(name).and_then(|v| v.to_str().ok())
        }

        fn body_of(request: &wiremock::Request) -> serde_json::Value {
            serde_json::from_slice(&request.body).unwrap()
        }

        #[tokio::test]
        async fn a_single_portal_team_is_resolved_once_saved_and_sent_in_spaceships_read_form() {
            let server = MockServer::start().await;
            mount_olympus(
                &server,
                olympus_with(serde_json::json!([{ "providerId": TEAM, "name": "Main Team" }])),
                1,
            )
            .await;
            // One team on each side: chosen although the names differ in form.
            mount_list_teams(
                &server,
                serde_json::json!([{ "teamId": PORTAL, "name": "MAIN TEAM LLC", "type": "Company/Organization" }]),
                1,
            )
            .await;
            Mock::given(method("POST"))
                .and(path("/services-account/v1/devices"))
                .respond_with(ResponseTemplate::new(200).set_body_json(empty_page()))
                .expect(2)
                .mount(&server)
                .await;
            let store = noop_store();
            let c = portal_client(&server, None, Arc::clone(&store));

            assert!(c.fetch_devices().await.unwrap().is_empty());
            assert!(c.fetch_devices().await.unwrap().is_empty());

            let reads = requests_to(&server, "/services-account/v1/devices").await;
            let read = &reads[0];
            assert_eq!(
                body_of(read),
                serde_json::json!({ "urlEncodedQueryParams": "limit=200&sort=name", "teamId": PORTAL })
            );
            assert_eq!(
                header_text(read, "content-type"),
                Some("application/vnd.api+json")
            );
            assert_eq!(header_text(read, "x-http-method-override"), Some("GET"));
            assert_eq!(
                header_text(read, "x-requested-with"),
                Some("XMLHttpRequest")
            );
            assert_eq!(header_text(read, "accept"), Some("*/*"));
            assert_eq!(
                header_text(read, "accept-encoding"),
                Some(transport::NET_HTTP_ACCEPT_ENCODING)
            );
            assert!(read.headers.get("x-csrf-itc").is_none());
            assert!(read.headers.get("authorization").is_none());
            assert_eq!(
                header_text(read, "cookie"),
                Some(format!("myacinfo={SESSION_COOKIE}").as_str())
            );

            // The binding was saved once, in a version 2 blob the next client reads.
            let saves = store.saves();
            assert_eq!(saves.len(), 1);
            let saved = AppleSession::restore(
                &SessionBlob::from_bytes(saves[0].1.clone()),
                AppleEndpoints::default(),
            )
            .unwrap();
            assert_eq!(saved.portal_team_id(TEAM), Some(PORTAL));
        }

        #[tokio::test]
        async fn several_portal_teams_are_matched_by_the_app_store_connect_team_name() {
            let server = MockServer::start().await;
            mount_olympus(&server, olympus_session_body(), 1).await;
            mount_list_teams(
                &server,
                serde_json::json!([
                    { "teamId": "OTHER11111", "name": "Second Team" },
                    { "teamId": PORTAL, "name": "Main Team" },
                    { "teamId": "THIRD22222", "name": "Unrelated" }
                ]),
                1,
            )
            .await;
            Mock::given(method("POST"))
                .and(path("/services-account/v1/certificates"))
                .and(body_json(serde_json::json!({
                    "urlEncodedQueryParams": "limit=200&sort=displayName",
                    "teamId": PORTAL
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(empty_page()))
                .expect(1)
                .mount(&server)
                .await;
            let c = portal_client(&server, None, noop_store());
            assert!(c.fetch_certificates().await.unwrap().is_empty());
        }

        #[tokio::test]
        async fn an_ambiguous_portal_team_is_refused_without_a_provisioning_request_and_retried() {
            let server = MockServer::start().await;
            mount_olympus(&server, olympus_session_body(), 2).await;
            mount_list_teams(
                &server,
                serde_json::json!([
                    { "teamId": "TWIN111111", "name": "Main Team" },
                    { "teamId": "TWIN222222", "name": "Main Team" }
                ]),
                2,
            )
            .await;
            let store = noop_store();
            let c = portal_client(&server, None, Arc::clone(&store));
            for _ in 0..2 {
                assert!(matches!(
                    c.fetch_profiles().await,
                    Err(StackError::Unsupported { message }) if message.contains("cannot be chosen safely")
                ));
            }
            assert!(requests_to(&server, "/services-account/v1/profiles")
                .await
                .is_empty());
            assert!(store.saves().is_empty(), "nothing resolved, nothing saved");
        }

        #[tokio::test]
        async fn no_portal_team_or_a_foreign_team_is_refused() {
            let server = MockServer::start().await;
            mount_olympus(&server, olympus_session_body(), 1).await;
            mount_list_teams(&server, serde_json::json!([]), 1).await;
            let c = portal_client(&server, None, noop_store());
            assert!(matches!(
                c.fetch_bundle_ids().await,
                Err(StackError::Unsupported { message }) if message.contains("Apple Developer Program")
            ));

            let server = MockServer::start().await;
            mount_olympus(
                &server,
                olympus_with(serde_json::json!([{ "providerId": 999, "name": "Other" }])),
                1,
            )
            .await;
            let c = portal_client(&server, None, noop_store());
            assert!(matches!(
                c.fetch_devices().await,
                Err(StackError::Auth { message }) if message.contains("not one of")
            ));
        }

        #[tokio::test]
        async fn a_saved_portal_team_skips_list_teams_and_the_team_switch() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/services-account/v1/bundleIds"))
                .and(body_json(serde_json::json!({
                    "urlEncodedQueryParams": "limit=200&sort=name",
                    "teamId": PORTAL
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(empty_page()))
                .expect(1)
                .mount(&server)
                .await;
            let c = portal_client(&server, Some(PORTAL), noop_store());
            assert!(c.fetch_bundle_ids().await.unwrap().is_empty());
            assert_eq!(server.received_requests().await.unwrap().len(), 1);
        }

        #[tokio::test]
        async fn single_resource_reads_encode_their_query_like_faraday() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/services-account/v1/certificates/cert-1"))
                .and(body_json(serde_json::json!({
                    "urlEncodedQueryParams": "fields%5Bcertificates%5D=certificateContent%2CdisplayName%2Cname%2CcertificateType%2Cplatform%2CserialNumber%2CexpirationDate%2Cactivated",
                    "teamId": PORTAL
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": { "type": "certificates", "id": "cert-1", "attributes": { "certificateContent": "B64" } }
                })))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path(
                    "/services-account/v1/bundleIds/bid-1/bundleIdCapabilities",
                ))
                .and(body_json(
                    serde_json::json!({ "urlEncodedQueryParams": "", "teamId": PORTAL }),
                ))
                .respond_with(ResponseTemplate::new(200).set_body_json(empty_page()))
                .expect(1)
                .mount(&server)
                .await;
            let c = portal_client(&server, Some(PORTAL), noop_store());
            assert_eq!(
                c.fetch_certificate_content("cert-1")
                    .await
                    .unwrap()
                    .as_deref(),
                Some("B64")
            );
            assert!(c
                .fetch_bundle_id_capabilities("bid-1")
                .await
                .unwrap()
                .is_empty());
        }

        #[tokio::test]
        async fn a_pagination_link_is_followed_on_services_account_whatever_host_it_names() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/services-account/v1/devices"))
                .and(body_json(serde_json::json!({
                    "urlEncodedQueryParams": "limit=200&sort=name",
                    "teamId": PORTAL
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": [{ "type": "devices", "id": "d1", "attributes": {} }],
                    "links": { "next": "https://elsewhere.invalid/services-account/v1/devices?cursor=QU%3D%3D&limit=200" }
                })))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/services-account/v1/devices"))
                .and(body_json(serde_json::json!({
                    "urlEncodedQueryParams": "cursor=QU%3D%3D&limit=200",
                    "teamId": PORTAL
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": [{ "type": "devices", "id": "d2", "attributes": {} }],
                    "links": {}
                })))
                .expect(1)
                .mount(&server)
                .await;
            let c = portal_client(&server, Some(PORTAL), noop_store());
            let ids: Vec<String> = c
                .fetch_devices()
                .await
                .unwrap()
                .into_iter()
                .map(|d| d.id)
                .collect();
            assert_eq!(ids, ["d1", "d2"]);

            // A link without a `/v1/` path is refused, not followed.
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/services-account/v1/profiles"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": [], "included": [], "links": { "next": "https://elsewhere.invalid/steal" }
                })))
                .expect(1)
                .mount(&server)
                .await;
            let c = portal_client(&server, Some(PORTAL), noop_store());
            assert!(matches!(
                c.fetch_profiles().await,
                Err(StackError::Decode { .. })
            ));
        }

        #[tokio::test]
        async fn writes_follow_spaceships_session_shapes() {
            let server = MockServer::start().await;
            let created = |kind: &str| serde_json::json!({ "data": { "type": kind, "id": "new", "attributes": { "capabilityType": "PUSH_NOTIFICATIONS" } } });
            // Creates: a plain POST (no override) with data.attributes.teamId.
            for (resource, kind) in [
                ("devices", "devices"),
                ("bundleIds", "bundleIds"),
                ("bundleIdCapabilities", "bundleIdCapabilities"),
                ("certificates", "certificates"),
                ("profiles", "profiles"),
            ] {
                Mock::given(method("POST"))
                    .and(path(format!("/services-account/v1/{resource}")))
                    .and(|r: &wiremock::Request| {
                        r.headers.get("x-http-method-override").is_none()
                            && header_text(r, "content-type") == Some("application/vnd.api+json")
                            && header_text(r, "x-requested-with") == Some("XMLHttpRequest")
                            && body_of(r)["data"]["attributes"]["teamId"] == PORTAL
                    })
                    .respond_with(ResponseTemplate::new(201).set_body_json(created(kind)))
                    .expect(1)
                    .mount(&server)
                    .await;
            }
            // Deletes: POST with X-HTTP-Method-Override: DELETE, no params (null).
            for resource in [
                "bundleIdCapabilities/cap-1",
                "certificates/cert-1",
                "profiles/prof-1",
            ] {
                Mock::given(method("POST"))
                    .and(path(format!("/services-account/v1/{resource}")))
                    .and(header("x-http-method-override", "DELETE"))
                    .and(header("content-type", "application/vnd.api+json"))
                    .and(body_json(
                        serde_json::json!({ "urlEncodedQueryParams": null, "teamId": PORTAL }),
                    ))
                    .respond_with(ResponseTemplate::new(204))
                    .expect(1)
                    .mount(&server)
                    .await;
            }
            // Update: a real PATCH, application/json, the body unchanged (no teamId).
            Mock::given(method("PATCH"))
                .and(path("/services-account/v1/devices/dev-1"))
                .and(header("content-type", "application/json"))
                .and(body_json(serde_json::json!({
                    "data": { "type": "devices", "id": "dev-1", "attributes": { "status": "DISABLED" } }
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
                .expect(1)
                .mount(&server)
                .await;

            let c = portal_client(&server, Some(PORTAL), noop_store());
            c.create_device("Phone", "IOS", "UDID-1").await.unwrap();
            c.create_bundle_id("com.x", "X", "IOS").await.unwrap();
            c.enable_capability("bid-1", "PUSH_NOTIFICATIONS")
                .await
                .unwrap();
            c.create_certificate("CSR", "DISTRIBUTION", None, None)
                .await
                .unwrap();
            c.create_profile("P", "IOS_APP_STORE", "bid-1", &["cert-1".into()], &[])
                .await
                .unwrap();
            c.disable_capability("cap-1").await.unwrap();
            c.revoke_certificate("cert-1").await.unwrap();
            c.delete_profile("prof-1").await.unwrap();
            c.update_device("dev-1", None, Some("DISABLED"))
                .await
                .unwrap();

            // The device create carries exactly spaceship's body.
            let creates = requests_to(&server, "/services-account/v1/devices").await;
            assert_eq!(
                body_of(&creates[0]),
                serde_json::json!({ "data": { "type": "devices", "attributes": {
                    "name": "Phone", "platform": "IOS", "udid": "UDID-1", "teamId": PORTAL
                } } })
            );
        }

        #[tokio::test]
        async fn a_gzipped_portal_answer_is_inflated() {
            use flate2::write::GzEncoder;
            use std::io::Write as _;
            let mut gz = GzEncoder::new(Vec::new(), flate2::Compression::default());
            gz.write_all(
                serde_json::json!({
                    "data": [{ "type": "devices", "id": "gz-1", "attributes": { "name": "Zipped" } }],
                    "links": {}
                })
                .to_string()
                .as_bytes(),
            )
            .unwrap();
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/services-account/v1/devices"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-encoding", "gzip")
                        .insert_header("content-type", "application/vnd.api+json")
                        .set_body_bytes(gz.finish().unwrap()),
                )
                .mount(&server)
                .await;
            let c = portal_client(&server, Some(PORTAL), noop_store());
            assert_eq!(c.fetch_devices().await.unwrap()[0].name, "Zipped");
        }

        #[tokio::test]
        async fn portal_401_is_session_expired_and_portal_csrf_is_kept_apart() {
            let server = MockServer::start().await;
            mount_olympus(&server, olympus_session_body(), 1).await;
            Mock::given(method("POST"))
                .and(path("/services-account/QH65B2/account/listTeams.action"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("csrf", CSRF)
                        .insert_header("csrf_ts", CSRF_TS)
                        .set_body_json(serde_json::json!({
                            "resultCode": 0,
                            "teams": [{ "teamId": PORTAL, "name": "Main Team" }]
                        })),
                )
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/services-account/v1/devices"))
                .and(header("csrf", CSRF))
                .and(header("csrf_ts", CSRF_TS))
                .respond_with(ResponseTemplate::new(401))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/iris/v1/apps"))
                .respond_with(ResponseTemplate::new(200).set_body_json(apps_page()))
                .expect(1)
                .mount(&server)
                .await;
            let c = portal_client(&server, None, noop_store());
            assert!(matches!(
                c.fetch_devices().await,
                Err(StackError::SessionExpired { message }) if message.contains("Developer Portal")
            ));
            // The portal's tokens never go to iris.
            c.fetch_apps().await.unwrap();
            let iris = requests_to(&server, "/iris/v1/apps").await;
            assert!(iris[0].headers.get("csrf").is_none());

            // A list-teams 401 is an expired session too.
            let server = MockServer::start().await;
            mount_olympus(&server, olympus_session_body(), 1).await;
            Mock::given(method("POST"))
                .and(path("/services-account/QH65B2/account/listTeams.action"))
                .respond_with(ResponseTemplate::new(401))
                .mount(&server)
                .await;
            let c = portal_client(&server, None, noop_store());
            assert!(matches!(
                c.fetch_certificates().await,
                Err(StackError::SessionExpired { .. })
            ));
        }

        #[tokio::test]
        async fn presigned_uploads_never_carry_the_session() {
            let server = MockServer::start().await;
            let image = b"img".to_vec();
            Mock::given(method("POST"))
                .and(path("/v1/appScreenshots"))
                .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                    "data": { "type": "appScreenshots", "id": "shot-1", "attributes": {
                        "uploadOperations": [{
                            "method": "PUT", "url": format!("{}/upload/0", server.uri()),
                            "length": image.len(), "offset": 0, "requestHeaders": []
                        }]
                    } }
                })))
                .mount(&server)
                .await;
            Mock::given(method("PUT"))
                .and(path("/upload/0"))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("PATCH"))
                .and(path("/v1/appScreenshots/shot-1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": { "type": "appScreenshots", "id": "shot-1", "attributes": {} }
                })))
                .mount(&server)
                .await;

            let client = client_on(&server.uri(), Some(TEAM), noop_store());
            client
                .upload_screenshot("set-1", "a.png", &image)
                .await
                .unwrap();
            let requests = server.received_requests().await.unwrap();
            let put = requests
                .iter()
                .find(|r| r.method.as_str() == "PUT")
                .unwrap();
            assert!(put.headers.get("cookie").is_none());
            assert!(put.headers.get("x-csrf-itc").is_none());
            assert!(put.headers.get("authorization").is_none());
            let reserve = requests
                .iter()
                .find(|r| r.method.as_str() == "POST")
                .unwrap();
            assert!(reserve.headers.get("cookie").is_some());
        }

        #[tokio::test]
        async fn no_session_secret_reaches_the_debug_trace_or_the_host_log() {
            let capture = capture_logs();
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("csrf", CSRF)
                        .insert_header("csrf_ts", CSRF_TS)
                        .insert_header(
                            "Set-Cookie",
                            "DES5c148586=\"HSARM-trust-secret==SRVT\"; Path=/; Max-Age=60",
                        )
                        .set_body_json(apps_page()),
                )
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/v1/betaGroups"))
                .respond_with(ResponseTemplate::new(401).set_body_string("{}"))
                .mount(&server)
                .await;

            let logger = Arc::new(CapturingLogger::default());
            let client = client_on(&server.uri(), Some(TEAM), noop_store())
                .with_debug_logger(Some(logger.clone() as Arc<dyn DebugLogger>));
            client.validate().await.unwrap();
            let err = client
                .create_beta_group("app-1", "QA", false, false, true)
                .await
                .unwrap_err();
            assert!(matches!(err, StackError::SessionExpired { .. }));

            // The second request really carried the tokens and the cookies…
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests[1].headers.get("csrf").unwrap(), CSRF);
            let cookies = requests[1].headers.get("cookie").unwrap().to_str().unwrap();
            assert!(cookies.contains(SESSION_COOKIE) && cookies.contains("HSARM-trust-secret"));

            // …and none of them reached a logger or an error.
            let trace = logger.messages().join("\n");
            assert!(trace.contains("curl -X POST") && trace.contains("csrf: [redacted]"));
            let everything = format!("{trace}\n{}\n{err:?}", capture.all_text());
            for secret in [SESSION_COOKIE, CSRF, CSRF_TS, "HSARM-trust-secret"] {
                assert!(!everything.contains(secret), "{secret} leaked");
            }
        }
    }

    /// The network audit of App Store Connect requests: the API key's JWT
    /// bearer and its expiry, the web session's cookie credential and
    /// headers, and a pre-signed upload's missing credential.
    mod audit_hints {
        use super::*;
        use crate::audit::scope::operation;
        use crate::audit::testing::RecordingSink;
        use crate::audit::{
            NetworkAuditBodyState, NetworkAuditCredentialKind as Cred, NetworkAuditProvider as Prov,
        };
        use wiremock::matchers::header;

        #[tokio::test]
        async fn an_api_key_request_carries_its_jwt_and_expiry() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps"))
                .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"data":[]}"#))
                .mount(&server)
                .await;
            let sink = RecordingSink::new(true);
            let target = sink.target(Some("asc-1"), Prov::AppleApi);
            let client = api_key_client(server.uri());
            operation(Some(&target), "provider.validate", client.validate())
                .await
                .unwrap();

            let entries = sink.entries();
            assert_eq!(entries.len(), 1);
            let e = &entries[0];
            assert_eq!(e.credential_kind, Cred::AscJwt);
            let bearer = e
                .request_headers
                .iter()
                .find(|h| h.name == "authorization")
                .map(|h| h.value.clone())
                .unwrap();
            let token = bearer.strip_prefix("Bearer ").unwrap();
            // The hint is the token's own `exp`, which App Store Connect caps
            // at 20 minutes from signing.
            let exp = e.token_expires_at_ms.unwrap();
            assert_eq!(Some(exp), crate::audit::credential::jwt_exp_ms(token));
            let ahead = exp - e.started_at_ms;
            assert!((0..=20 * 60 * 1000 + 5_000).contains(&ahead), "{ahead}");
            assert_eq!(e.url, format!("{}/v1/apps?limit=1", server.uri()));
        }

        #[tokio::test]
        async fn a_web_session_request_is_a_session_cookie_credential_with_its_headers() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/apps"))
                .and(header("x-csrf-itc", "[asc-ui]"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("Set-Cookie", "myacinfo=refreshed; Path=/")
                        .set_body_string(r#"{"data":[],"links":{}}"#),
                )
                .mount(&server)
                .await;
            let sink = RecordingSink::new(true);
            let target = sink.target(Some("asc-web"), Prov::AppleWebSession);
            let client =
                session_mode::client_on(&server.uri(), Some(session_mode::TEAM), noop_store());
            operation(Some(&target), "provider.fetch_apps", client.fetch_apps())
                .await
                .unwrap();

            let e = &sink.entries()[0];
            assert_eq!(e.provider, Prov::AppleWebSession);
            assert_eq!(e.credential_kind, Cred::AppleSessionCookie);
            assert_eq!(e.token_expires_at_ms, None);
            assert!(e
                .request_headers
                .iter()
                .any(|h| h.name == "x-csrf-itc" && h.value == "[asc-ui]"));
            // The jar adds its cookie below request building: not in the
            // entry's request headers. The refreshed one is in the response.
            assert!(!e.request_headers.iter().any(|h| h.name == "cookie"));
            assert!(e
                .response_headers
                .iter()
                .any(|h| h.name == "set-cookie" && h.value.starts_with("myacinfo=refreshed")));
        }

        #[tokio::test]
        async fn a_pre_signed_upload_carries_no_credential_even_with_a_session() {
            let server = MockServer::start().await;
            Mock::given(method("PUT"))
                .and(path("/upload"))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&server)
                .await;
            let sink = RecordingSink::new(true);
            let target = sink.target(Some("asc-web"), Prov::AppleWebSession);
            let client =
                session_mode::client_on(&server.uri(), Some(session_mode::TEAM), noop_store());
            let op = UploadOperation {
                method: "PUT".into(),
                url: format!("{}/upload?X-Amz-Signature=sig", server.uri()),
                length: 4,
                offset: 0,
                request_headers: vec![HttpHeader {
                    name: "Content-Type".into(),
                    value: "image/png".into(),
                }],
            };
            operation(
                Some(&target),
                "app_metadata.upload_screenshot",
                client.send_upload(&op, &[0x89, b'P', b'N', b'G']),
            )
            .await
            .unwrap();

            let e = &sink.entries()[0];
            assert_eq!(e.operation, "app_metadata.upload_screenshot");
            assert_eq!(e.credential_kind, Cred::Unauthenticated);
            assert_eq!(e.url, op.url);
            assert_eq!(e.request_body_state, NetworkAuditBodyState::Binary);
            assert_eq!(e.request_size_bytes, 4);
            assert_eq!(e.response_body_state, NetworkAuditBodyState::Empty);
        }
    }
}
