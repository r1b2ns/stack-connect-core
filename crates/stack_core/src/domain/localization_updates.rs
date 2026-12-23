//! Partial changes of the App Store localizations that can also empty an
//! attribute, which the calls taking one `Option<String>` per attribute cannot:
//! there `None` means "leave it".

use serde_json::{Map, Value};

/// What an update does to one attribute. An attribute without a change is not
/// sent, so App Store Connect keeps its value.
///
/// Append only (both bindings encode variants by position).
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum AttributeChange {
    /// Set the attribute to `value`, sent as it is.
    Set { value: String },
    /// Empty the attribute: it is sent as JSON `null`.
    Clear,
}

impl AttributeChange {
    /// The change of a caller that can only set: `None` leaves the attribute.
    pub(crate) fn set(value: Option<&str>) -> Option<Self> {
        value.map(|value| Self::Set {
            value: value.into(),
        })
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Set { value } => Value::String(value.clone()),
            Self::Clear => Value::Null,
        }
    }
}

/// The JSON:API attributes of the changes that are there.
fn attributes<const N: usize>(
    changes: [(&str, Option<&AttributeChange>); N],
) -> Map<String, Value> {
    changes
        .into_iter()
        .filter_map(|(key, change)| Some((key.to_string(), change?.to_json())))
        .collect()
}

/// A partial change of an App Store version localization
/// (`PATCH /v1/appStoreVersionLocalizations/{id}`): `None` leaves an attribute
/// as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct AppStoreLocalizationUpdate {
    #[uniffi(default = None)]
    pub description: Option<AttributeChange>,
    #[uniffi(default = None)]
    pub keywords: Option<AttributeChange>,
    #[uniffi(default = None)]
    pub promotional_text: Option<AttributeChange>,
    #[uniffi(default = None)]
    pub support_url: Option<AttributeChange>,
    #[uniffi(default = None)]
    pub marketing_url: Option<AttributeChange>,
    #[uniffi(default = None)]
    pub whats_new: Option<AttributeChange>,
}

impl AppStoreLocalizationUpdate {
    pub(crate) fn attributes(&self) -> Map<String, Value> {
        attributes([
            ("description", self.description.as_ref()),
            ("keywords", self.keywords.as_ref()),
            ("promotionalText", self.promotional_text.as_ref()),
            ("supportUrl", self.support_url.as_ref()),
            ("marketingUrl", self.marketing_url.as_ref()),
            ("whatsNew", self.whats_new.as_ref()),
        ])
    }
}

/// A partial change of the privacy attributes of an app-info localization
/// (`PATCH /v1/appInfoLocalizations/{id}`): `None` leaves an attribute as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct AppInfoLocalizationPrivacyUpdate {
    #[uniffi(default = None)]
    pub privacy_policy_url: Option<AttributeChange>,
    #[uniffi(default = None)]
    pub privacy_choices_url: Option<AttributeChange>,
    #[uniffi(default = None)]
    pub privacy_policy_text: Option<AttributeChange>,
}

impl AppInfoLocalizationPrivacyUpdate {
    pub(crate) fn attributes(&self) -> Map<String, Value> {
        attributes([
            ("privacyPolicyUrl", self.privacy_policy_url.as_ref()),
            ("privacyChoicesUrl", self.privacy_choices_url.as_ref()),
            ("privacyPolicyText", self.privacy_policy_text.as_ref()),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn set(value: &str) -> Option<AttributeChange> {
        AttributeChange::set(Some(value))
    }

    #[test]
    fn an_update_without_changes_sends_no_attribute() {
        assert!(AppStoreLocalizationUpdate::default()
            .attributes()
            .is_empty());
        assert!(AppInfoLocalizationPrivacyUpdate::default()
            .attributes()
            .is_empty());
        assert_eq!(AttributeChange::set(None), None);
    }

    #[test]
    fn every_version_attribute_has_its_own_name() {
        let update = AppStoreLocalizationUpdate {
            description: set("a"),
            keywords: set("b"),
            promotional_text: set("c"),
            support_url: set("d"),
            marketing_url: set("e"),
            whats_new: set("f"),
        };
        assert_eq!(
            Value::Object(update.attributes()),
            json!({
                "description": "a", "keywords": "b", "promotionalText": "c",
                "supportUrl": "d", "marketingUrl": "e", "whatsNew": "f"
            })
        );
    }

    #[test]
    fn every_privacy_attribute_has_its_own_name() {
        let update = AppInfoLocalizationPrivacyUpdate {
            privacy_policy_url: set("a"),
            privacy_choices_url: set("b"),
            privacy_policy_text: set("c"),
        };
        assert_eq!(
            Value::Object(update.attributes()),
            json!({
                "privacyPolicyUrl": "a", "privacyChoicesUrl": "b", "privacyPolicyText": "c"
            })
        );
    }

    #[test]
    fn a_clear_is_null_and_an_empty_text_stays_a_text() {
        let update = AppStoreLocalizationUpdate {
            support_url: Some(AttributeChange::Clear),
            promotional_text: set(""),
            ..Default::default()
        };
        assert_eq!(
            Value::Object(update.attributes()),
            json!({ "supportUrl": null, "promotionalText": "" })
        );
    }
}
