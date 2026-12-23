pub(crate) mod localization_updates;
pub(crate) mod server_notifications;
pub(crate) mod stores;
pub(crate) mod webhooks;

/// A decrypted (or to-be-encrypted) `.scexport` account export, in the shape the
/// Dart host consumes. `credentials` is keyed by the host's *schema* keys — for
/// App Store Connect that is `issuerId` / `keyId` / `privateKeyP8`, so the host
/// can feed the map straight into the connect flow. The FRB layer remaps to/from
/// the iOS on-disk credential keys (`issuerID` / `privateKeyID` / `privateKey`)
/// at the boundary, keeping the cross-platform file format unchanged.
///
/// `provider_type` is the raw discriminator from the file (`"apple"`,
/// `"firebase"`, `"googlePlay"`), serialized camelCase as `providerType`.
///
/// `apps_bundles` (serialized `appsBundles`) is the optional per-app export scope:
/// the list of app bundle ids the file grants access to. The core only carries it
/// through — it does not interpret it. The host decides what `None`/empty means
/// (conventionally "all apps").
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AccountExport {
    pub name: String,
    pub provider_type: String,
    pub apps_bundles: Option<Vec<String>>,
    pub credentials: std::collections::HashMap<String, String>,
}

/// Cross-provider app metadata. Mirrors the Swift `AppInfo` from `StackProtocols`,
/// which is dissolved into the core (see RUST_CORE_PLAN.md §4).
///
/// Serializes camelCase (`bundleId`, not `bundle_id`) so persisted blobs match the
/// iOS-facing contract — see [`crate::service::sync::SyncService`].
///
/// Per service: App Store Connect sets `id` to the app's App Store Connect id
/// and `bundle_id` to its bundle identifier. Google Play has no separate app id,
/// so both `id` and `bundle_id` are the package name (e.g. `com.example.app`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub id: String,
    pub name: String,
    pub bundle_id: String,
    /// The app's platform: `Some("ANDROID")` for Google Play apps, `None` for
    /// App Store Connect apps (an ASC app can span several platforms).
    pub platform: Option<String>,
}

/// The developer's response attached to a [`CustomerReview`]. Dates are raw
/// ISO8601 strings; the core does no date parsing (the host owns that).
///
/// Google Play replies have no id or state of their own: `id` repeats the
/// review's opaque [`CustomerReview::id`] and `state` is always `None`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
pub struct ReviewResponse {
    pub id: String,
    pub body: Option<String>,
    pub state: Option<String>,
    pub last_modified_date: Option<String>,
}

/// A single end-user store review, optionally with the developer's response.
/// Dates are raw ISO8601 strings; the core does no date parsing.
///
/// Per service: for App Store Connect, `id` is the ASC review id. For Google
/// Play, `id` is an opaque composite (`{packageName}/{reviewId}`) that the core
/// needs to reply; hosts must treat every review id as opaque. Play has no
/// territory (`territory` is `None`) and no creation date: `created_date`
/// carries the last time the user wrote or edited the review.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
pub struct CustomerReview {
    pub id: String,
    pub rating: i32,
    pub title: Option<String>,
    pub body: Option<String>,
    pub reviewer_nickname: Option<String>,
    pub created_date: Option<String>,
    pub territory: Option<String>,
    pub response: Option<ReviewResponse>,
}

/// One page of customer reviews plus an opaque token to fetch the next page.
/// `next_token` is `None` on the last page; otherwise pass it back verbatim as
/// the next call's `page_token` (for App Store Connect it is the JSON:API
/// `links.next` URL, for Google Play the API's `nextPageToken`).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CustomerReviewsPage {
    pub reviews: Vec<CustomerReview>,
    pub next_token: Option<String>,
}

/// A review submission to App Store review (the act of submitting an app version
/// for review), with the resolved version and submitter where available. Dates
/// are raw ISO8601 strings; the core does no date parsing.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
pub struct ReviewSubmission {
    pub id: String,
    pub app_id: String,
    pub platform: Option<String>,
    pub submitted_date: Option<String>,
    pub state: Option<String>,
    pub version_string: Option<String>,
    pub version_id: Option<String>,
    pub submitted_by_name: Option<String>,
    pub submitted_by_email: Option<String>,
}

/// An App Store version of an app. Dates are raw ISO8601 strings; the core does
/// no date parsing (the host owns that).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
pub struct AppStoreVersionInfo {
    pub id: String,
    pub app_id: String,
    pub platform: Option<String>,
    pub app_store_state: Option<String>,
    pub app_version_state: Option<String>,
    pub version_string: Option<String>,
    pub copyright: Option<String>,
    pub release_type: Option<String>,
    pub created_date: Option<String>,
    /// `earliestReleaseDate`: when a version with the release type `SCHEDULED`
    /// goes on sale at the earliest. `None` when no date is set.
    #[uniffi(default = None)]
    pub earliest_release_date: Option<String>,
}

/// An App Store version's phased (staged) release. App Store Connect exposes
/// exactly one per version via the singular `appStoreVersionPhasedRelease`
/// relationship. `state` carries the raw ASC `phasedReleaseState` value
/// (`INACTIVE` / `ACTIVE` / `PAUSED` / `COMPLETE`) — the record field is named
/// `state` even though the attribute is `phasedReleaseState`. `start_date` is a
/// raw ISO8601 string; the core does no date parsing (the host owns that). All
/// optional fields are `None` when the corresponding attribute is absent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct PhasedReleaseInfo {
    pub id: String,
    pub state: Option<String>,
    pub start_date: Option<String>,
    pub total_pause_duration: Option<i32>,
    pub current_day_number: Option<i32>,
}

