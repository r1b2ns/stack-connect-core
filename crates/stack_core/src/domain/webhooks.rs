//! App Store Connect webhooks: the records the [`crate::Webhooks`] capability
//! reads and writes, and the event types a webhook subscribes to.
//!
//! Dates are raw ISO8601 strings, as App Store Connect sends them (delivery
//! dates are Pacific time with an offset); the host owns date parsing. A
//! webhook's `secret` is write-only: App Store Connect never returns it, so it
//! appears only in [`WebhookCreate`] and [`WebhookUpdate`], whose `Debug`
//! output redacts it.

use std::fmt;

/// An event a webhook can subscribe to (App Store Connect's
/// `WebhookEventType`). The twelve documented values plus [`Self::Unknown`],
/// which carries any other raw value verbatim so a type Apple adds later
/// round-trips (read back, then written again) instead of being dropped.
///
/// Serializes as the raw App Store Connect string
/// (`APP_STORE_VERSION_APP_VERSION_STATE_UPDATED`, ...). Convert with
/// [`webhook_event_type_raw`] / [`webhook_event_type_from_raw`].
///
/// Append only (both bindings encode variants by position).
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, uniffi::Enum)]
#[serde(into = "String", from = "String")]
pub enum WebhookEventType {
    /// `APP_STORE_VERSION_APP_VERSION_STATE_UPDATED`: an app version changed
    /// status.
    AppStoreVersionAppVersionStateUpdated,
    /// `BUILD_UPLOAD_STATE_UPDATED`: a build upload changed state (resource:
    /// `buildUploads`, see [`crate::Webhooks::fetch_build_upload`]).
    BuildUploadStateUpdated,
    /// `BUILD_BETA_DETAIL_EXTERNAL_BUILD_STATE_UPDATED`: a build's external
    /// TestFlight state changed.
    BuildBetaDetailExternalBuildStateUpdated,
    /// `BETA_FEEDBACK_SCREENSHOT_SUBMISSION_CREATED`.
    BetaFeedbackScreenshotSubmissionCreated,
    /// `BETA_FEEDBACK_CRASH_SUBMISSION_CREATED`.
    BetaFeedbackCrashSubmissionCreated,
    /// `BACKGROUND_ASSET_VERSION_STATE_UPDATED`.
    BackgroundAssetVersionStateUpdated,
    /// `BACKGROUND_ASSET_VERSION_INTERNAL_BETA_RELEASE_CREATED`.
    BackgroundAssetVersionInternalBetaReleaseCreated,
    /// `BACKGROUND_ASSET_VERSION_EXTERNAL_BETA_RELEASE_STATE_UPDATED`.
    BackgroundAssetVersionExternalBetaReleaseStateUpdated,
    /// `BACKGROUND_ASSET_VERSION_APP_STORE_RELEASE_STATE_UPDATED`.
    BackgroundAssetVersionAppStoreReleaseStateUpdated,
    /// `ALTERNATIVE_DISTRIBUTION_PACKAGE_VERSION_CREATED` (marketplace apps).
    AlternativeDistributionPackageVersionCreated,
    /// `ALTERNATIVE_DISTRIBUTION_PACKAGE_AVAILABLE_UPDATED` (marketplace apps).
    AlternativeDistributionPackageAvailableUpdated,
    /// `ALTERNATIVE_DISTRIBUTION_TERRITORY_AVAILABILITY_UPDATED` (marketplace
    /// apps).
    AlternativeDistributionTerritoryAvailabilityUpdated,
    /// A raw event type the core does not know, kept verbatim.
    Unknown { raw: String },
}

