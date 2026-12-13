//! App Store Connect webhooks: the JSON:API request bodies of `webhooks`,
//! `webhookPings` and `webhookDeliveries`, the decoding of `webhooks`,
//! `webhookDeliveries` and `buildUploads`, and the mapping of their failures
//! into [`StackError::Webhook`]. Pure, no I/O: the requests live in
//! [`super::client::AppStoreClient`].
//!
//! Decoding is lenient like [`super::beta_feedback`]: every attribute is
//! optional, a field of an unexpected type decodes to `None`, and a `data`
//! entry without an `id` is skipped. Only a body that is not a JSON:API
//! document at all is a [`StackError::Decode`].

use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde::de::{DeserializeOwned, Deserializer};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::domain::webhooks::{
    BuildUploadInfo, WebhookCreate, WebhookDeliveryInfo, WebhookDeliveryState, WebhookEventType,
    WebhookInfo, WebhookUpdate,
};
use crate::error::{StackError, WebhookErrorReason};

/// The most deliveries App Store Connect returns in one page.
pub(super) const MAX_PAGE_SIZE: u32 = 200;

/// The 409 code App Store Connect answers on the 11th webhook of an app.
const TOO_MANY_WEBHOOKS: &str = "STATE_ERROR.TOO_MANY_WEBHOOKS";
/// The 409 code of a rejected attribute (e.g. a non-HTTPS URL).
const ATTRIBUTE_INVALID: &str = "ENTITY_ERROR.ATTRIBUTE.INVALID";

/// What a query value keeps unencoded: RFC 3986 unreserved characters. A `+`
/// in a time zone offset must be sent as `%2B`, or the server reads a space.
const QUERY_VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

// MARK: - URLs

/// `GET /v1/apps/{app_id}/webhooks`.
pub(super) fn app_webhooks_url(base_url: &str, app_id: &str) -> String {
    format!("{base_url}/v1/apps/{app_id}/webhooks")
}

/// `/v1/webhooks/{webhook_id}` (`GET`, `PATCH`, `DELETE`).
pub(super) fn webhook_url(base_url: &str, webhook_id: &str) -> String {
    format!("{base_url}/v1/webhooks/{webhook_id}")
}

/// The first page of a webhook's deliveries created at or after
/// `created_since`: `GET /v1/webhooks/{id}/deliveries\
/// ?filter[createdDateGreaterThanOrEqualTo]={created_since}&limit={page_size}`.
/// The filter is mandatory (App Store Connect answers 400 without it);
/// `created_since` is percent-encoded, `page_size` clamped to `1..=200`.
pub(super) fn deliveries_first_page_url(
    base_url: &str,
    webhook_id: &str,
    created_since: &str,
    page_size: u32,
) -> String {
    let since = utf8_percent_encode(created_since, QUERY_VALUE);
    let page_size = page_size.clamp(1, MAX_PAGE_SIZE);
    format!(
        "{base_url}/v1/webhooks/{webhook_id}/deliveries\
         ?filter[createdDateGreaterThanOrEqualTo]={since}&limit={page_size}"
    )
}

/// `GET /v1/buildUploads/{build_upload_id}`.
pub(super) fn build_upload_url(base_url: &str, build_upload_id: &str) -> String {
    format!("{base_url}/v1/buildUploads/{build_upload_id}")
}

// MARK: - Request bodies

fn event_type_values(event_types: &[WebhookEventType]) -> Vec<Value> {
    event_types
        .iter()
        .map(|event| Value::String(event.as_raw().to_string()))
        .collect()
}

/// The `POST /v1/webhooks` body: every attribute plus the `app` relationship.
pub(super) fn create_body(create: &WebhookCreate) -> Value {
    json!({
        "data": {
            "type": "webhooks",
            "attributes": {
                "enabled": create.enabled,
                "eventTypes": event_type_values(&create.event_types),
                "name": create.name,
                "secret": create.secret,
                "url": create.url,
            },
            "relationships": {
                "app": { "data": { "type": "apps", "id": create.app_id } }
            }
        }
    })
}

