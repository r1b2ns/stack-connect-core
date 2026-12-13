//! App Store Server Notifications URLs of an app: the `GET`/`PATCH
//! /v1/apps/{id}` wire shapes of the four `subscriptionStatusUrl*`
//! attributes and the mapping of their failures into
//! [`StackError::Webhook`]. Pure, no I/O: the requests live in
//! [`super::client::AppStoreClient`].
//!
//! Decoding is lenient like [`super::webhooks`]: a missing, `null` or
//! mistyped attribute is `None`. Only a body that is not a JSON:API document
//! with a `data.id` is a [`StackError::Decode`].

use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::webhooks::{code_in, error_entries, lenient, reason_of};
use crate::domain::server_notifications::{
    AppServerNotificationUrls, AppServerNotificationUrlsUpdate, ServerNotificationFieldChange,
};
use crate::error::{StackError, WebhookErrorReason};

const PRODUCTION_URL: &str = "subscriptionStatusUrl";
const PRODUCTION_VERSION: &str = "subscriptionStatusUrlVersion";
const SANDBOX_URL: &str = "subscriptionStatusUrlForSandbox";
const SANDBOX_VERSION: &str = "subscriptionStatusUrlVersionForSandbox";

/// The code family of a rejected attribute (`ENTITY_ERROR.ATTRIBUTE.INVALID`,
/// `ENTITY_ERROR.ATTRIBUTE.INVALID.URL`, ...).
const ATTRIBUTE_ERROR: &str = "ENTITY_ERROR.ATTRIBUTE";

/// What replaces an echoed URL in an error message.
const REDACTED_URL: &str = "[redacted url]";

// MARK: - URLs

/// `GET /v1/apps/{app_id}?fields[apps]=…` restricted to the four
/// server-notification attributes.
pub(super) fn read_url(base_url: &str, app_id: &str) -> String {
    format!(
        "{base_url}/v1/apps/{app_id}?fields[apps]=\
         {PRODUCTION_URL},{PRODUCTION_VERSION},{SANDBOX_URL},{SANDBOX_VERSION}"
    )
}

/// `PATCH /v1/apps/{app_id}`.
pub(super) fn update_url(base_url: &str, app_id: &str) -> String {
    format!("{base_url}/v1/apps/{app_id}")
}

// MARK: - Request body

/// The `PATCH /v1/apps/{id}` body with only the attributes `update` changes:
/// a set value as a string, a cleared one as `null`.
pub(super) fn update_body(app_id: &str, update: &AppServerNotificationUrlsUpdate) -> Value {
    let mut attributes = Map::new();
    for (key, change) in [
        (PRODUCTION_URL, &update.production_url),
        (PRODUCTION_VERSION, &update.production_version),
        (SANDBOX_URL, &update.sandbox_url),
        (SANDBOX_VERSION, &update.sandbox_version),
    ] {
        match change {
            ServerNotificationFieldChange::Keep => {}
            ServerNotificationFieldChange::Set { value } => {
                attributes.insert(key.into(), Value::String(value.clone()));
            }
            ServerNotificationFieldChange::Clear => {
                attributes.insert(key.into(), Value::Null);
            }
        }
    }
    json!({
        "data": {
            "type": "apps",
            "id": app_id,
            "attributes": attributes,
        }
    })
}

// MARK: - Decoding

#[derive(Debug, Deserialize)]
struct AppDocument {
    data: AppResource,
}

#[derive(Debug, Deserialize)]
struct AppResource {
    /// Required (never read) so a document without an app id is a decode
    /// error.
    #[serde(rename = "id")]
    _id: String,
    #[serde(default, deserialize_with = "lenient")]
    attributes: Option<AppAttributes>,
}

#[derive(Debug, Default, Deserialize)]
struct AppAttributes {
    #[serde(
        default,
        rename = "subscriptionStatusUrl",
        deserialize_with = "lenient"
    )]
    production_url: Option<String>,
    #[serde(
        default,
        rename = "subscriptionStatusUrlVersion",
        deserialize_with = "lenient"
    )]
    production_version: Option<String>,
    #[serde(
        default,
        rename = "subscriptionStatusUrlForSandbox",
        deserialize_with = "lenient"
    )]
    sandbox_url: Option<String>,
    #[serde(
        default,
        rename = "subscriptionStatusUrlVersionForSandbox",
        deserialize_with = "lenient"
    )]
    sandbox_version: Option<String>,
}

