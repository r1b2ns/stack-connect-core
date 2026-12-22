//! The Remote Config template as the host edits it.
//!
//! Every record keeps the JSON members the core does not know in
//! `extra_json`, so a template read, edited and published again loses
//! nothing Google may have added since. Hosts carry `extra_json` along
//! unchanged (`copy(...)` in Kotlin does) and leave it empty for what they
//! create.

use std::collections::HashMap;

use super::version::RemoteConfigVersionInfo;

/// A whole Remote Config template.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteConfigTemplateInfo {
    /// In evaluation order: the first condition that matches wins.
    pub conditions: Vec<RemoteConfigConditionInfo>,
    /// Every parameter by name, those inside groups included. A name found
    /// both outside and inside a group is listed once, as outside.
    pub parameters: Vec<RemoteConfigParameterInfo>,
    /// Every group by name, empty ones included.
    pub groups: Vec<RemoteConfigGroupInfo>,
    /// The version Google read or stored. Never published.
    pub version: Option<RemoteConfigVersionInfo>,
    /// Unknown members of the template, as a JSON object.
    #[uniffi(default = None)]
    pub extra_json: Option<String>,
}

/// A template as read or published, with what a later publish needs.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteConfigRevision {
    pub template: RemoteConfigTemplateInfo,
    /// Identifies this state of the template. `None` when Google sent none:
    /// the template can then be shown but not published.
    pub etag: Option<String>,
}

/// A named expression over the app instance.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RemoteConfigConditionInfo {
    pub name: String,
    pub expression: Option<String>,
    pub tag_color: Option<RemoteConfigTagColor>,
    pub description: Option<String>,
    /// Unknown members of the condition, as a JSON object.
    #[uniffi(default = None)]
    pub extra_json: Option<String>,
}

/// A condition's color in the console.
///
/// Append only: both bindings encode a variant by its position.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum RemoteConfigTagColor {
    Unspecified,
    Blue,
    Brown,
    Cyan,
    DeepOrange,
    Green,
    Indigo,
    Lime,
    Orange,
    Pink,
    Purple,
    Teal,
    /// A color added to the API later, as the API names it.
    Unknown {
        raw: String,
    },
}

const TAG_COLORS: [(RemoteConfigTagColor, &str); 12] = [
    (
        RemoteConfigTagColor::Unspecified,
        "CONDITION_DISPLAY_COLOR_UNSPECIFIED",
    ),
    (RemoteConfigTagColor::Blue, "BLUE"),
    (RemoteConfigTagColor::Brown, "BROWN"),
    (RemoteConfigTagColor::Cyan, "CYAN"),
    (RemoteConfigTagColor::DeepOrange, "DEEP_ORANGE"),
    (RemoteConfigTagColor::Green, "GREEN"),
    (RemoteConfigTagColor::Indigo, "INDIGO"),
    (RemoteConfigTagColor::Lime, "LIME"),
    (RemoteConfigTagColor::Orange, "ORANGE"),
    (RemoteConfigTagColor::Pink, "PINK"),
    (RemoteConfigTagColor::Purple, "PURPLE"),
    (RemoteConfigTagColor::Teal, "TEAL"),
];

impl RemoteConfigTagColor {
    pub(super) fn from_raw(raw: String) -> Self {
        TAG_COLORS
            .into_iter()
            .find(|(_, known)| *known == raw)
            .map_or(Self::Unknown { raw }, |(color, _)| color)
    }

    pub(super) fn raw(&self) -> &str {
        match self {
            Self::Unknown { raw } => raw,
            known => TAG_COLORS
                .iter()
                .find(|(color, _)| color == known)
                .map_or("", |(_, raw)| raw),
        }
    }
}

/// A parameter and where it lives.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteConfigParameterInfo {
    pub name: String,
    /// The group that owns it; `None` outside every group.
    pub group: Option<String>,
    pub default_value: Option<RemoteConfigValueInfo>,
    /// The values by condition name.
    pub conditional_values: HashMap<String, RemoteConfigValueInfo>,
    pub description: Option<String>,
    /// `None` when the template sets none; Remote Config reads it as text.
    pub value_type: Option<RemoteConfigValueType>,
    /// Unknown members of the parameter, as a JSON object.
    #[uniffi(default = None)]
    pub extra_json: Option<String>,
}

/// A parameter's data type.
///
/// Append only: both bindings encode a variant by its position.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum RemoteConfigValueType {
    /// `STRING`.
    Text,
    Number,
    Boolean,
    Json,
    /// A type added to the API later (or the unspecified one), as the API
    /// names it.
    Unknown {
        raw: String,
    },
}