/// A build (TestFlight / App Store Connect) of an app. `version` is the build
/// number (the ASC `version` attribute, distinct from a version string). Dates
/// are raw ISO8601 strings; the core does no date parsing (the host owns that).
///
/// Beyond the build's own attributes this record also carries enrichment
/// resolved from JSON:API `included` related resources — the marketing version
/// and platform (from `preReleaseVersion`), the external/internal build states
/// and auto-notify flag (from `buildBetaDetail`), and the beta review state and
/// submission date (from `betaAppReviewSubmission`). These enrichment fields are
/// only populated when the corresponding relationship is requested via `include`
/// (and present); they are `None` otherwise. `icon_url` is computed from the
/// build's `iconAssetToken` template.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BuildInfo {
    pub id: String,
    pub app_id: String,
    pub version: Option<String>,
    pub uploaded_date: Option<String>,
    pub expired: Option<bool>,
    pub processing_state: Option<String>,
    pub min_os_version: Option<String>,
    pub expiration_date: Option<String>,
    /// From included `preReleaseVersion.attributes.version`.
    pub marketing_version: Option<String>,
    /// From included `preReleaseVersion.attributes.platform`.
    pub platform: Option<String>,
    /// From included `buildBetaDetail.attributes.externalBuildState`.
    pub external_build_state: Option<String>,
    /// From included `buildBetaDetail.attributes.internalBuildState`.
    pub internal_build_state: Option<String>,
    /// From included `buildBetaDetail.attributes.autoNotifyEnabled`.
    pub auto_notify_enabled: Option<bool>,
    /// From included `betaAppReviewSubmission.attributes.betaReviewState`.
    pub beta_review_state: Option<String>,
    /// From included `betaAppReviewSubmission.attributes.submittedDate` (raw ISO8601).
    pub submitted_date: Option<String>,
    /// Build attribute `computedMinMacOsVersion`.
    pub computed_min_mac_os_version: Option<String>,
    /// Build attribute `computedMinVisionOsVersion`.
    pub computed_min_vision_os_version: Option<String>,
    /// Build attribute `buildAudienceType`.
    pub build_audience_type: Option<String>,
    /// Build attribute `usesNonExemptEncryption`.
    pub uses_non_exempt_encryption: Option<bool>,
    /// Computed from the build's `iconAssetToken` template (`{w}`/`{h}`/`{f}`
    /// substituted). `None` when no template URL is present.
    pub icon_url: Option<String>,
}

/// One page of builds plus an opaque token to fetch the next page. `next_token`
/// is `None` on the last page; otherwise pass it back verbatim as the next call's
/// `page_token` (it is the JSON:API `links.next` URL). Mirrors
/// [`CustomerReviewsPage`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct BuildsPage {
    pub builds: Vec<BuildInfo>,
    pub next_token: Option<String>,
}

/// The full detail of a single build: the enriched [`BuildInfo`] plus its
/// associated beta groups and per-locale "What to Test" localizations, all
/// resolved from the JSON:API `included` section of the build document.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct BuildDetailInfo {
    pub build: BuildInfo,
    pub beta_groups: Vec<BetaGroupInfo>,
    pub localizations: Vec<BetaBuildLocalizationInfo>,
}

/// A TestFlight beta group (internal or external) of an app. Dates are raw
/// ISO8601 strings; the core does no date parsing (the host owns that).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BetaGroupInfo {
    pub id: String,
    pub app_id: String,
    pub name: Option<String>,
    pub created_date: Option<String>,
    pub is_internal_group: Option<bool>,
    pub has_access_to_all_builds: Option<bool>,
    pub public_link_enabled: Option<bool>,
    pub public_link: Option<String>,
    pub feedback_enabled: Option<bool>,
}

/// A TestFlight "What to Test" localization for a single build, keyed by
/// `locale`. `whats_new` carries the per-locale testing notes shown to testers.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BetaBuildLocalizationInfo {
    pub id: String,
    pub locale: String,
    pub whats_new: Option<String>,
}

/// A TestFlight app-level localization, keyed by `locale`. `feedback_email` is
/// the per-locale address testers' feedback is sent to, and `description` is the
/// per-locale TestFlight test description shown to testers.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BetaAppLocalizationInfo {
    pub id: String,
    pub locale: String,
    pub feedback_email: Option<String>,
    pub description: Option<String>,
}

/// An App Store Connect accessibility declaration for a single device family of
/// an app. `device_family` is the ASC device-family value (e.g. `IPHONE`,
/// `IPAD`, `MAC`); `state` is the publication state (`DRAFT`, `PUBLISHED`,
/// `REPLACED`) when present. The nine `supports_*` flags declare which
/// accessibility features the app supports for that device family.
///
/// Note: the App Store Connect wire attribute for
/// [`Self::supports_differentiate_without_color`] is
/// `supportsDifferentiateWithoutColorAlone` (with an `Alone` suffix); the field
/// is named without the suffix here for the host's benefit.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AccessibilityDeclarationInfo {
    pub id: String,
    pub device_family: String,
    pub state: Option<String>,
    pub supports_audio_descriptions: bool,
    pub supports_captions: bool,
    pub supports_dark_interface: bool,
    pub supports_differentiate_without_color: bool,
    pub supports_larger_text: bool,
    pub supports_reduced_motion: bool,
    pub supports_sufficient_contrast: bool,
    pub supports_voice_control: bool,
    pub supports_voiceover: bool,
}