/// An `apps` document (the answer to the read and to the update).
pub(super) fn parse_urls(body: &str) -> Result<AppServerNotificationUrls, StackError> {
    let document: AppDocument = serde_json::from_str(body)
        .map_err(|e| StackError::decode(format!("app server notification URLs response: {e}")))?;
    let attributes = document.data.attributes.unwrap_or_default();
    Ok(AppServerNotificationUrls {
        production_url: attributes.production_url,
        production_version: attributes.production_version,
        sandbox_url: attributes.sandbox_url,
        sandbox_version: attributes.sandbox_version,
    })
}

// MARK: - Errors

/// The typed reason of a failed request: a 409 whose code is an attribute
/// error, or any 422, is [`WebhookErrorReason::InvalidAttribute`]; 401, 403,
/// 404, 429 and 5xx as for webhooks; `None` for anything else.
fn reason_for(status: u16, body: &str) -> Option<WebhookErrorReason> {
    let entries = error_entries(body);
    match status {
        409 => entries
            .iter()
            .filter_map(|entry| entry.code.as_deref())
            .any(|code| code_in(code, ATTRIBUTE_ERROR))
            .then_some(WebhookErrorReason::InvalidAttribute),
        422 => Some(WebhookErrorReason::InvalidAttribute),
        _ => reason_of(status, &entries),
    }
}

/// `text` with every non-empty `url` (and its JSON `\/`-escaped form)
/// replaced, so an error never echoes a notification URL.
fn scrub(mut text: String, urls: &[&str]) -> String {
    for url in urls.iter().filter(|url| !url.is_empty()) {
        text = text.replace(url, REDACTED_URL);
        let escaped = url.replace('/', "\\/");
        if escaped != *url {
            text = text.replace(&escaped, REDACTED_URL);
        }
    }
    text
}

