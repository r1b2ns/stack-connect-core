//! App Store Server Notifications URLs of an app: where App Store Connect
//! sends an app's in-app purchase and subscription events (the `apps`
//! attributes `subscriptionStatusUrl`, `subscriptionStatusUrlVersion`,
//! `subscriptionStatusUrlForSandbox` and `subscriptionStatusUrlVersionForSandbox`),
//! read and written through [`crate::Webhooks`].
//!
//! The URLs may point at private infrastructure (a relay with a token in its
//! path), so the `Debug` output of both records redacts them.

use std::fmt;

/// An app's App Store Server Notifications URLs, as App Store Connect reports
/// them. Every field is `None` when App Store Connect omits the attribute (or
/// sends `null`, i.e. the field is empty in App Store Connect).
///
/// `*_version` is App Store Connect's raw notification version: `"V1"` or
/// `"V2"` today, any other value kept verbatim.
///
/// `Debug` redacts both URLs.
#[derive(Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct AppServerNotificationUrls {
    /// `subscriptionStatusUrl`: the production URL.
    pub production_url: Option<String>,
    /// `subscriptionStatusUrlVersion`: `"V1"` or `"V2"`.
    pub production_version: Option<String>,
    /// `subscriptionStatusUrlForSandbox`: the sandbox URL.
    pub sandbox_url: Option<String>,
    /// `subscriptionStatusUrlVersionForSandbox`: `"V1"` or `"V2"`.
    pub sandbox_version: Option<String>,
}

/// `Some("[redacted]")` for a set value, so `Debug` still tells set from empty.
fn redacted(value: Option<&String>) -> Option<&'static str> {
    value.map(|_| "[redacted]")
}

impl fmt::Debug for AppServerNotificationUrls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppServerNotificationUrls")
            .field("production_url", &redacted(self.production_url.as_ref()))
            .field("production_version", &self.production_version)
            .field("sandbox_url", &redacted(self.sandbox_url.as_ref()))
            .field("sandbox_version", &self.sandbox_version)
            .finish()
    }
}

/// What an update does to one server-notification attribute.
///
/// Append only (both bindings encode variants by position).
#[derive(Clone, Default, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum ServerNotificationFieldChange {
    /// Leave the attribute as it is: it is not sent.
    #[default]
    Keep,
    /// Set the attribute to `value`.
    Set { value: String },
    /// Empty the attribute: it is sent as JSON `null`.
    Clear,
}

impl ServerNotificationFieldChange {
    /// Whether the attribute is left as it is.
    pub(crate) fn is_keep(&self) -> bool {
        matches!(self, Self::Keep)
    }

    /// The value this change sets, if any.
    pub(crate) fn set_value(&self) -> Option<&str> {
        match self {
            Self::Set { value } => Some(value),
            Self::Keep | Self::Clear => None,
        }
    }

    /// `Debug` with the set value hidden (used for the URL fields).
    fn redacted(&self) -> &'static str {
        match self {
            Self::Keep => "Keep",
            Self::Set { .. } => "Set([redacted])",
            Self::Clear => "Clear",
        }
    }
}

impl fmt::Debug for ServerNotificationFieldChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Keep => f.write_str("Keep"),
            Self::Set { value } => f.debug_tuple("Set").field(value).finish(),
            Self::Clear => f.write_str("Clear"),
        }
    }
}

/// A partial change of an app's App Store Server Notifications URLs
/// (`PATCH /v1/apps/{id}`): only the fields that are not
/// [`ServerNotificationFieldChange::Keep`] are sent, a
/// [`ServerNotificationFieldChange::Clear`] as JSON `null`.
///
/// A version is `"V1"` or `"V2"`; App Store Connect rejects any other value
/// ([`crate::WebhookErrorReason::InvalidAttribute`]), as it does a URL that is
/// not HTTPS.
///
/// `Debug` redacts the URLs.
#[derive(Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct AppServerNotificationUrlsUpdate {
    /// `subscriptionStatusUrl`.
    pub production_url: ServerNotificationFieldChange,
    /// `subscriptionStatusUrlVersion`.
    pub production_version: ServerNotificationFieldChange,
    /// `subscriptionStatusUrlForSandbox`.
    pub sandbox_url: ServerNotificationFieldChange,
    /// `subscriptionStatusUrlVersionForSandbox`.
    pub sandbox_version: ServerNotificationFieldChange,
}

impl AppServerNotificationUrlsUpdate {
    /// Whether the update changes nothing.
    pub(crate) fn is_empty(&self) -> bool {
        self.production_url.is_keep()
            && self.production_version.is_keep()
            && self.sandbox_url.is_keep()
            && self.sandbox_version.is_keep()
    }

    /// The URLs this update sets: what an error message must not echo.
    pub(crate) fn set_urls(&self) -> Vec<&str> {
        [&self.production_url, &self.sandbox_url]
            .into_iter()
            .filter_map(ServerNotificationFieldChange::set_value)
            .collect()
    }
}

impl fmt::Debug for AppServerNotificationUrlsUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppServerNotificationUrlsUpdate")
            .field("production_url", &self.production_url.redacted())
            .field("production_version", &self.production_version)
            .field("sandbox_url", &self.sandbox_url.redacted())
            .field("sandbox_version", &self.sandbox_version)
            .finish()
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

    #[test]
    fn the_default_update_keeps_everything() {
        let update = AppServerNotificationUrlsUpdate::default();
        assert!(update.is_empty());
        assert!(update.set_urls().is_empty());
    }

    #[test]
    fn any_non_keep_field_makes_the_update_non_empty() {
        for update in [
            AppServerNotificationUrlsUpdate {
                production_url: ServerNotificationFieldChange::Clear,
                ..Default::default()
            },
            AppServerNotificationUrlsUpdate {
                production_version: set("V2"),
                ..Default::default()
            },
            AppServerNotificationUrlsUpdate {
                sandbox_url: set("https://s"),
                ..Default::default()
            },
            AppServerNotificationUrlsUpdate {
                sandbox_version: ServerNotificationFieldChange::Clear,
                ..Default::default()
            },
        ] {
            assert!(!update.is_empty(), "{update:?}");
        }
    }

    #[test]
    fn set_urls_lists_only_the_urls_being_set() {
        let update = AppServerNotificationUrlsUpdate {
            production_url: set("https://p"),
            production_version: set("V2"),
            sandbox_url: ServerNotificationFieldChange::Clear,
            sandbox_version: set("V1"),
        };
        assert_eq!(update.set_urls(), vec!["https://p"]);
    }

    #[test]
    fn debug_redacts_the_urls_but_keeps_the_versions() {
        let urls = AppServerNotificationUrls {
            production_url: Some("https://relay.example.com/asn/tok".into()),
            production_version: Some("V2".into()),
            sandbox_url: None,
            sandbox_version: None,
        };
        let shown = format!("{urls:?}");
        assert!(!shown.contains("relay.example.com"), "{shown}");
        assert!(
            shown.contains("[redacted]") && shown.contains("V2"),
            "{shown}"
        );

        let update = AppServerNotificationUrlsUpdate {
            production_url: set("https://relay.example.com/asn/tok"),
            production_version: set("V2"),
            sandbox_url: ServerNotificationFieldChange::Clear,
            ..Default::default()
        };
        let shown = format!("{update:?}");
        assert!(!shown.contains("relay.example.com"), "{shown}");
        assert!(
            shown.contains("Set([redacted])") && shown.contains("Clear") && shown.contains("V2"),
            "{shown}"
        );
    }
}