/// Every known event type with its raw App Store Connect string: the single
/// table both conversions read, so they cannot drift apart.
const KNOWN_EVENT_TYPES: [(WebhookEventType, &str); 12] = [
    (
        WebhookEventType::AppStoreVersionAppVersionStateUpdated,
        "APP_STORE_VERSION_APP_VERSION_STATE_UPDATED",
    ),
    (
        WebhookEventType::BuildUploadStateUpdated,
        "BUILD_UPLOAD_STATE_UPDATED",
    ),
    (
        WebhookEventType::BuildBetaDetailExternalBuildStateUpdated,
        "BUILD_BETA_DETAIL_EXTERNAL_BUILD_STATE_UPDATED",
    ),
    (
        WebhookEventType::BetaFeedbackScreenshotSubmissionCreated,
        "BETA_FEEDBACK_SCREENSHOT_SUBMISSION_CREATED",
    ),
    (
        WebhookEventType::BetaFeedbackCrashSubmissionCreated,
        "BETA_FEEDBACK_CRASH_SUBMISSION_CREATED",
    ),
    (
        WebhookEventType::BackgroundAssetVersionStateUpdated,
        "BACKGROUND_ASSET_VERSION_STATE_UPDATED",
    ),
    (
        WebhookEventType::BackgroundAssetVersionInternalBetaReleaseCreated,
        "BACKGROUND_ASSET_VERSION_INTERNAL_BETA_RELEASE_CREATED",
    ),
    (
        WebhookEventType::BackgroundAssetVersionExternalBetaReleaseStateUpdated,
        "BACKGROUND_ASSET_VERSION_EXTERNAL_BETA_RELEASE_STATE_UPDATED",
    ),
    (
        WebhookEventType::BackgroundAssetVersionAppStoreReleaseStateUpdated,
        "BACKGROUND_ASSET_VERSION_APP_STORE_RELEASE_STATE_UPDATED",
    ),
    (
        WebhookEventType::AlternativeDistributionPackageVersionCreated,
        "ALTERNATIVE_DISTRIBUTION_PACKAGE_VERSION_CREATED",
    ),
    (
        WebhookEventType::AlternativeDistributionPackageAvailableUpdated,
        "ALTERNATIVE_DISTRIBUTION_PACKAGE_AVAILABLE_UPDATED",
    ),
    (
        WebhookEventType::AlternativeDistributionTerritoryAvailabilityUpdated,
        "ALTERNATIVE_DISTRIBUTION_TERRITORY_AVAILABILITY_UPDATED",
    ),
];

impl WebhookEventType {
    /// The raw App Store Connect string of this event type.
    pub fn as_raw(&self) -> &str {
        if let Self::Unknown { raw } = self {
            return raw;
        }
        KNOWN_EVENT_TYPES
            .iter()
            .find(|(known, _)| known == self)
            .map_or("", |(_, raw)| raw)
    }

    /// The event type of a raw App Store Connect string; [`Self::Unknown`]
    /// (verbatim) for any value that is not one of the twelve documented ones.
    pub fn from_raw(raw: &str) -> Self {
        KNOWN_EVENT_TYPES
            .iter()
            .find(|(_, known)| *known == raw)
            .map_or_else(
                || Self::Unknown {
                    raw: raw.to_string(),
                },
                |(event, _)| event.clone(),
            )
    }
}

impl fmt::Display for WebhookEventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_raw())
    }
}

impl From<WebhookEventType> for String {
    fn from(event: WebhookEventType) -> Self {
        match event {
            WebhookEventType::Unknown { raw } => raw,
            known => known.as_raw().to_string(),
        }
    }
}

impl From<String> for WebhookEventType {
    fn from(raw: String) -> Self {
        Self::from_raw(&raw)
    }
}

/// The raw App Store Connect string of `event_type`
/// (`APP_STORE_VERSION_APP_VERSION_STATE_UPDATED`, ...; the raw value of
/// [`WebhookEventType::Unknown`]). Offline.
#[uniffi::export]
pub fn webhook_event_type_raw(event_type: WebhookEventType) -> String {
    event_type.into()
}

/// The [`WebhookEventType`] of a raw App Store Connect string, e.g. the
/// `eventType` a relay forwards; [`WebhookEventType::Unknown`] for any other
/// value. Offline.
#[uniffi::export]
pub fn webhook_event_type_from_raw(raw: String) -> WebhookEventType {
    raw.into()
}

/// A webhook of an app, as App Store Connect reports it. The `secret` is never
/// returned by App Store Connect, so it is not here.
///
/// `app_id` comes from the webhook's `app` relationship when present, else
/// from the request that produced the record (the app whose webhooks were
/// listed, the app a webhook was created for); `None` only when neither says.
/// Attributes App Store Connect omits are `None` (`event_types` empty).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct WebhookInfo {
    pub id: String,
    pub app_id: Option<String>,
    pub name: Option<String>,
    pub url: Option<String>,
    pub enabled: Option<bool>,
    pub event_types: Vec<WebhookEventType>,
}