/// The API's name for "no type", which Remote Config reads as text.
pub(super) const UNSPECIFIED_VALUE_TYPE: &str = "PARAMETER_VALUE_TYPE_UNSPECIFIED";

impl RemoteConfigValueType {
    pub(super) fn from_raw(raw: String) -> Self {
        match raw.as_str() {
            "STRING" => Self::Text,
            "NUMBER" => Self::Number,
            "BOOLEAN" => Self::Boolean,
            "JSON" => Self::Json,
            _ => Self::Unknown { raw },
        }
    }

    pub(super) fn raw(&self) -> &str {
        match self {
            Self::Text => "STRING",
            Self::Number => "NUMBER",
            Self::Boolean => "BOOLEAN",
            Self::Json => "JSON",
            Self::Unknown { raw } => raw,
        }
    }

    /// The type users see: a missing or unspecified one is text.
    pub(super) fn normalized(value_type: Option<&Self>) -> Self {
        match value_type {
            None => Self::Text,
            Some(Self::Unknown { raw }) if raw == UNSPECIFIED_VALUE_TYPE => Self::Text,
            Some(known) => known.clone(),
        }
    }
}

/// A default or conditional value.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteConfigValueInfo {
    pub content: RemoteConfigValueContent,
    /// Unknown members of the value, as a JSON object.
    #[uniffi(default = None)]
    pub extra_json: Option<String>,
}

/// What a value is. The rollout, personalization and experiment ones are
/// managed in the Firebase console: the host only carries them, and `json` is
/// what is published for them, exactly as it was read.
///
/// Append only: both bindings encode a variant by its position.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum RemoteConfigValueContent {
    /// A value, always as text whatever the parameter's type.
    Text { value: String },
    /// The app uses its own default.
    InAppDefault,
    /// A value being rolled out to a percentage of the users.
    Rollout {
        rollout_id: Option<String>,
        value: Option<String>,
        percent: Option<f64>,
        json: String,
    },
    /// A value picked per user.
    Personalization {
        personalization_id: Option<String>,
        json: String,
    },
    /// A value served by an A/B test.
    Experiment {
        experiment_id: Option<String>,
        variants: Vec<RemoteConfigVariantInfo>,
        /// Share of the users the experiment runs on.
        exposure_percent: Option<f64>,
        json: String,
    },
    /// The value is there but says nothing the core knows.
    Empty,
}

impl RemoteConfigValueContent {
    /// The same content for the users: ignores the wire text of a managed
    /// value, whose unknown fields nobody could be shown.
    pub(super) fn is_same(&self, other: &Self) -> bool {
        self.without_json() == other.without_json()
    }

    fn without_json(&self) -> Self {
        let mut content = self.clone();
        match &mut content {
            Self::Rollout { json, .. }
            | Self::Personalization { json, .. }
            | Self::Experiment { json, .. } => json.clear(),
            Self::Text { .. } | Self::InAppDefault | Self::Empty => {}
        }
        content
    }
}

/// One variant of an experiment.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RemoteConfigVariantInfo {
    pub variant_id: Option<String>,
    pub value: Option<String>,
    /// The variant keeps the current value.
    pub no_change: Option<bool>,
}

/// A parameter group, without its parameters (each names its own group).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RemoteConfigGroupInfo {
    pub name: String,
    pub description: Option<String>,
    /// Unknown members of the group, as a JSON object.
    #[uniffi(default = None)]
    pub extra_json: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_and_types_round_trip_unknown_ones_included() {
        for raw in TAG_COLORS.iter().map(|(_, raw)| *raw).chain(["MAGENTA"]) {
            assert_eq!(RemoteConfigTagColor::from_raw(raw.into()).raw(), raw);
        }
        for raw in [
            "STRING",
            "NUMBER",
            "BOOLEAN",
            "JSON",
            UNSPECIFIED_VALUE_TYPE,
            "COLOR",
        ] {
            assert_eq!(RemoteConfigValueType::from_raw(raw.into()).raw(), raw);
        }
    }

    #[test]
    fn a_missing_or_unspecified_type_is_text() {
        let unspecified = RemoteConfigValueType::from_raw(UNSPECIFIED_VALUE_TYPE.into());
        for value_type in [None, Some(&unspecified), Some(&RemoteConfigValueType::Text)] {
            assert_eq!(
                RemoteConfigValueType::normalized(value_type),
                RemoteConfigValueType::Text
            );
        }
        let unknown = RemoteConfigValueType::from_raw("COLOR".into());
        assert_eq!(RemoteConfigValueType::normalized(Some(&unknown)), unknown);
    }
}
