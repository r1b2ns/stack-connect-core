//! TestFlight tester feedback (App Store Connect "Beta Feedback"): the wire
//! shapes of `betaFeedbackScreenshotSubmissions`, `betaFeedbackCrashSubmissions`
//! and `betaCrashLogs`, and their mapping into the domain records. Pure
//! decoding, no I/O: the requests live in [`super::client::AppStoreClient`].
//!
//! Decoding is lenient on purpose. Every attribute is optional and a field of
//! an unexpected type decodes to `None`; a `data` entry that is not a resource
//! (no `id`) is skipped. Apple adds and renames feedback fields over time, and
//! one odd submission must never hide the rest of the list. Only a body that is
//! not a JSON:API document at all is a [`StackError::Decode`].

use std::collections::HashMap;

use serde::de::{DeserializeOwned, Deserializer};
use serde::Deserialize;

use crate::domain::{BetaFeedbackInfo, BetaFeedbackScreenshotInfo, BetaScreenshotFeedbackInfo};
use crate::error::StackError;

/// The most resources App Store Connect returns in one page of these lists.
pub(super) const MAX_PAGE_SIZE: u32 = 200;

/// The two feedback lists of an app, by their JSON:API resource type (which is
/// also their path segment under `/v1/apps/{id}/` and `/v1/`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FeedbackKind {
    Screenshot,
    Crash,
}

impl FeedbackKind {
    pub(super) fn resource_type(self) -> &'static str {
        match self {
            Self::Screenshot => "betaFeedbackScreenshotSubmissions",
            Self::Crash => "betaFeedbackCrashSubmissions",
        }
    }
}

/// The first page of `kind` for `app_id` on `base_url`: newest first, with the
/// build and the tester included. `page_size` is clamped to `1..=200`.
pub(super) fn first_page_url(
    base_url: &str,
    app_id: &str,
    kind: FeedbackKind,
    page_size: u32,
) -> String {
    let page_size = page_size.clamp(1, MAX_PAGE_SIZE);
    format!(
        "{base_url}/v1/apps/{app_id}/{}?include=build,tester&sort=-createdDate&limit={page_size}",
        kind.resource_type()
    )
}

/// Deserializes `T` when the value has the expected shape and `None` otherwise
/// (including `null` and type mismatches), so one odd field never fails the
/// resource. Used with `#[serde(default)]` so a missing field is `None` too.
fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// A JSON:API page as loosely as it can be read: resources stay raw values so
/// each is decoded (or skipped) on its own.
#[derive(Debug, Deserialize)]
struct RawPage {
    #[serde(default)]
    data: Vec<serde_json::Value>,
    #[serde(default)]
    included: Vec<serde_json::Value>,
    #[serde(default, deserialize_with = "lenient")]
    links: Option<PageLinks>,
}

#[derive(Debug, Deserialize)]
struct PageLinks {
    #[serde(default, deserialize_with = "lenient")]
    next: Option<String>,
}