/// A registered device of the connected App Store Connect account (a development
/// device used for provisioning). `name` and `status` are non-optional with sane
/// fallbacks (`""` and `"ENABLED"`) applied at the wire-mapping boundary when the
/// attribute is absent; the remaining attributes are optional.
///
/// `platform` is the raw ASC `BundleIdPlatform` value (`IOS`, `MAC_OS`, or
/// `UNIVERSAL`); `status` is the raw ASC device status (`ENABLED` or `DISABLED`).
/// `device_class` mirrors the ASC `deviceClass` attribute and `added_date` the
/// `addedDate` attribute — a raw ISO8601 string passed through verbatim (the host
/// owns any date parsing). All raw ASC strings are forwarded without remapping.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub udid: Option<String>,
    pub platform: Option<String>,
    pub device_class: Option<String>,
    pub model: Option<String>,
    pub status: String,
    pub added_date: Option<String>,
}

/// A bundle ID (App ID) registered for the connected App Store Connect account.
///
/// `identifier`, `name`, and `platform` are non-optional with an empty-string
/// fallback applied at the wire-mapping boundary when the attribute is absent;
/// `seed_id` is optional (the ASC `seedId` attribute). `platform` is the raw ASC
/// `BundleIdPlatform` value (`IOS`, `MAC_OS`, or `UNIVERSAL`), forwarded without
/// remapping.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BundleIdInfo {
    pub id: String,
    #[serde(default)]
    pub identifier: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub platform: String,
    pub seed_id: Option<String>,
}

/// A capability enabled on a bundle ID (e.g. `PUSH_NOTIFICATIONS`,
/// `FONT_INSTALLATION`, `CARPLAY_CHARGING`).
///
/// `capability_type` is the raw ASC `capabilityType` string, forwarded verbatim:
/// App Store Connect keeps adding values, so the core never models it as a closed
/// enum. The wire-mapping boundary skips resources whose `capabilityType` is
/// missing or empty.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BundleIdCapabilityInfo {
    pub id: String,
    pub capability_type: String,
}

/// A signing certificate registered for the connected App Store Connect account
/// (development, distribution, push, Pass Type ID, or Apple Pay merchant
/// certificate).
///
/// `display_name`, `name`, and `certificate_type` are non-optional with an
/// empty-string fallback applied at the wire-mapping boundary when the attribute
/// is absent; `platform`, `serial_number`, and `expiration_date` are optional.
/// `certificate_type` is the raw ASC `CertificateType` value (e.g.
/// `IOS_DEVELOPMENT`, `IOS_DISTRIBUTION`, `MAC_APP_DISTRIBUTION`), forwarded
/// without remapping. `expiration_date` is the raw ISO8601 string passed through
/// verbatim — the core does no date parsing.
///
/// `is_activated` maps the ASC `activated` attribute (note the wire key is
/// `activated`, not `isActivated`). `certificate_content` is the base64-encoded
/// certificate payload: it is `None` for list results (the list omits it) and
/// `Some` after a create or single-resource fetch.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct CertificateInfo {
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub certificate_type: String,
    pub platform: Option<String>,
    pub serial_number: Option<String>,
    pub expiration_date: Option<String>,
    pub is_activated: bool,
    pub certificate_content: Option<String>,
}

/// A provisioning profile registered for the connected App Store Connect
/// account, pairing a bundle ID with the certificates (and, for development
/// profiles, the devices) it authorizes.
///
/// `name`, `profile_type`, and `profile_state` are non-optional with an
/// empty-string fallback applied at the wire-mapping boundary when the attribute
/// is absent; `platform`, `uuid`, `bundle_id`, `created_date`, and
/// `expiration_date` are optional. `profile_type` is the raw ASC `profileType`
/// value (e.g. `IOS_APP_DEVELOPMENT`, `IOS_APP_STORE`, `MAC_APP_STORE`),
/// forwarded without remapping; `profile_state` is the raw `profileState` value
/// (e.g. `ACTIVE`, `INVALID`).
///
/// `bundle_id` is the RESOLVED bundle identifier string (e.g. `com.acme.app`),
/// looked up from the JSON:API `included[]` bundleIds by the profile's
/// `bundleId` relationship id — not the relationship id itself. It is `None` when
/// the profile carries no `bundleId` relationship, when the referenced bundle ID
/// is absent from `included[]`, or on the create path (the host does not resolve
/// it there).
///
/// `created_date` and `expiration_date` are raw ISO8601 strings passed through
/// verbatim — the core does no date parsing. `profile_content` is the base64-
/// encoded `.mobileprovision` payload: it is `None` for list results (the list
/// omits it) and `Some` after a create or single-resource content fetch.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct ProvisioningProfileInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub profile_type: String,
    #[serde(default)]
    pub profile_state: String,
    pub platform: Option<String>,
    pub uuid: Option<String>,
    pub bundle_id: Option<String>,
    pub created_date: Option<String>,
    pub expiration_date: Option<String>,
    pub profile_content: Option<String>,
}