/// The `PATCH /v1/webhooks/{id}` body with only the attributes `update` sets.
pub(super) fn update_body(webhook_id: &str, update: &WebhookUpdate) -> Value {
    let mut attributes = Map::new();
    if let Some(enabled) = update.enabled {
        attributes.insert("enabled".into(), Value::Bool(enabled));
    }
    if let Some(event_types) = &update.event_types {
        attributes.insert(
            "eventTypes".into(),
            Value::Array(event_type_values(event_types)),
        );
    }
    if let Some(name) = &update.name {
        attributes.insert("name".into(), Value::String(name.clone()));
    }
    if let Some(secret) = &update.secret {
        attributes.insert("secret".into(), Value::String(secret.clone()));
    }
    if let Some(url) = &update.url {
        attributes.insert("url".into(), Value::String(url.clone()));
    }
    json!({
        "data": {
            "type": "webhooks",
            "id": webhook_id,
            "attributes": attributes,
        }
    })
}

/// The `POST /v1/webhookPings` body.
pub(super) fn ping_body(webhook_id: &str) -> Value {
    json!({
        "data": {
            "type": "webhookPings",
            "relationships": {
                "webhook": { "data": { "type": "webhooks", "id": webhook_id } }
            }
        }
    })
}

/// The `POST /v1/webhookDeliveries` body that resends the delivery
/// `template_delivery_id`.
pub(super) fn redeliver_body(template_delivery_id: &str) -> Value {
    json!({
        "data": {
            "type": "webhookDeliveries",
            "relationships": {
                "template": {
                    "data": { "type": "webhookDeliveries", "id": template_delivery_id }
                }
            }
        }
    })
}

// MARK: - Decoding

/// Deserializes `T` when the value has the expected shape and `None`
/// otherwise (including `null` and type mismatches).
pub(super) fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

#[derive(Debug, Deserialize)]
struct ListDocument {
    #[serde(default)]
    data: Vec<Value>,
    #[serde(default, deserialize_with = "lenient")]
    links: Option<PageLinks>,
}