/// What a new webhook is created with (`POST /v1/webhooks`). App Store
/// Connect requires an HTTPS `url` without user or password (else
/// [`crate::WebhookErrorReason::InvalidAttribute`]) and allows 10 webhooks
/// per app ([`crate::WebhookErrorReason::TooManyWebhooks`]).
///
/// `Debug` redacts `secret`.
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct WebhookCreate {
    pub app_id: String,
    pub name: String,
    pub url: String,
    /// The HMAC-SHA256 key App Store Connect signs every delivery with
    /// (`x-apple-signature`). Write-only.
    pub secret: String,
    pub event_types: Vec<WebhookEventType>,
    pub enabled: bool,
}

impl fmt::Debug for WebhookCreate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookCreate")
            .field("app_id", &self.app_id)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("secret", &"[redacted]")
            .field("event_types", &self.event_types)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// A partial change of a webhook (`PATCH /v1/webhooks/{id}`): only the fields
/// that are `Some` are sent. An `event_types` of `Some` replaces the whole
/// subscription list.
///
/// `Debug` redacts `secret`.
#[derive(Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct WebhookUpdate {
    pub name: Option<String>,
    pub url: Option<String>,
    /// A new signing secret (rotation). Write-only.
    pub secret: Option<String>,
    pub event_types: Option<Vec<WebhookEventType>>,
    pub enabled: Option<bool>,
}

impl WebhookUpdate {
    /// Whether the update changes nothing.
    pub(crate) fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.url.is_none()
            && self.secret.is_none()
            && self.event_types.is_none()
            && self.enabled.is_none()
    }
}

impl fmt::Debug for WebhookUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookUpdate")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("secret", &self.secret.as_ref().map(|_| "[redacted]"))
            .field("event_types", &self.event_types)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// The outcome of one webhook delivery (`deliveryState`). Append only.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, uniffi::Enum)]
#[serde(into = "String", from = "String")]
pub enum WebhookDeliveryState {
    Succeeded,
    Failed,
    /// App Store Connect is still waiting for the endpoint's answer.
    Pending,
    /// A raw state the core does not know, kept verbatim.
    Unknown {
        raw: String,
    },
}

impl From<WebhookDeliveryState> for String {
    fn from(state: WebhookDeliveryState) -> Self {
        match state {
            WebhookDeliveryState::Succeeded => "SUCCEEDED".into(),
            WebhookDeliveryState::Failed => "FAILED".into(),
            WebhookDeliveryState::Pending => "PENDING".into(),
            WebhookDeliveryState::Unknown { raw } => raw,
        }
    }
}

impl From<String> for WebhookDeliveryState {
    fn from(raw: String) -> Self {
        match raw.as_str() {
            "SUCCEEDED" => Self::Succeeded,
            "FAILED" => Self::Failed,
            "PENDING" => Self::Pending,
            _ => Self::Unknown { raw },
        }
    }
}

/// One delivery of a webhook (`webhookDeliveries`): what App Store Connect
/// sent and what the endpoint answered. Dates are raw ISO8601 in Pacific time
/// with an offset. The record carries no event id (resending reuses the
/// original event's id, see [`crate::Webhooks::redeliver_webhook_delivery`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct WebhookDeliveryInfo {
    pub id: String,
    pub created_date: Option<String>,
    pub sent_date: Option<String>,
    pub delivery_state: Option<WebhookDeliveryState>,
    pub error_message: Option<String>,
    /// Whether this delivery is a resend of an earlier one.
    pub redelivery: Option<bool>,
    /// The URL the delivery was sent to (`request.url`).
    pub request_url: Option<String>,
    /// The endpoint's HTTP status (`response.httpStatusCode`).
    pub response_status_code: Option<i32>,
    /// The endpoint's answer body (`response.body`).
    pub response_body: Option<String>,
}