/// The TestFlight "Test Information" beta review detail for an app: the beta
/// review contact (name, email, phone), optional demo account credentials, and
/// reviewer notes. App Store Connect exposes exactly one per app (the singular
/// `betaAppReviewDetail` relationship). All attributes are optional.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BetaAppReviewDetailInfo {
    pub id: String,
    pub contact_first_name: Option<String>,
    pub contact_last_name: Option<String>,
    pub contact_email: Option<String>,
    pub contact_phone: Option<String>,
    pub demo_account_name: Option<String>,
    pub demo_account_password: Option<String>,
    pub is_demo_account_required: Option<bool>,
    pub notes: Option<String>,
}

/// The App Store version "App Review Information" detail: the app-review contact
/// (name, email, phone), optional demo account credentials, and reviewer notes
/// surfaced at submission time. App Store Connect exposes exactly one per version
/// (the singular `appStoreReviewDetail` relationship). All attributes are
/// optional. This is version-scoped, distinct from [`BetaAppReviewDetailInfo`]
/// (which is the TestFlight/app-scoped beta review detail).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AppReviewDetailInfo {
    pub id: String,
    pub contact_first_name: Option<String>,
    pub contact_last_name: Option<String>,
    pub contact_email: Option<String>,
    pub contact_phone: Option<String>,
    pub notes: Option<String>,
    pub demo_account_name: Option<String>,
    pub demo_account_password: Option<String>,
    pub is_demo_account_required: Option<bool>,
}

/// An App Store app-info localization, keyed by `locale`. Carries the per-locale
/// App Store listing metadata: the `name` and `subtitle` shown on the product
/// page, plus the three privacy links/text (`privacy_policy_url`,
/// `privacy_choices_url`, `privacy_policy_text`). All attributes are optional;
/// App Store Connect serializes them camelCase (`privacyPolicyUrl`,
/// `privacyChoicesUrl`, `privacyPolicyText`), which `rename_all = "camelCase"`
/// maps without any per-field rename.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AppInfoLocalizationInfo {
    pub id: String,
    pub locale: String,
    pub name: Option<String>,
    pub subtitle: Option<String>,
    pub privacy_policy_url: Option<String>,
    pub privacy_choices_url: Option<String>,
    pub privacy_policy_text: Option<String>,
}

/// The full App Info detail for an app: the app-info resource's own ids and
/// category/age-rating wiring, merged with the owning app's `sku`,
/// `primary_locale`, and `content_rights_declaration`. `localizations` reuses the
/// sibling [`AppInfoLocalizationInfo`] record, and `age_rating` carries the
/// resolved [`AgeRatingDeclarationInfo`] when present in the JSON:API `included`
/// section. The category ids are resolved from the app-info resource's
/// relationships (not its attributes). All optional fields are `None` when the
/// corresponding attribute / relationship is absent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AppInfoDetails {
    pub app_info_id: String,
    pub app_id: String,
    pub sku: Option<String>,
    pub primary_locale: Option<String>,
    pub content_rights_declaration: Option<String>,
    pub primary_category_id: Option<String>,
    pub primary_subcategory_one_id: Option<String>,
    pub secondary_category_id: Option<String>,
    pub secondary_subcategory_one_id: Option<String>,
    pub age_rating_declaration_id: Option<String>,
    pub app_store_age_rating: Option<String>,
    pub localizations: Vec<AppInfoLocalizationInfo>,
    pub age_rating: Option<AgeRatingDeclarationInfo>,
}

/// An App Store age-rating declaration. Every content attribute is a raw ASC
/// enum string (e.g. `NONE` / `INFREQUENT_OR_MILD` / `FREQUENT_OR_INTENSE`)
/// passed through verbatim; the four `is_*` flags are booleans. All attributes
/// are optional and are `None` when absent from the response.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AgeRatingDeclarationInfo {
    pub id: String,
    pub alcohol_tobacco_or_drug_use_or_references: Option<String>,
    pub contests: Option<String>,
    pub gambling_simulated: Option<String>,
    pub guns_or_other_weapons: Option<String>,
    pub medical_or_treatment_information: Option<String>,
    pub profanity_or_crude_humor: Option<String>,
    pub sexual_content_graphic_and_nudity: Option<String>,
    pub sexual_content_or_nudity: Option<String>,
    pub horror_or_fear_themes: Option<String>,
    pub mature_or_suggestive_themes: Option<String>,
    pub violence_cartoon_or_fantasy: Option<String>,
    pub violence_realistic: Option<String>,
    pub violence_realistic_prolonged_graphic_or_sadistic: Option<String>,
    pub is_advertising: Option<bool>,
    pub is_gambling: Option<bool>,
    pub is_unrestricted_web_access: Option<bool>,
    pub is_user_generated_content: Option<bool>,
    pub age_rating_override_v2: Option<String>,
}

/// An App Store app category, with the ids of its subcategories. Deliberately
/// NON-recursive (UniFFI-friendly): `subcategory_ids` carries only the ids of the
/// nested subcategories, leaving the host to materialize the tree from a flat
/// list of [`AppCategoryInfo`] values if it needs the nesting.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AppCategoryInfo {
    pub id: String,
    pub subcategory_ids: Vec<String>,
}