/// A feedback submission (either kind; crash submissions simply have no
/// `screenshots`).
#[derive(Debug, Deserialize)]
struct SubmissionResource {
    id: String,
    #[serde(default, deserialize_with = "lenient")]
    attributes: Option<SubmissionAttributes>,
    #[serde(default, deserialize_with = "lenient")]
    relationships: Option<SubmissionRelationships>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubmissionAttributes {
    #[serde(default, deserialize_with = "lenient")]
    created_date: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    comment: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    email: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    device_model: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    os_version: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    locale: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    time_zone: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    architecture: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    connection_type: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    paired_apple_watch: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    app_uptime_in_milliseconds: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    disk_bytes_available: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    disk_bytes_total: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    battery_percentage: Option<i32>,
    #[serde(default, deserialize_with = "lenient")]
    screen_width_in_points: Option<i32>,
    #[serde(default, deserialize_with = "lenient")]
    screen_height_in_points: Option<i32>,
    #[serde(default, deserialize_with = "lenient")]
    app_platform: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    device_platform: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    device_family: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    build_bundle_id: Option<String>,
    /// Raw so each image is decoded (or skipped) on its own.
    #[serde(default, deserialize_with = "lenient")]
    screenshots: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScreenshotImage {
    url: String,
    #[serde(default, deserialize_with = "lenient")]
    width: Option<i32>,
    #[serde(default, deserialize_with = "lenient")]
    height: Option<i32>,
    #[serde(default, deserialize_with = "lenient")]
    expiration_date: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct SubmissionRelationships {
    #[serde(default, deserialize_with = "lenient")]
    build: Option<ToOne>,
    #[serde(default, deserialize_with = "lenient")]
    tester: Option<ToOne>,
}

#[derive(Debug, Deserialize)]
struct ToOne {
    #[serde(default, deserialize_with = "lenient")]
    data: Option<Linkage>,
}

#[derive(Debug, Deserialize)]
struct Linkage {
    id: String,
}

impl SubmissionRelationships {
    fn build_id(&self) -> Option<&str> {
        linkage_id(self.build.as_ref())
    }

    fn tester_id(&self) -> Option<&str> {
        linkage_id(self.tester.as_ref())
    }
}

fn linkage_id(relationship: Option<&ToOne>) -> Option<&str> {
    relationship?.data.as_ref().map(|data| data.id.as_str())
}

/// An included `builds` or `betaTesters` resource.
#[derive(Debug, Deserialize)]
struct IncludedResource {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    #[serde(default, deserialize_with = "lenient")]
    attributes: Option<IncludedAttributes>,
}

/// The attributes read from either included type (a build's `version` and
/// `uploadedDate`, a tester's names and email).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IncludedAttributes {
    #[serde(default, deserialize_with = "lenient")]
    version: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    uploaded_date: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    first_name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    last_name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    email: Option<String>,
}

/// The page's included builds and testers, by id.
#[derive(Debug, Default)]
struct IncludedIndex {
    builds: HashMap<String, IncludedAttributes>,
    testers: HashMap<String, IncludedAttributes>,
}

impl IncludedIndex {
    fn new(included: Vec<serde_json::Value>) -> Self {
        let mut index = Self::default();
        for resource in included
            .into_iter()
            .filter_map(|value| serde_json::from_value::<IncludedResource>(value).ok())
        {
            let attributes = resource.attributes.unwrap_or_default();
            match resource.kind.as_str() {
                "builds" => {
                    index.builds.insert(resource.id, attributes);
                }
                "betaTesters" => {
                    index.testers.insert(resource.id, attributes);
                }
                _ => {}
            }
        }
        index
    }
}

/// One decoded page: its submissions (in the server's order) and the absolute
/// URL of the next page, if any.
pub(super) struct FeedbackPage<T> {
    pub(super) items: Vec<T>,
    pub(super) next: Option<String>,
}

/// Decodes a page of screenshot feedback.
///
/// # Errors
/// [`StackError::Decode`] when `body` is not a JSON:API document.
pub(super) fn parse_screenshot_page(
    body: &str,
) -> Result<FeedbackPage<BetaScreenshotFeedbackInfo>, StackError> {
    parse_page(body, "beta feedback screenshots", |resource, index| {
        let screenshots = resource
            .attributes
            .as_ref()
            .and_then(|attributes| attributes.screenshots.as_ref())
            .map(|images| screenshots(images))
            .unwrap_or_default();
        BetaScreenshotFeedbackInfo {
            feedback: feedback_info(resource, index),
            screenshots,
        }
    })
}

/// Decodes a page of crash feedback.
///
/// # Errors
/// [`StackError::Decode`] when `body` is not a JSON:API document.
pub(super) fn parse_crash_page(body: &str) -> Result<FeedbackPage<BetaFeedbackInfo>, StackError> {
    parse_page(body, "beta feedback crashes", feedback_info)
}

fn parse_page<T>(
    body: &str,
    what: &str,
    map: impl Fn(&SubmissionResource, &IncludedIndex) -> T,
) -> Result<FeedbackPage<T>, StackError> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| StackError::decode(format!("{what} response: {e}")))?;
    // serde would also read a struct from a JSON array; a page is an object.
    if !value.is_object() {
        return Err(StackError::decode(format!(
            "{what} response: not a JSON:API document"
        )));
    }
    let page: RawPage = serde_json::from_value(value)
        .map_err(|e| StackError::decode(format!("{what} response: {e}")))?;
    let index = IncludedIndex::new(page.included);
    let items = page
        .data
        .into_iter()
        .filter_map(|value| serde_json::from_value::<SubmissionResource>(value).ok())
        .map(|resource| map(&resource, &index))
        .collect();
    let next = page
        .links
        .and_then(|links| links.next)
        .filter(|url| !url.is_empty());
    Ok(FeedbackPage { items, next })
}