/// A build upload (`buildUploads`), the resource of a
/// `BUILD_UPLOAD_STATE_UPDATED` event, reduced to what an alert shows.
/// `state` is the raw `BuildUploadState` (`AWAITING_UPLOAD`, `PROCESSING`,
/// `FAILED`, `COMPLETE`, ...).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct BuildUploadInfo {
    pub id: String,
    /// `cfBundleShortVersionString` (e.g. `"2.6.1"`).
    pub version_string: Option<String>,
    /// `cfBundleVersion` (e.g. `"1796857730"`).
    pub build_number: Option<String>,
    pub state: Option<String>,
    /// Raw `platform` (`IOS`, `MAC_OS`, ...).
    pub platform: Option<String>,
    pub created_date: Option<String>,
    pub uploaded_date: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_known_event_type_round_trips_through_its_raw_string() {
        for (event, raw) in KNOWN_EVENT_TYPES {
            assert_eq!(event.as_raw(), raw);
            assert_eq!(WebhookEventType::from_raw(raw), event);
            assert_eq!(webhook_event_type_raw(event.clone()), raw);
            assert_eq!(webhook_event_type_from_raw(raw.to_string()), event);
        }
    }

    #[test]
    fn the_known_table_has_twelve_distinct_raw_strings() {
        let mut raws: Vec<_> = KNOWN_EVENT_TYPES.iter().map(|(_, raw)| *raw).collect();
        raws.sort_unstable();
        raws.dedup();
        assert_eq!(raws.len(), 12);
    }

    #[test]
    fn an_unknown_raw_event_type_is_kept_verbatim() {
        let event = WebhookEventType::from_raw("SOMETHING_NEW_HAPPENED");
        assert_eq!(
            event,
            WebhookEventType::Unknown {
                raw: "SOMETHING_NEW_HAPPENED".into()
            }
        );
        assert_eq!(String::from(event), "SOMETHING_NEW_HAPPENED");
        // Case matters: App Store Connect's values are upper snake case.
        assert!(matches!(
            WebhookEventType::from_raw("build_upload_state_updated"),
            WebhookEventType::Unknown { .. }
        ));
    }

    #[test]
    fn event_types_serialize_as_raw_strings() {
        let json = serde_json::to_string(&vec![
            WebhookEventType::BuildUploadStateUpdated,
            WebhookEventType::Unknown { raw: "X".into() },
        ])
        .unwrap();
        assert_eq!(json, r#"["BUILD_UPLOAD_STATE_UPDATED","X"]"#);
        let back: Vec<WebhookEventType> = serde_json::from_str(&json).unwrap();
        assert_eq!(back[0], WebhookEventType::BuildUploadStateUpdated);
    }

    #[test]
    fn delivery_states_map_both_ways() {
        for (state, raw) in [
            (WebhookDeliveryState::Succeeded, "SUCCEEDED"),
            (WebhookDeliveryState::Failed, "FAILED"),
            (WebhookDeliveryState::Pending, "PENDING"),
        ] {
            assert_eq!(WebhookDeliveryState::from(raw.to_string()), state);
            assert_eq!(String::from(state), raw);
        }
        assert_eq!(
            WebhookDeliveryState::from("RETRYING".to_string()),
            WebhookDeliveryState::Unknown {
                raw: "RETRYING".into()
            }
        );
    }

    #[test]
    fn debug_output_never_shows_the_secret() {
        let create = WebhookCreate {
            app_id: "app".into(),
            name: "StackConnect".into(),
            url: "https://relay.example.com/asc/h".into(),
            secret: "s3cr3t-value".into(),
            event_types: vec![WebhookEventType::BuildUploadStateUpdated],
            enabled: true,
        };
        let update = WebhookUpdate {
            secret: Some("s3cr3t-value".into()),
            ..WebhookUpdate::default()
        };
        for text in [format!("{create:?}"), format!("{update:?}")] {
            assert!(!text.contains("s3cr3t-value"), "{text}");
            assert!(text.contains("[redacted]"), "{text}");
        }
    }

    #[test]
    fn an_update_without_fields_is_empty() {
        assert!(WebhookUpdate::default().is_empty());
        assert!(!WebhookUpdate {
            enabled: Some(false),
            ..WebhookUpdate::default()
        }
        .is_empty());
    }
}