/// An App Store version localization, keyed by `locale`. Carries the per-locale
/// version listing metadata shown on the product page: `description`, `keywords`,
/// `promotional_text`, the `support_url`/`marketing_url` links, and the
/// `whats_new` release notes. App Store Connect serializes the URL/notes
/// attributes camelCase (`promotionalText`, `supportUrl`, `marketingUrl`,
/// `whatsNew`), which `rename_all = "camelCase"` maps without any per-field
/// rename. All attributes are optional and are `None` when absent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AppStoreLocalizationInfo {
    pub id: String,
    pub locale: Option<String>,
    pub description: Option<String>,
    pub keywords: Option<String>,
    pub promotional_text: Option<String>,
    pub support_url: Option<String>,
    pub marketing_url: Option<String>,
    pub whats_new: Option<String>,
}

/// A set of App Store screenshots for a single device display type within a
/// version localization. `display_type` carries the raw ASC
/// `screenshotDisplayType` value (e.g. `APP_IPHONE_67`) passed through verbatim,
/// and `screenshots` lists the set's screenshots in the relationship order
/// reported by App Store Connect.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotSetInfo {
    pub id: String,
    pub display_type: Option<String>,
    pub screenshots: Vec<ScreenshotInfo>,
}

/// A single App Store screenshot. `image_url` is computed from the screenshot's
/// `imageAsset` template (`{w}`/`{h}`/`{f}` substituted, defaulting to 512/512/png),
/// exactly as the build icon URL is; it is `None` when no template URL is present.
/// `width`/`height` come from the `imageAsset` dimensions, and `file_name` /
/// `file_size` from the screenshot's own attributes. All optional fields are
/// `None` when the corresponding attribute is absent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotInfo {
    pub id: String,
    pub image_url: Option<String>,
    pub file_name: Option<String>,
    pub file_size: Option<i32>,
    pub width: Option<i32>,
    pub height: Option<i32>,
}

/// A TestFlight beta tester. `invite_type` and `state` are the raw ASC values
/// passed through verbatim; the core does no remapping.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BetaTesterInfo {
    pub id: String,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub email: Option<String>,
    pub invite_type: Option<String>,
    pub state: Option<String>,
}

/// What a TestFlight tester's feedback submission (crash or screenshot) says
/// about itself: who sent it, from which device, on which build.
///
/// Every attribute is optional: App Store Connect omits fields it does not
/// know, and a field that is missing or of an unexpected type decodes to
/// `None` instead of failing the whole list. Dates are raw ISO8601 strings
/// (the host owns date parsing); `connection_type`, `device_family` and the
/// platforms are the raw ASC enum values (`WIFI`, `IPHONE`, `IOS`, ...).
///
/// The tester's name and `tester_id` come from the submission's `tester`
/// relationship (the name only when it was included); `build_number` and
/// `build_uploaded_date` only when its `build` was included. `email` is the
/// submission's own `email`, falling back to the included tester's.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BetaFeedbackInfo {
    pub id: String,
    pub created_date: Option<String>,
    pub comment: Option<String>,
    pub email: Option<String>,
    pub tester_id: Option<String>,
    pub tester_first_name: Option<String>,
    pub tester_last_name: Option<String>,
    pub device_model: Option<String>,
    pub os_version: Option<String>,
    pub device_family: Option<String>,
    pub device_platform: Option<String>,
    pub app_platform: Option<String>,
    pub locale: Option<String>,
    pub time_zone: Option<String>,
    pub architecture: Option<String>,
    pub connection_type: Option<String>,
    pub paired_apple_watch: Option<String>,
    pub battery_percentage: Option<i32>,
    pub app_uptime_in_milliseconds: Option<i64>,
    pub disk_bytes_available: Option<i64>,
    pub disk_bytes_total: Option<i64>,
    pub screen_width_in_points: Option<i32>,
    pub screen_height_in_points: Option<i32>,
    pub build_bundle_id: Option<String>,
    /// The id of the build the feedback was sent from (the `build`
    /// relationship's linkage).
    pub build_id: Option<String>,
    /// The included build's `version` (its build number, e.g. `"42"`).
    pub build_number: Option<String>,
    /// The included build's `uploadedDate` (raw ISO8601).
    pub build_uploaded_date: Option<String>,
}

/// One screenshot attached to a TestFlight screenshot feedback. `url` is a
/// pre-signed, expiring link: load it before `expiration_date` and refetch the
/// feedback for a fresh one afterwards. It needs no credential, so never send
/// account cookies or tokens with it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BetaFeedbackScreenshotInfo {
    pub url: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    /// Raw ISO8601.
    pub expiration_date: Option<String>,
}

/// A TestFlight screenshot feedback: the shared [`BetaFeedbackInfo`] plus its
/// screenshots, in the order App Store Connect lists them.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BetaScreenshotFeedbackInfo {
    pub feedback: BetaFeedbackInfo,
    pub screenshots: Vec<BetaFeedbackScreenshotInfo>,
}

/// A team member of the connected App Store Connect account: the lightweight
/// projection of a `users` resource carrying only `first_name`/`last_name`, the
/// `username` (App Store Connect stores the member's login email here), and the
/// raw ASC `roles` strings (e.g. `"ADMIN"`, `"DEVELOPER"`, `"APP_MANAGER"`),
/// passed through verbatim without remapping. `first_name`/`last_name`/
/// `username` are optional; `roles` is empty when absent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct TeamMemberInfo {
    pub id: String,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub username: Option<String>,
    pub roles: Vec<String>,
}