fn screenshots(images: &[serde_json::Value]) -> Vec<BetaFeedbackScreenshotInfo> {
    images
        .iter()
        .filter_map(|value| serde_json::from_value::<ScreenshotImage>(value.clone()).ok())
        .filter(|image| !image.url.is_empty())
        .map(|image| BetaFeedbackScreenshotInfo {
            url: image.url,
            width: image.width,
            height: image.height,
            expiration_date: image.expiration_date,
        })
        .collect()
}

fn feedback_info(resource: &SubmissionResource, index: &IncludedIndex) -> BetaFeedbackInfo {
    let empty = SubmissionAttributes::default();
    let attributes = resource.attributes.as_ref().unwrap_or(&empty);
    let relationships = resource.relationships.as_ref();
    let build_id = relationships.and_then(SubmissionRelationships::build_id);
    let tester_id = relationships.and_then(SubmissionRelationships::tester_id);
    let build = build_id.and_then(|id| index.builds.get(id));
    let tester = tester_id.and_then(|id| index.testers.get(id));

    BetaFeedbackInfo {
        id: resource.id.clone(),
        created_date: attributes.created_date.clone(),
        comment: attributes.comment.clone(),
        email: attributes
            .email
            .clone()
            .or_else(|| tester.and_then(|t| t.email.clone())),
        tester_id: tester_id.map(str::to_string),
        tester_first_name: tester.and_then(|t| t.first_name.clone()),
        tester_last_name: tester.and_then(|t| t.last_name.clone()),
        device_model: attributes.device_model.clone(),
        os_version: attributes.os_version.clone(),
        device_family: attributes.device_family.clone(),
        device_platform: attributes.device_platform.clone(),
        app_platform: attributes.app_platform.clone(),
        locale: attributes.locale.clone(),
        time_zone: attributes.time_zone.clone(),
        architecture: attributes.architecture.clone(),
        connection_type: attributes.connection_type.clone(),
        paired_apple_watch: attributes.paired_apple_watch.clone(),
        battery_percentage: attributes.battery_percentage,
        app_uptime_in_milliseconds: attributes.app_uptime_in_milliseconds,
        disk_bytes_available: attributes.disk_bytes_available,
        disk_bytes_total: attributes.disk_bytes_total,
        screen_width_in_points: attributes.screen_width_in_points,
        screen_height_in_points: attributes.screen_height_in_points,
        build_bundle_id: attributes.build_bundle_id.clone(),
        build_id: build_id.map(str::to_string),
        build_number: build.and_then(|b| b.version.clone()),
        build_uploaded_date: build.and_then(|b| b.uploaded_date.clone()),
    }
}

/// The `betaCrashLogs` document of `GET /v1/betaFeedbackCrashSubmissions/{id}/crashLog`.
#[derive(Debug, Deserialize)]
struct CrashLogDocument {
    data: CrashLogResource,
}