/// The error of a failed (non-2xx) request: [`StackError::Webhook`] with its
/// reason and App Store Connect's first `detail` (else `title`, else the raw
/// body), or [`StackError::Http`] with the raw body for any other failure.
/// Either message has `sent_urls` redacted. The caller checks pending
/// agreements first.
pub(super) fn error_for(status: u16, body: String, sent_urls: &[&str]) -> StackError {
    let Some(reason) = reason_for(status, &body) else {
        return StackError::Http {
            status,
            message: scrub(body, sent_urls),
        };
    };
    let message = error_entries(&body)
        .into_iter()
        .find_map(|entry| entry.detail.or(entry.title))
        .unwrap_or(body);
    StackError::Webhook {
        reason,
        status,
        message: scrub(message, sent_urls),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(value: &str) -> ServerNotificationFieldChange {
        ServerNotificationFieldChange::Set {
            value: value.into(),
        }
    }

    fn reason(err: &StackError) -> Option<WebhookErrorReason> {
        match err {
            StackError::Webhook { reason, .. } => Some(*reason),
            _ => None,
        }
    }

    fn error_body(status: &str, code: &str, detail: &str) -> String {
        json!({ "errors": [{ "status": status, "code": code, "title": "t", "detail": detail }] })
            .to_string()
    }

    #[test]
    fn read_url_asks_only_for_the_four_attributes() {
        assert_eq!(
            read_url("https://b", "app-1"),
            "https://b/v1/apps/app-1?fields[apps]=subscriptionStatusUrl,\
             subscriptionStatusUrlVersion,subscriptionStatusUrlForSandbox,\
             subscriptionStatusUrlVersionForSandbox"
        );
        assert_eq!(update_url("https://b", "app-1"), "https://b/v1/apps/app-1");
    }

    #[test]
    fn update_body_sends_only_changed_attributes_and_null_for_clear() {
        let body = update_body(
            "app-1",
            &AppServerNotificationUrlsUpdate {
                production_url: set("https://relay.example.com/asn/p"),
                production_version: set("V2"),
                sandbox_url: ServerNotificationFieldChange::Clear,
                sandbox_version: ServerNotificationFieldChange::Keep,
            },
        );
        assert_eq!(
            body,
            json!({ "data": { "type": "apps", "id": "app-1", "attributes": {
                "subscriptionStatusUrl": "https://relay.example.com/asn/p",
                "subscriptionStatusUrlVersion": "V2",
                "subscriptionStatusUrlForSandbox": null
            } } })
        );
        assert!(!body["data"]["attributes"]
            .as_object()
            .unwrap()
            .contains_key("subscriptionStatusUrlVersionForSandbox"));
    }

    #[test]
    fn update_body_of_the_sandbox_only() {
        let body = update_body(
            "app-1",
            &AppServerNotificationUrlsUpdate {
                sandbox_url: set("https://s"),
                sandbox_version: ServerNotificationFieldChange::Clear,
                ..Default::default()
            },
        );
        assert_eq!(
            body["data"]["attributes"],
            json!({
                "subscriptionStatusUrlForSandbox": "https://s",
                "subscriptionStatusUrlVersionForSandbox": null
            })
        );
    }

    #[test]
    fn parse_reads_every_attribute_and_v1_v2() {
        let body = json!({ "data": { "type": "apps", "id": "app-1", "attributes": {
            "subscriptionStatusUrl": "https://p", "subscriptionStatusUrlVersion": "V2",
            "subscriptionStatusUrlForSandbox": "https://s",
            "subscriptionStatusUrlVersionForSandbox": "V1",
            "name": "ignored" } } })
        .to_string();
        assert_eq!(
            parse_urls(&body).unwrap(),
            AppServerNotificationUrls {
                production_url: Some("https://p".into()),
                production_version: Some("V2".into()),
                sandbox_url: Some("https://s".into()),
                sandbox_version: Some("V1".into()),
            }
        );
    }

    #[test]
    fn missing_null_or_mistyped_attributes_are_none() {
        let body = json!({ "data": { "type": "apps", "id": "app-1", "attributes": {
            "subscriptionStatusUrl": null, "subscriptionStatusUrlVersion": 2 } } })
        .to_string();
        assert_eq!(
            parse_urls(&body).unwrap(),
            AppServerNotificationUrls::default()
        );
        let no_attributes = json!({ "data": { "type": "apps", "id": "app-1" } }).to_string();
        assert_eq!(
            parse_urls(&no_attributes).unwrap(),
            AppServerNotificationUrls::default()
        );
    }

    #[test]
    fn a_body_that_is_not_an_app_document_is_a_decode_error() {
        for body in ["nope", "{}", r#"{"data":{"type":"apps"}}"#] {
            assert!(
                matches!(parse_urls(body), Err(StackError::Decode { .. })),
                "{body}"
            );
        }
    }

    #[test]
    fn attribute_409_and_any_422_are_invalid_attribute() {
        for (status, code) in [
            (409, "ENTITY_ERROR.ATTRIBUTE.INVALID"),
            (409, "ENTITY_ERROR.ATTRIBUTE.INVALID.URL"),
            (422, "ENTITY_ERROR.ATTRIBUTE.INVALID"),
            (422, "SOMETHING_ELSE"),
        ] {
            let err = error_for(status, error_body(&status.to_string(), code, "bad"), &[]);
            assert_eq!(
                reason(&err),
                Some(WebhookErrorReason::InvalidAttribute),
                "{status} {code}"
            );
        }
    }

    #[test]
    fn another_409_stays_http() {
        let err = error_for(
            409,
            error_body("409", "STATE_ERROR.TOO_MANY_WEBHOOKS", "d"),
            &[],
        );
        assert!(
            matches!(err, StackError::Http { status: 409, .. }),
            "{err:?}"
        );
        let err = error_for(409, error_body("409", "ENTITY_ERROR.ATTRIBUTES", "d"), &[]);
        assert!(
            matches!(err, StackError::Http { status: 409, .. }),
            "{err:?}"
        );
    }

    #[test]
    fn statuses_map_like_webhooks() {
        for (status, expected) in [
            (401, Some(WebhookErrorReason::Unauthorized)),
            (403, Some(WebhookErrorReason::Forbidden)),
            (404, Some(WebhookErrorReason::NotFound)),
            (429, Some(WebhookErrorReason::RateLimited)),
            (500, Some(WebhookErrorReason::ServerError)),
            (400, None),
        ] {
            assert_eq!(
                reason(&error_for(status, "{}".into(), &[])),
                expected,
                "{status}"
            );
        }
    }

    #[test]
    fn an_echoed_url_is_redacted_from_typed_and_http_messages() {
        let url = "https://relay.example.com/asn/secret-token";
        let err = error_for(
            409,
            error_body(
                "409",
                "ENTITY_ERROR.ATTRIBUTE.INVALID",
                &format!("'{url}' is not a valid URL"),
            ),
            &[url],
        );
        let shown = err.to_string();
        assert!(!shown.contains("secret-token"), "{shown}");
        assert!(shown.contains(REDACTED_URL), "{shown}");

        // A raw body echoing the JSON-escaped URL, on an untyped status.
        let raw = r#"{"errors":[{"detail":"https:\/\/relay.example.com\/asn\/secret-token"}]}"#;
        let err = error_for(400, raw.into(), &[url]);
        let shown = err.to_string();
        assert!(matches!(err, StackError::Http { status: 400, .. }));
        assert!(!shown.contains("secret-token"), "{shown}");
    }

    #[test]
    fn scrub_ignores_empty_urls() {
        assert_eq!(scrub("abc".into(), &["", "zz"]), "abc");
    }
}