/// A user of the connected App Store Connect account, unifying two ASC
/// resources: active members (`users`) and outstanding invitations
/// (`userInvitations`). `is_pending` discriminates the source — `false` for an
/// active member, `true` for a pending invitation. For active members `email`
/// is taken from the `username` attribute (App Store Connect stores the login
/// email there) and `expiration_date` is always `None`; for pending invitations
/// `email` is the invitation's own `email` and `expiration_date` is the raw
/// ISO8601 expiry (host owns parsing). `roles` carries the raw ASC role strings
/// verbatim; `all_apps_visible` and `provisioning_allowed` default to `false`
/// when the attribute is absent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct UserInfo {
    pub id: String,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub email: Option<String>,
    pub roles: Vec<String>,
    pub all_apps_visible: bool,
    pub provisioning_allowed: bool,
    pub is_pending: bool,
    pub expiration_date: Option<String>,
}

/// An analytics report request: the container an app opens to start receiving a
/// family of analytics reports. `access_type` is the raw ASC value (`ONGOING` /
/// `ONE_TIME_SNAPSHOT`) passed through verbatim; `stopped_due_to_inactivity` is
/// `true` when Apple stopped an `ONGOING` request because the reports went
/// unread.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsReportRequest {
    pub id: String,
    pub access_type: String,
    pub stopped_due_to_inactivity: bool,
}

/// A single analytics report available under a report request. `category` is the
/// raw ASC `category` value (e.g. `APP_USAGE`, `APP_STORE_ENGAGEMENT`) passed
/// through verbatim; `name` is the report's display name.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsReport {
    pub id: String,
    pub name: String,
    pub category: String,
}

/// A generated instance of a report at a given granularity. `granularity` is the
/// raw ASC value (`DAILY` / `WEEKLY` / `MONTHLY`); `processing_date` is the raw
/// ISO8601 date the instance covers (host owns parsing), `None` when absent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsReportInstance {
    pub id: String,
    pub granularity: String,
    pub processing_date: Option<String>,
}

/// A downloadable segment of a report instance. `url` is a pre-signed download
/// URL (no bearer auth), `checksum` is Apple's advertised checksum, and
/// `size_in_bytes` is the compressed size when advertised. Optional fields are
/// `None` when the corresponding attribute is absent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsReportSegment {
    pub id: String,
    pub url: String,
    pub checksum: Option<String>,
    pub size_in_bytes: Option<i64>,
}

/// One page of analytics report requests plus an opaque token to fetch the next
/// page. `next_token` is `None` on the last page; otherwise pass it back verbatim
/// as the next call's `page_token` (it is the JSON:API `links.next` URL). Mirrors
/// [`CustomerReviewsPage`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsReportRequestsPage {
    pub requests: Vec<AnalyticsReportRequest>,
    pub next_token: Option<String>,
}

/// One page of analytics reports plus an opaque `next_token` (see
/// [`AnalyticsReportRequestsPage`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsReportsPage {
    pub reports: Vec<AnalyticsReport>,
    pub next_token: Option<String>,
}

/// One page of analytics report instances plus an opaque `next_token` (see
/// [`AnalyticsReportRequestsPage`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsReportInstancesPage {
    pub instances: Vec<AnalyticsReportInstance>,
    pub next_token: Option<String>,
}

/// One page of analytics report segments plus an opaque `next_token` (see
/// [`AnalyticsReportRequestsPage`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsReportSegmentsPage {
    pub segments: Vec<AnalyticsReportSegment>,
    pub next_token: Option<String>,
}

/// The parsed contents of a downloaded analytics segment: a generic tab-delimited
/// table of `headers` plus `rows`. The core does no typed per-report parsing —
/// the host interprets the columns. `row_count` is the number of data rows (it
/// equals `rows.len()`, surfaced as a convenience for bindings). This record
/// never crosses the wire to App Store Connect; the serde derives are kept only
/// for consistency with the other analytics DTOs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsReportData {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub row_count: u32,
}

/// An app's store contact details and default language, as Google Play keeps
/// them (`edits.details`). `app_id` is the id the call was made with (for Google
/// Play, the package name); every other field is `None` when the store has no
/// value for it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AppDetailsInfo {
    pub app_id: String,
    /// BCP-47 language code of the default store listing (e.g. `en-US`).
    pub default_language: Option<String>,
    pub contact_email: Option<String>,
    pub contact_phone: Option<String>,
    pub contact_website: Option<String>,
}

/// One localized store listing of an app (Google Play `edits.listings`).
/// `language` is the BCP-47 code that keys the listing (e.g. `de-AT`); `video`
/// is the promotional YouTube URL. Text fields are `None` when the listing has
/// no value for them.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct StoreListingInfo {
    pub language: String,
    pub title: Option<String>,
    pub short_description: Option<String>,
    pub full_description: Option<String>,
    pub video: Option<String>,
}

/// A release track of an app (Google Play `edits.tracks`) with its releases.
/// `track` is the raw track name (`production`, `beta`, `alpha`, `internal`, a
/// custom closed-testing track, or a form-factor track such as
/// `wear:production`). `releases` is empty for a track with no release.
///
/// Only `PartialEq` (not `Eq`): [`TrackReleaseInfo::user_fraction`] is a float.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct TrackInfo {
    pub track: String,
    pub releases: Vec<TrackReleaseInfo>,
}