#[derive(Debug, Deserialize)]
struct CrashLogResource {
    #[serde(default, deserialize_with = "lenient")]
    attributes: Option<CrashLogAttributes>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CrashLogAttributes {
    #[serde(default, deserialize_with = "lenient")]
    log_text: Option<String>,
}

/// The crash log text, or `None` when the log carries no (or empty) text.
///
/// # Errors
/// [`StackError::Decode`] when `body` is not a single-resource document.
pub(super) fn parse_crash_log(body: &str) -> Result<Option<String>, StackError> {
    let document: CrashLogDocument = serde_json::from_str(body)
        .map_err(|e| StackError::decode(format!("beta crash log response: {e}")))?;
    Ok(document
        .data
        .attributes
        .and_then(|attributes| attributes.log_text)
        .filter(|text| !text.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A realistic screenshot feedback page, shaped like App Store Connect's
    /// answer to `include=build,tester`.
    fn screenshot_page() -> serde_json::Value {
        json!({
            "data": [{
                "type": "betaFeedbackScreenshotSubmissions",
                "id": "ss-2",
                "attributes": {
                    "createdDate": "2026-12-08T14:03:11.000-08:00",
                    "comment": "The save button overlaps the keyboard",
                    "email": "tester@example.com",
                    "deviceModel": "iPhone16,2",
                    "osVersion": "18.2",
                    "locale": "en-US",
                    "timeZone": "America/Los_Angeles",
                    "architecture": "arm64e",
                    "connectionType": "WIFI",
                    "pairedAppleWatch": "Watch7,1",
                    "appUptimeInMilliseconds": 532_100,
                    "diskBytesAvailable": 51_234_567_890_i64,
                    "diskBytesTotal": 256_000_000_000_i64,
                    "batteryPercentage": 87,
                    "screenWidthInPoints": 430,
                    "screenHeightInPoints": 932,
                    "appPlatform": "IOS",
                    "devicePlatform": "IOS",
                    "deviceFamily": "IPHONE",
                    "buildBundleId": "com.example.app",
                    "screenshots": [
                        {
                            "url": "https://feedback.example.com/s1.jpg?sig=abc",
                            "width": 1290,
                            "height": 2796,
                            "expirationDate": "2026-12-09T15:00:00.000-08:00"
                        },
                        {
                            "url": "https://feedback.example.com/s2.jpg?sig=def",
                            "width": 1290,
                            "height": 2796,
                            "expirationDate": "2026-12-09T15:00:00.000-08:00"
                        }
                    ]
                },
                "relationships": {
                    "build": { "data": { "type": "builds", "id": "build-42" } },
                    "tester": { "data": { "type": "betaTesters", "id": "tester-1" } }
                }
            }],
            "included": [
                {
                    "type": "builds",
                    "id": "build-42",
                    "attributes": { "version": "42", "uploadedDate": "2026-12-01T10:00:00.000-08:00" }
                },
                {
                    "type": "betaTesters",
                    "id": "tester-1",
                    "attributes": { "firstName": "Ada", "lastName": "Lovelace", "email": "ada@example.com" }
                }
            ],
            "links": { "self": "https://api.appstoreconnect.apple.com/v1/apps/app-1/betaFeedbackScreenshotSubmissions" }
        })
    }

    #[test]
    fn first_page_url_asks_for_newest_first_with_build_and_tester() {
        assert_eq!(
            first_page_url("https://h", "app-1", FeedbackKind::Crash, 25),
            "https://h/v1/apps/app-1/betaFeedbackCrashSubmissions\
             ?include=build,tester&sort=-createdDate&limit=25"
        );
    }

    #[test]
    fn first_page_url_clamps_the_page_size_to_what_the_api_accepts() {
        assert!(first_page_url("h", "a", FeedbackKind::Screenshot, 500).ends_with("&limit=200"));
        assert!(first_page_url("h", "a", FeedbackKind::Screenshot, 200).ends_with("&limit=200"));
        assert!(first_page_url("h", "a", FeedbackKind::Screenshot, 0).ends_with("&limit=1"));
    }

    #[test]
    fn decodes_every_screenshot_field_and_the_included_build_and_tester() {
        let page = parse_screenshot_page(&screenshot_page().to_string()).unwrap();
        assert_eq!(page.next, None);
        assert_eq!(page.items.len(), 1);
        let item = &page.items[0];
        assert_eq!(
            item.feedback,
            BetaFeedbackInfo {
                id: "ss-2".into(),
                created_date: Some("2026-12-08T14:03:11.000-08:00".into()),
                comment: Some("The save button overlaps the keyboard".into()),
                email: Some("tester@example.com".into()),
                tester_id: Some("tester-1".into()),
                tester_first_name: Some("Ada".into()),
                tester_last_name: Some("Lovelace".into()),
                device_model: Some("iPhone16,2".into()),
                os_version: Some("18.2".into()),
                device_family: Some("IPHONE".into()),
                device_platform: Some("IOS".into()),
                app_platform: Some("IOS".into()),
                locale: Some("en-US".into()),
                time_zone: Some("America/Los_Angeles".into()),
                architecture: Some("arm64e".into()),
                connection_type: Some("WIFI".into()),
                paired_apple_watch: Some("Watch7,1".into()),
                battery_percentage: Some(87),
                app_uptime_in_milliseconds: Some(532_100),
                disk_bytes_available: Some(51_234_567_890),
                disk_bytes_total: Some(256_000_000_000),
                screen_width_in_points: Some(430),
                screen_height_in_points: Some(932),
                build_bundle_id: Some("com.example.app".into()),
                build_id: Some("build-42".into()),
                build_number: Some("42".into()),
                build_uploaded_date: Some("2026-12-01T10:00:00.000-08:00".into()),
            }
        );
        assert_eq!(
            item.screenshots,
            vec![
                BetaFeedbackScreenshotInfo {
                    url: "https://feedback.example.com/s1.jpg?sig=abc".into(),
                    width: Some(1290),
                    height: Some(2796),
                    expiration_date: Some("2026-12-09T15:00:00.000-08:00".into()),
                },
                BetaFeedbackScreenshotInfo {
                    url: "https://feedback.example.com/s2.jpg?sig=def".into(),
                    width: Some(1290),
                    height: Some(2796),
                    expiration_date: Some("2026-12-09T15:00:00.000-08:00".into()),
                },
            ]
        );
    }

    #[test]
    fn a_submission_with_only_an_id_decodes_with_every_field_empty() {
        let body = json!({ "data": [{ "type": "betaFeedbackCrashSubmissions", "id": "c-1" }] });
        let page = parse_crash_page(&body.to_string()).unwrap();
        assert_eq!(page.items.len(), 1);
        let item = &page.items[0];
        assert_eq!(item.id, "c-1");
        assert_eq!(item.created_date, None);
        assert_eq!(item.email, None);
        assert_eq!(item.tester_id, None);
        assert_eq!(item.build_id, None);
        assert_eq!(item.build_number, None);
        assert_eq!(item.battery_percentage, None);

        let page = parse_screenshot_page(&body.to_string()).unwrap();
        assert!(page.items[0].screenshots.is_empty());
    }

    #[test]
    fn fields_of_an_unexpected_type_become_none_without_failing_the_list() {
        let body = json!({
            "data": [
                {
                    "type": "betaFeedbackScreenshotSubmissions",
                    "id": "odd",
                    "attributes": {
                        "comment": 42,
                        "batteryPercentage": "eighty",
                        "diskBytesTotal": 1.5,
                        "createdDate": null,
                        "deviceModel": "iPad14,1",
                        "newFieldApple": { "nested": true },
                        "screenshots": [
                            { "width": 10 },
                            { "url": "", "width": 1 },
                            { "url": "https://img.example.com/ok.png", "width": "wide" }
                        ]
                    },
                    "relationships": { "build": { "links": {} }, "tester": "nope" }
                },
                { "type": "betaFeedbackScreenshotSubmissions" },
                "not a resource",
                { "type": "betaFeedbackScreenshotSubmissions", "id": "fine", "attributes": "nope" }
            ],
            "included": [{ "type": "builds" }, 7],
            "links": { "next": 3 }
        });
        let page = parse_screenshot_page(&body.to_string()).unwrap();
        assert_eq!(page.next, None);
        let ids: Vec<&str> = page.items.iter().map(|i| i.feedback.id.as_str()).collect();
        assert_eq!(ids, ["odd", "fine"]);
        let odd = &page.items[0];
        assert_eq!(odd.feedback.comment, None);
        assert_eq!(odd.feedback.battery_percentage, None);
        assert_eq!(odd.feedback.disk_bytes_total, None);
        assert_eq!(odd.feedback.device_model.as_deref(), Some("iPad14,1"));
        assert_eq!(odd.feedback.build_id, None);
        assert_eq!(odd.feedback.tester_id, None);
        assert_eq!(
            odd.screenshots,
            vec![BetaFeedbackScreenshotInfo {
                url: "https://img.example.com/ok.png".into(),
                width: None,
                height: None,
                expiration_date: None,
            }]
        );
    }

    #[test]
    fn relationships_without_included_resources_keep_the_ids_only() {
        let body = json!({
            "data": [{
                "type": "betaFeedbackCrashSubmissions",
                "id": "c-1",
                "relationships": {
                    "build": { "data": { "type": "builds", "id": "b-9" } },
                    "tester": { "data": { "type": "betaTesters", "id": "t-9" } },
                    "crashLog": { "links": { "related": "https://x/crashLog" } }
                }
            }]
        });
        let item = &parse_crash_page(&body.to_string()).unwrap().items[0];
        assert_eq!(item.build_id.as_deref(), Some("b-9"));
        assert_eq!(item.tester_id.as_deref(), Some("t-9"));
        assert_eq!(item.build_number, None);
        assert_eq!(item.tester_first_name, None);
        assert_eq!(item.email, None);
    }

    #[test]
    fn the_email_falls_back_to_the_included_tester() {
        let body = json!({
            "data": [{
                "type": "betaFeedbackCrashSubmissions",
                "id": "c-1",
                "attributes": { "comment": "crashed on launch" },
                "relationships": { "tester": { "data": { "type": "betaTesters", "id": "t-1" } } }
            }],
            "included": [{
                "type": "betaTesters", "id": "t-1",
                "attributes": { "email": "fallback@example.com", "firstName": "Grace" }
            }]
        });
        let item = &parse_crash_page(&body.to_string()).unwrap().items[0];
        assert_eq!(item.email.as_deref(), Some("fallback@example.com"));
        assert_eq!(item.tester_first_name.as_deref(), Some("Grace"));
        assert_eq!(item.tester_last_name, None);
    }

    #[test]
    fn included_resources_are_matched_by_type_and_id() {
        // A tester and a build sharing an id must not be confused.
        let body = json!({
            "data": [{
                "type": "betaFeedbackCrashSubmissions",
                "id": "c-1",
                "relationships": {
                    "build": { "data": { "type": "builds", "id": "same" } },
                    "tester": { "data": { "type": "betaTesters", "id": "same" } }
                }
            }],
            "included": [
                { "type": "betaTesters", "id": "same", "attributes": { "firstName": "Tess" } },
                { "type": "builds", "id": "same", "attributes": { "version": "7" } },
                { "type": "apps", "id": "same", "attributes": { "version": "app" } }
            ]
        });
        let item = &parse_crash_page(&body.to_string()).unwrap().items[0];
        assert_eq!(item.build_number.as_deref(), Some("7"));
        assert_eq!(item.tester_first_name.as_deref(), Some("Tess"));
    }

    #[test]
    fn keeps_the_server_order_and_the_next_link() {
        let body = json!({
            "data": [
                { "type": "betaFeedbackCrashSubmissions", "id": "new", "attributes": { "createdDate": "2026-12-09T00:00:00Z" } },
                { "type": "betaFeedbackCrashSubmissions", "id": "old", "attributes": { "createdDate": "2026-12-01T00:00:00Z" } }
            ],
            "links": { "next": "https://h/v1/apps/a/betaFeedbackCrashSubmissions?cursor=Mg" }
        });
        let page = parse_crash_page(&body.to_string()).unwrap();
        let ids: Vec<&str> = page.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["new", "old"]);
        assert_eq!(
            page.next.as_deref(),
            Some("https://h/v1/apps/a/betaFeedbackCrashSubmissions?cursor=Mg")
        );
    }

    #[test]
    fn an_empty_next_link_ends_the_list() {
        let body = json!({ "data": [], "links": { "next": "" } });
        assert_eq!(parse_crash_page(&body.to_string()).unwrap().next, None);
    }

    #[test]
    fn a_body_that_is_not_a_document_is_a_decode_error() {
        for body in ["", "[]", "{\"data\": 3}", "<html>"] {
            let err = parse_crash_page(body).err().unwrap();
            assert!(matches!(err, StackError::Decode { .. }), "{body}: {err:?}");
        }
    }

    #[test]
    fn crash_log_text_is_read_and_empty_text_is_none() {
        let body = json!({
            "data": { "type": "betaCrashLogs", "id": "log-1", "attributes": { "logText": "Incident Identifier: X\nCrashed Thread: 0" } }
        });
        assert_eq!(
            parse_crash_log(&body.to_string()).unwrap().as_deref(),
            Some("Incident Identifier: X\nCrashed Thread: 0")
        );
        for attributes in [json!({ "logText": "" }), json!({}), json!({ "logText": 1 })] {
            let body =
                json!({ "data": { "type": "betaCrashLogs", "id": "l", "attributes": attributes } });
            assert_eq!(parse_crash_log(&body.to_string()).unwrap(), None);
        }
        let body = json!({ "data": { "type": "betaCrashLogs", "id": "l" } });
        assert_eq!(parse_crash_log(&body.to_string()).unwrap(), None);
    }

    #[test]
    fn a_crash_log_without_data_is_a_decode_error() {
        let err = parse_crash_log("{\"errors\": []}").err().unwrap();
        assert!(matches!(err, StackError::Decode { .. }), "{err:?}");
    }
}