#[derive(Debug, Deserialize)]
struct PageLinks {
    #[serde(default, deserialize_with = "lenient")]
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SingleDocument {
    data: Value,
}

#[derive(Debug, Deserialize)]
#[serde(bound(deserialize = "A: DeserializeOwned"))]
struct Resource<A> {
    id: String,
    #[serde(default, deserialize_with = "lenient")]
    attributes: Option<A>,
    #[serde(default, deserialize_with = "lenient")]
    relationships: Option<WebhookRelationships>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WebhookAttributes {
    #[serde(default, deserialize_with = "lenient")]
    name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    url: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    enabled: Option<bool>,
    /// Raw strings so an unknown type survives as `Unknown` and a non-string
    /// entry is skipped alone.
    #[serde(default, deserialize_with = "lenient")]
    event_types: Option<Vec<Value>>,
}

#[derive(Debug, Default, Deserialize)]
struct WebhookRelationships {
    #[serde(default, deserialize_with = "lenient")]
    app: Option<ToOne>,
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

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeliveryAttributes {
    #[serde(default, deserialize_with = "lenient")]
    created_date: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    sent_date: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    delivery_state: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    error_message: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    redelivery: Option<bool>,
    #[serde(default, deserialize_with = "lenient")]
    request: Option<DeliveryRequest>,
    #[serde(default, deserialize_with = "lenient")]
    response: Option<DeliveryResponse>,
}

#[derive(Debug, Default, Deserialize)]
struct DeliveryRequest {
    #[serde(default, deserialize_with = "lenient")]
    url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeliveryResponse {
    #[serde(default, deserialize_with = "lenient")]
    http_status_code: Option<i32>,
    #[serde(default, deserialize_with = "lenient")]
    body: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildUploadAttributes {
    #[serde(default, deserialize_with = "lenient")]
    cf_bundle_short_version_string: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    cf_bundle_version: Option<String>,
    /// Documented as an object (`{ state, errors, warnings, infos }`); a
    /// plain string is accepted too.
    #[serde(default, deserialize_with = "lenient")]
    state: Option<Value>,
    #[serde(default, deserialize_with = "lenient")]
    platform: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    created_date: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    uploaded_date: Option<String>,
}

/// One decoded page and the absolute URL of the next one, if any.
pub(super) struct Page<T> {
    pub(super) items: Vec<T>,
    pub(super) next: Option<String>,
}

fn decode_error(what: &str, err: serde_json::Error) -> StackError {
    StackError::decode(format!("{what} response: {err}"))
}

fn webhook_from(
    resource: Resource<WebhookAttributes>,
    fallback_app_id: Option<&str>,
) -> WebhookInfo {
    let attributes = resource.attributes.unwrap_or_default();
    let app_id = resource
        .relationships
        .and_then(|relationships| relationships.app)
        .and_then(|app| app.data)
        .map(|linkage| linkage.id)
        .or_else(|| fallback_app_id.map(str::to_string));
    WebhookInfo {
        id: resource.id,
        app_id,
        name: attributes.name,
        url: attributes.url,
        enabled: attributes.enabled,
        event_types: attributes
            .event_types
            .unwrap_or_default()
            .into_iter()
            .filter_map(|value| match value {
                Value::String(raw) => Some(WebhookEventType::from(raw)),
                _ => None,
            })
            .collect(),
    }
}

/// A page of `GET /v1/apps/{id}/webhooks`; `app_id` fills each webhook's
/// `app_id` when its `app` relationship is absent.
pub(super) fn parse_webhooks_page(
    body: &str,
    app_id: &str,
) -> Result<Page<WebhookInfo>, StackError> {
    let document: ListDocument =
        serde_json::from_str(body).map_err(|e| decode_error("webhooks", e))?;
    let items = document
        .data
        .into_iter()
        .filter_map(|value| serde_json::from_value::<Resource<WebhookAttributes>>(value).ok())
        .map(|resource| webhook_from(resource, Some(app_id)))
        .collect();
    Ok(Page {
        items,
        next: document.links.and_then(|links| links.next),
    })
}

/// A single `webhooks` document (read, create, update). `fallback_app_id`
/// fills `app_id` when the response omits the `app` relationship (the create
/// response always does).
pub(super) fn parse_webhook(
    body: &str,
    fallback_app_id: Option<&str>,
) -> Result<WebhookInfo, StackError> {
    let document: SingleDocument =
        serde_json::from_str(body).map_err(|e| decode_error("webhook", e))?;
    let resource: Resource<WebhookAttributes> =
        serde_json::from_value(document.data).map_err(|e| decode_error("webhook", e))?;
    Ok(webhook_from(resource, fallback_app_id))
}

fn delivery_from(resource: Resource<DeliveryAttributes>) -> WebhookDeliveryInfo {
    let attributes = resource.attributes.unwrap_or_default();
    let response = attributes.response.unwrap_or_default();
    WebhookDeliveryInfo {
        id: resource.id,
        created_date: attributes.created_date,
        sent_date: attributes.sent_date,
        delivery_state: attributes.delivery_state.map(WebhookDeliveryState::from),
        error_message: attributes.error_message,
        redelivery: attributes.redelivery,
        request_url: attributes.request.and_then(|request| request.url),
        response_status_code: response.http_status_code,
        response_body: response.body,
    }
}

/// A page of `GET /v1/webhooks/{id}/deliveries`.
pub(super) fn parse_deliveries_page(body: &str) -> Result<Page<WebhookDeliveryInfo>, StackError> {
    let document: ListDocument =
        serde_json::from_str(body).map_err(|e| decode_error("webhook deliveries", e))?;
    let items = document
        .data
        .into_iter()
        .filter_map(|value| serde_json::from_value::<Resource<DeliveryAttributes>>(value).ok())
        .map(delivery_from)
        .collect();
    Ok(Page {
        items,
        next: document.links.and_then(|links| links.next),
    })
}

/// A single `webhookDeliveries` document (the answer to a resend).
pub(super) fn parse_delivery(body: &str) -> Result<WebhookDeliveryInfo, StackError> {
    let document: SingleDocument =
        serde_json::from_str(body).map_err(|e| decode_error("webhook delivery", e))?;
    let resource: Resource<DeliveryAttributes> =
        serde_json::from_value(document.data).map_err(|e| decode_error("webhook delivery", e))?;
    Ok(delivery_from(resource))
}

/// The id of a created resource (the answer to a ping).
pub(super) fn parse_created_id(body: &str, what: &str) -> Result<String, StackError> {
    #[derive(Deserialize)]
    struct Created {
        id: String,
    }
    let document: SingleDocument = serde_json::from_str(body).map_err(|e| decode_error(what, e))?;
    let created: Created =
        serde_json::from_value(document.data).map_err(|e| decode_error(what, e))?;
    Ok(created.id)
}

/// A `buildUploads` document.
pub(super) fn parse_build_upload(body: &str) -> Result<BuildUploadInfo, StackError> {
    let document: SingleDocument =
        serde_json::from_str(body).map_err(|e| decode_error("build upload", e))?;
    let resource: Resource<BuildUploadAttributes> =
        serde_json::from_value(document.data).map_err(|e| decode_error("build upload", e))?;
    let attributes = resource.attributes.unwrap_or_default();
    let state = match attributes.state {
        Some(Value::String(state)) => Some(state),
        Some(Value::Object(mut object)) => match object.remove("state") {
            Some(Value::String(state)) => Some(state),
            _ => None,
        },
        _ => None,
    };
    Ok(BuildUploadInfo {
        id: resource.id,
        version_string: attributes.cf_bundle_short_version_string,
        build_number: attributes.cf_bundle_version,
        state,
        platform: attributes.platform,
        created_date: attributes.created_date,
        uploaded_date: attributes.uploaded_date,
    })
}

// MARK: - Errors

#[derive(Debug, Deserialize)]
struct ErrorDocument {
    #[serde(default)]
    errors: Vec<Value>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ErrorEntry {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) code: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) detail: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) title: Option<String>,
}

/// App Store Connect's `errors[]` of a failure body (empty when the body is
/// not an error document).
pub(super) fn error_entries(body: &str) -> Vec<ErrorEntry> {
    serde_json::from_str::<ErrorDocument>(body)
        .map(|document| {
            document
                .errors
                .into_iter()
                .filter_map(|value| serde_json::from_value(value).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `code` is `family` or one of its sub-codes
/// (`ENTITY_ERROR.ATTRIBUTE.INVALID.URL` belongs to
/// `ENTITY_ERROR.ATTRIBUTE.INVALID`).
pub(super) fn code_in(code: &str, family: &str) -> bool {
    code == family
        || code
            .strip_prefix(family)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// The typed reason of a failed webhook request, `None` for a failure the
/// host has no specific message for (it stays [`StackError::Http`]).
pub(super) fn reason_of(status: u16, entries: &[ErrorEntry]) -> Option<WebhookErrorReason> {
    match status {
        409 => entries.iter().find_map(|entry| {
            let code = entry.code.as_deref()?;
            if code_in(code, TOO_MANY_WEBHOOKS) {
                Some(WebhookErrorReason::TooManyWebhooks)
            } else if code_in(code, ATTRIBUTE_INVALID) {
                Some(WebhookErrorReason::InvalidAttribute)
            } else {
                None
            }
        }),
        401 => Some(WebhookErrorReason::Unauthorized),
        403 => Some(WebhookErrorReason::Forbidden),
        404 => Some(WebhookErrorReason::NotFound),
        429 => Some(WebhookErrorReason::RateLimited),
        500..=599 => Some(WebhookErrorReason::ServerError),
        _ => None,
    }
}

/// The error of a failed (non-2xx) webhook request: [`StackError::Webhook`]
/// with its [`WebhookErrorReason`] and App Store Connect's first
/// `detail` (else `title`, else the raw body), or [`StackError::Http`] with
/// the raw body for any other failure. The caller checks pending agreements
/// first.
pub(super) fn error_for(status: u16, body: String) -> StackError {
    let entries = error_entries(&body);
    let Some(reason) = reason_of(status, &entries) else {
        return StackError::Http {
            status,
            message: body,
        };
    };
    let message = entries
        .into_iter()
        .find_map(|entry| entry.detail.or(entry.title))
        .unwrap_or(body);
    StackError::Webhook {
        reason,
        status,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error_body(code: &str, detail: &str) -> String {
        json!({ "errors": [{ "status": "409", "code": code, "title": "t", "detail": detail }] })
            .to_string()
    }

    fn reason(err: &StackError) -> Option<WebhookErrorReason> {
        match err {
            StackError::Webhook { reason, .. } => Some(*reason),
            _ => None,
        }
    }

    #[test]
    fn too_many_webhooks_409_is_typed_with_apples_detail() {
        let err = error_for(
            409,
            error_body("STATE_ERROR.TOO_MANY_WEBHOOKS", "An app can have up to 10."),
        );
        match err {
            StackError::Webhook {
                reason,
                status,
                message,
            } => {
                assert_eq!(reason, WebhookErrorReason::TooManyWebhooks);
                assert_eq!(status, 409);
                assert_eq!(message, "An app can have up to 10.");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn attribute_invalid_409_and_its_sub_codes_are_typed() {
        for code in [
            "ENTITY_ERROR.ATTRIBUTE.INVALID",
            "ENTITY_ERROR.ATTRIBUTE.INVALID.URL",
        ] {
            assert_eq!(
                reason(&error_for(409, error_body(code, "url must be https"))),
                Some(WebhookErrorReason::InvalidAttribute),
                "{code}"
            );
        }
    }

    #[test]
    fn a_code_that_only_shares_a_prefix_is_not_matched() {
        let err = error_for(409, error_body("STATE_ERROR.TOO_MANY_WEBHOOKSX", "d"));
        assert!(
            matches!(err, StackError::Http { status: 409, .. }),
            "{err:?}"
        );
    }

    #[test]
    fn another_409_code_stays_http_with_the_raw_body() {
        let body = error_body("ENTITY_ERROR.RELATIONSHIP.INVALID", "bad app");
        match error_for(409, body.clone()) {
            StackError::Http { status, message } => {
                assert_eq!(status, 409);
                assert_eq!(message, body);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn statuses_map_to_their_reasons() {
        for (status, expected) in [
            (401, Some(WebhookErrorReason::Unauthorized)),
            (403, Some(WebhookErrorReason::Forbidden)),
            (404, Some(WebhookErrorReason::NotFound)),
            (429, Some(WebhookErrorReason::RateLimited)),
            (500, Some(WebhookErrorReason::ServerError)),
            (503, Some(WebhookErrorReason::ServerError)),
            (599, Some(WebhookErrorReason::ServerError)),
            (400, None),
            (409, None),
            (422, None),
        ] {
            assert_eq!(
                reason(&error_for(status, "{}".into())),
                expected,
                "{status}"
            );
        }
    }

    #[test]
    fn a_non_json_failure_body_is_the_message() {
        match error_for(502, "<html>Bad Gateway</html>".into()) {
            StackError::Webhook { message, .. } => assert_eq!(message, "<html>Bad Gateway</html>"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_title_is_used_when_there_is_no_detail() {
        let body = json!({ "errors": [{ "code": "NOT_FOUND", "title": "Gone" }] }).to_string();
        match error_for(404, body) {
            StackError::Webhook { message, .. } => assert_eq!(message, "Gone"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn create_body_carries_every_attribute_and_the_app() {
        let body = create_body(&WebhookCreate {
            app_id: "app-1".into(),
            name: "StackConnect".into(),
            url: "https://relay.example.com/asc/h1".into(),
            secret: "sec".into(),
            event_types: vec![
                WebhookEventType::AppStoreVersionAppVersionStateUpdated,
                WebhookEventType::Unknown {
                    raw: "NEW_ONE".into(),
                },
            ],
            enabled: true,
        });
        assert_eq!(
            body,
            json!({
                "data": {
                    "type": "webhooks",
                    "attributes": {
                        "enabled": true,
                        "eventTypes": ["APP_STORE_VERSION_APP_VERSION_STATE_UPDATED", "NEW_ONE"],
                        "name": "StackConnect",
                        "secret": "sec",
                        "url": "https://relay.example.com/asc/h1"
                    },
                    "relationships": { "app": { "data": { "type": "apps", "id": "app-1" } } }
                }
            })
        );
    }

    #[test]
    fn update_body_sends_only_the_set_attributes() {
        let body = update_body(
            "wh-1",
            &WebhookUpdate {
                enabled: Some(false),
                ..WebhookUpdate::default()
            },
        );
        assert_eq!(
            body,
            json!({ "data": { "type": "webhooks", "id": "wh-1", "attributes": { "enabled": false } } })
        );

        let full = update_body(
            "wh-1",
            &WebhookUpdate {
                name: Some("n".into()),
                url: Some("https://u".into()),
                secret: Some("s".into()),
                event_types: Some(vec![]),
                enabled: Some(true),
            },
        );
        assert_eq!(
            full["data"]["attributes"],
            json!({ "enabled": true, "eventTypes": [], "name": "n", "secret": "s", "url": "https://u" })
        );
    }

    #[test]
    fn ping_and_redeliver_bodies_name_their_relationship() {
        assert_eq!(
            ping_body("wh-1"),
            json!({ "data": { "type": "webhookPings", "relationships": {
                "webhook": { "data": { "type": "webhooks", "id": "wh-1" } } } } })
        );
        assert_eq!(
            redeliver_body("d-1"),
            json!({ "data": { "type": "webhookDeliveries", "relationships": {
                "template": { "data": { "type": "webhookDeliveries", "id": "d-1" } } } } })
        );
    }

    #[test]
    fn deliveries_url_encodes_the_date_and_clamps_the_page_size() {
        assert_eq!(
            deliveries_first_page_url("https://b", "wh-1", "2026-12-10T00:00:00+01:00", 0),
            "https://b/v1/webhooks/wh-1/deliveries\
             ?filter[createdDateGreaterThanOrEqualTo]=2026-12-10T00%3A00%3A00%2B01%3A00&limit=1"
        );
        assert!(
            deliveries_first_page_url("https://b", "w", "2026-12-10", 999)
                .ends_with("=2026-12-10&limit=200")
        );
    }

    #[test]
    fn webhooks_page_decodes_leniently_and_fills_the_app() {
        let body = json!({
            "data": [
                { "type": "webhooks", "id": "wh-1", "attributes": {
                    "name": "StackConnect a", "url": "https://r/asc/1", "enabled": true,
                    "eventTypes": ["BUILD_UPLOAD_STATE_UPDATED", 7, "FUTURE_EVENT"] } },
                { "type": "webhooks", "id": "wh-2", "attributes": { "enabled": "yes" },
                  "relationships": { "app": { "data": { "type": "apps", "id": "other" } } } },
                { "type": "webhooks" }
            ],
            "links": { "next": "https://b/v1/apps/a/webhooks?cursor=x" }
        })
        .to_string();
        let page = parse_webhooks_page(&body, "app-1").unwrap();
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].app_id.as_deref(), Some("app-1"));
        assert_eq!(page.items[0].enabled, Some(true));
        assert_eq!(
            page.items[0].event_types,
            vec![
                WebhookEventType::BuildUploadStateUpdated,
                WebhookEventType::Unknown {
                    raw: "FUTURE_EVENT".into()
                }
            ]
        );
        assert_eq!(page.items[1].app_id.as_deref(), Some("other"));
        assert_eq!(page.items[1].enabled, None);
        assert!(page.items[1].event_types.is_empty());
        assert_eq!(
            page.next.as_deref(),
            Some("https://b/v1/apps/a/webhooks?cursor=x")
        );
    }

    #[test]
    fn a_body_that_is_not_json_api_is_a_decode_error() {
        assert!(matches!(
            parse_webhooks_page("nope", "a"),
            Err(StackError::Decode { .. })
        ));
        assert!(matches!(
            parse_webhook(r#"{"data":{"type":"webhooks"}}"#, None),
            Err(StackError::Decode { .. })
        ));
        assert!(matches!(
            parse_created_id("{}", "webhook ping"),
            Err(StackError::Decode { .. })
        ));
    }

    #[test]
    fn deliveries_decode_every_documented_attribute() {
        let body = json!({
            "data": [{
                "type": "webhookDeliveries", "id": "d-1",
                "attributes": {
                    "createdDate": "2026-12-10T08:00:00.123-08:00",
                    "sentDate": "2026-12-10T08:00:01-08:00",
                    "deliveryState": "FAILED",
                    "errorMessage": "timeout after 60000ms",
                    "redelivery": false,
                    "request": { "url": "https://r/asc/1" },
                    "response": { "httpStatusCode": 502, "body": "bad gateway" }
                }
            }, {
                "type": "webhookDeliveries", "id": "d-2",
                "attributes": { "deliveryState": "QUEUED", "response": null }
            }]
        })
        .to_string();
        let page = parse_deliveries_page(&body).unwrap();
        assert_eq!(
            page.items[0],
            WebhookDeliveryInfo {
                id: "d-1".into(),
                created_date: Some("2026-12-10T08:00:00.123-08:00".into()),
                sent_date: Some("2026-12-10T08:00:01-08:00".into()),
                delivery_state: Some(WebhookDeliveryState::Failed),
                error_message: Some("timeout after 60000ms".into()),
                redelivery: Some(false),
                request_url: Some("https://r/asc/1".into()),
                response_status_code: Some(502),
                response_body: Some("bad gateway".into()),
            }
        );
        assert_eq!(
            page.items[1].delivery_state,
            Some(WebhookDeliveryState::Unknown {
                raw: "QUEUED".into()
            })
        );
        assert_eq!(page.items[1].response_status_code, None);
        assert_eq!(page.next, None);
    }

    #[test]
    fn build_upload_reads_the_nested_state_object_or_a_plain_string() {
        let nested = json!({ "data": { "type": "buildUploads", "id": "bu-1", "attributes": {
            "cfBundleShortVersionString": "2.6.1", "cfBundleVersion": "42",
            "state": { "state": "COMPLETE", "errors": [], "warnings": [] },
            "platform": "IOS", "createdDate": "c", "uploadedDate": "u" } } })
        .to_string();
        assert_eq!(
            parse_build_upload(&nested).unwrap(),
            BuildUploadInfo {
                id: "bu-1".into(),
                version_string: Some("2.6.1".into()),
                build_number: Some("42".into()),
                state: Some("COMPLETE".into()),
                platform: Some("IOS".into()),
                created_date: Some("c".into()),
                uploaded_date: Some("u".into()),
            }
        );
        let flat = json!({ "data": { "id": "bu-2", "attributes": { "state": "PROCESSING" } } })
            .to_string();
        assert_eq!(
            parse_build_upload(&flat).unwrap().state.as_deref(),
            Some("PROCESSING")
        );
        let odd = json!({ "data": { "id": "bu-3", "attributes": { "state": { "state": 3 } } } })
            .to_string();
        assert_eq!(parse_build_upload(&odd).unwrap().state, None);
    }
}