/// One release on a [`TrackInfo`], with the raw Google Play values passed
/// through:
///
/// - `status`: `draft`, `inProgress` (staged rollout), `halted`, `completed`
///   (or `statusUnspecified`); `None` when absent.
/// - `version_codes`: the release's version codes as decimal strings (Play's
///   int64 values; parse them with a 64-bit integer type).
/// - `user_fraction`: the staged-rollout fraction in `(0, 1)`, set only while a
///   rollout is `inProgress` or `halted`.
/// - `release_notes`: the localized "What's new" texts.
/// - `in_app_update_priority`: `0` to `5`, `None` when unset.
/// - `country_targeting`: the countries the release is restricted to; `None`
///   when it is not restricted (Google only allows it on `inProgress`
///   production releases).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct TrackReleaseInfo {
    pub name: Option<String>,
    pub status: Option<String>,
    pub version_codes: Vec<String>,
    pub user_fraction: Option<f64>,
    pub release_notes: Vec<LocalizedTextInfo>,
    pub in_app_update_priority: Option<i32>,
    /// `#[serde(default)]` so JSON written before the field existed decodes.
    #[serde(default)]
    pub country_targeting: Option<CountryTargetingInfo>,
}

/// The countries a Google Play release is restricted to (`CountryTargeting`).
/// `countries` are two-letter CLDR region codes (e.g. `BR`), in Google's order;
/// `include_rest_of_world` also serves every country not listed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct CountryTargetingInfo {
    pub countries: Vec<String>,
    pub include_rest_of_world: bool,
}

/// A text in one language, e.g. a release note. `language` is a BCP-47 code.
/// Google omits empty strings from its JSON, so an absent value is `""`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct LocalizedTextInfo {
    pub language: String,
    pub text: String,
}

/// The summary of one release on a track, as Google Play's edit-free
/// `tracks.releases.list` returns it. Carries the review / lifecycle state that
/// [`TrackReleaseInfo`] lacks (and none of its rollout details).
///
/// - `track`: the track name the release is on.
/// - `name`: the release name; `None` when Google has none.
/// - `lifecycle_state`: Google's raw `releaseLifecycleState`, passed through
///   verbatim so a state added later still reaches the host:
///   `RELEASE_LIFECYCLE_STATE_DRAFT`, `…_NOT_SENT_FOR_REVIEW`, `…_IN_REVIEW`,
///   `…_APPROVED_NOT_PUBLISHED`, `…_NOT_APPROVED`, `…_PUBLISHED` (or
///   `…_UNSPECIFIED`); `None` when absent.
/// - `version_codes`: the version codes of the release's active artifacts, as
///   decimal strings (the same encoding as [`TrackReleaseInfo::version_codes`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseSummaryInfo {
    pub track: String,
    pub name: Option<String>,
    pub lifecycle_state: Option<String>,
    pub version_codes: Vec<String>,
}

/// An Android App Bundle uploaded to a Google Play app (`edits.bundles`), i.e.
/// one that can go into a release.
///
/// - `version_code`: the bundle's version code as a decimal string (the same
///   encoding as [`TrackReleaseInfo::version_codes`]).
/// - `sha256`: Google's hex SHA-256 of the uploaded file; `None` when absent.
///
/// The API has no upload date and no version name for a bundle.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BundleInfo {
    pub version_code: String,
    pub sha256: Option<String>,
}

/// One change to a release on a Google Play track, applied by
/// `Tracks::apply_release_change` inside a single edit (read the track fresh,
/// apply, update, validate, commit).
///
/// The target release is identified by its `version_codes` (decimal strings,
/// compared as a set of 64-bit integers, so order and leading zeros do not
/// matter), never by name or position: names are optional and editable, and
/// positions change when Google drops obsolete releases. A target that is not
/// on the track any more is `StackError::ReleaseNotFound`.
///
/// Which status transitions are allowed is Google's call (`edits.validate`):
/// the core only rejects values Google documents as invalid (a rollout
/// fraction outside `(0, 1)`, an in-app update priority outside `0..=5`, a
/// version code that is not an integer) before opening the edit.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum ReleaseChange {
    /// Staged rollout to `user_fraction` (`0 < f < 1`): status `inProgress`.
    /// Starts a rollout from a draft, changes the fraction of a running one,
    /// or restarts a halted one at a new fraction.
    SetRollout {
        version_codes: Vec<String>,
        user_fraction: f64,
    },
    /// Stops serving the release to new users: status `halted` (the fraction
    /// is kept, so a resume picks up where it stopped).
    Halt { version_codes: Vec<String> },
    /// Resumes a halted release: `inProgress` when it has a rollout fraction,
    /// `completed` when it has none.
    Resume { version_codes: Vec<String> },
    /// Releases to everyone: status `completed`, no fraction. Every other
    /// `completed` release on the track is dropped, as it is superseded.
    Complete { version_codes: Vec<String> },
    /// Changes the release's name, notes, priority or country targeting; the
    /// status and rollout are left alone.
    UpdateMetadata {
        version_codes: Vec<String>,
        update: ReleaseMetadataUpdate,
    },
    /// Adds a new release to the track (see [`NewRelease`] for what it
    /// replaces).
    CreateRelease { release: NewRelease },
    /// Copies the release with `version_codes` from `from_track` to the target
    /// track as a new release with `status`, read in the same edit. Its name,
    /// release notes and in-app update priority are kept unless overridden;
    /// country targeting is never copied (it is per track), only set through
    /// `country_targeting`. Replaces releases on the target track like
    /// [`ReleaseChange::CreateRelease`].
    Promote {
        from_track: String,
        version_codes: Vec<String>,
        status: NewReleaseStatus,
        name: Option<String>,
        release_notes: Option<Vec<LocalizedTextInfo>>,
        in_app_update_priority: Option<i32>,
        country_targeting: Option<CountryTargetingInfo>,
    },
}

/// The fields [`ReleaseChange::UpdateMetadata`] changes. `None` leaves a field
/// as it is.
///
/// - `name`: a blank name removes it (Google then derives one).
/// - `release_notes`: replaces every language; an empty list removes them all.
/// - `in_app_update_priority`: `0..=5`. Google refuses to change it once the
///   release is rolled out.
/// - `country_targeting`: replaces the targeting. It cannot be removed through
///   this record (Google only allows it on `inProgress` production releases).
#[derive(Debug, Clone, PartialEq, Eq, Default, uniffi::Record)]
pub struct ReleaseMetadataUpdate {
    pub name: Option<String>,
    pub release_notes: Option<Vec<LocalizedTextInfo>>,
    pub in_app_update_priority: Option<i32>,
    pub country_targeting: Option<CountryTargetingInfo>,
}

/// A release [`ReleaseChange::CreateRelease`] adds to a track.
///
/// What it replaces on the track depends on `status`, following the Play
/// Console's one-pending-release model:
/// - `Draft`: replaces any other draft; a running rollout and the completed
///   release keep serving.
/// - `InProgress`: replaces drafts and any running or halted rollout; the
///   completed release keeps serving the rest of the users.
/// - `Completed`: replaces every release on the track.
///
/// `name: None` lets Google derive a name; `release_notes` may be empty.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct NewRelease {
    pub version_codes: Vec<String>,
    pub name: Option<String>,
    pub release_notes: Vec<LocalizedTextInfo>,
    pub status: NewReleaseStatus,
    pub in_app_update_priority: Option<i32>,
    pub country_targeting: Option<CountryTargetingInfo>,
}

/// The status a new release starts in.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum NewReleaseStatus {
    /// Not served to anyone (`draft`).
    Draft,
    /// A staged rollout to `user_fraction` of the users (`inProgress`,
    /// `0 < f < 1`).
    InProgress { user_fraction: f64 },
    /// Served to everyone (`completed`).
    Completed,
}

/// How `Tracks::apply_release_change` commits its edit (`edits.commit`).
///
/// - `send_for_review`: `false` sets `changesNotSentForReview=true`, so the
///   changes wait in the Play Console until someone sends them for review
///   there. Google rejects the commit with an explanatory message when the
///   flag does not match the app's state.
/// - `changes_in_review_behavior`: what to do when other changes are in
///   review; `None` leaves it to Google (which cancels the review and submits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct CommitOptions {
    pub send_for_review: bool,
    pub changes_in_review_behavior: Option<ChangesInReviewBehavior>,
}

/// `changesInReviewBehavior` of `edits.commit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ChangesInReviewBehavior {
    /// Cancel the review in progress, then submit everything
    /// (`CANCEL_IN_REVIEW_AND_SUBMIT`).
    CancelInReviewAndSubmit,
    /// Fail the commit if changes are in review (`ERROR_IF_IN_REVIEW`); the
    /// edit is then deleted like after any other failure.
    ErrorIfInReview,
}

/// A user of a Google Play developer account (`developers.users`), with the
/// raw Google values passed through:
///
/// - `email`: the user's (or service account's) e-mail; it identifies the user
///   in every other call.
/// - `name`: Google's resource name, `developers/{developer}/users/{email}`.
/// - `access_state`: `INVITED`, `INVITATION_EXPIRED`, `ACCESS_GRANTED`,
///   `ACCESS_EXPIRED` (or `ACCESS_STATE_UNSPECIFIED`); `None` when absent. A
///   state Google adds later passes through unchanged.
/// - `expiration_time`: when the access expires, as Google's RFC 3339 text
///   (e.g. `2027-01-01T00:00:00Z`); `None` when it never does.
/// - `developer_account_permissions`: account-wide permissions such as
///   `CAN_MANAGE_PERMISSIONS_GLOBAL` (Admin), as raw strings.
/// - `grants`: per-app access.
/// - `partial`: `true` when the caller cannot see (and so cannot manage) every
///   permission of this user, e.g. the account owner.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct PlayUserInfo {
    pub email: String,
    pub name: Option<String>,
    pub access_state: Option<String>,
    pub expiration_time: Option<String>,
    pub developer_account_permissions: Vec<String>,
    pub grants: Vec<PlayGrantInfo>,
    pub partial: bool,
}

/// One app a Google Play user has access to (`developers.users.grants`).
/// `package_name` is the app's package name (for a draft app without one,
/// Google's app ID from the grant's resource name); `app_level_permissions`
/// are raw strings such as `CAN_REPLY_TO_REVIEWS`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct PlayGrantInfo {
    pub package_name: String,
    pub app_level_permissions: Vec<String>,
}
