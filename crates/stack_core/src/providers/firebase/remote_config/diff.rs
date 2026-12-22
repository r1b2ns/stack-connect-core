//! What changed from an older template to a newer one: facts only, the host
//! words them.

use super::model::{
    RemoteConfigConditionInfo, RemoteConfigParameterInfo, RemoteConfigTagColor,
    RemoteConfigValueContent, RemoteConfigValueType,
};
use super::text_change::RemoteConfigTextChange;

/// The differences between two versions (see [`crate::remote_config_diff`]).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteConfigDiff {
    /// By name.
    pub parameters: Vec<RemoteConfigParameterChange>,
    /// In the newer template's order, then the removed ones.
    pub conditions: Vec<RemoteConfigConditionChange>,
    /// `None` when the conditions both versions have kept their order.
    pub condition_order: Option<RemoteConfigConditionOrderChange>,
    /// By name.
    pub groups: Vec<RemoteConfigGroupChange>,
    /// Conditions with any change, a move included, each counted once.
    pub changed_condition_count: u32,
    /// Parameters, conditions and groups with a change; 0 when the core can
    /// describe none.
    pub change_count: u32,
    /// The JSON differs and nothing above says why: a field the core does not
    /// know. Never to be shown as "no changes".
    pub has_unrecognized_changes: bool,
}

/// Append only: both bindings encode a variant by its position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum RemoteConfigChangeKind {
    Added,
    Removed,
    Changed,
    /// Only its group changed.
    Moved,
    /// Only its name changed.
    Renamed,
}

/// A parameter that is not the same in both versions.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteConfigParameterChange {
    pub name: String,
    pub kind: RemoteConfigChangeKind,
    /// `None` for an added parameter.
    pub old: Option<RemoteConfigParameterInfo>,
    /// `None` for a removed parameter.
    pub new: Option<RemoteConfigParameterInfo>,
    /// Empty for an added or removed parameter: its whole content is new or
    /// gone.
    pub fields: Vec<RemoteConfigParameterField>,
}

/// One thing that changed in a parameter.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum RemoteConfigParameterField {
    Value {
        change: RemoteConfigValueChange,
    },
    Type {
        from: RemoteConfigValueType,
        to: RemoteConfigValueType,
    },
    Description {
        from: String,
        to: String,
    },
    /// `None`: outside every group.
    Group {
        from: Option<String>,
        to: Option<String>,
    },
}

/// The default value (`condition` is `None`) or a conditional one.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteConfigValueChange {
    /// The condition, by its newer name.
    pub condition: Option<String>,
    /// `None`: there was no value.
    pub old: Option<RemoteConfigValueContent>,
    /// `None`: there is no value any more.
    pub new: Option<RemoteConfigValueContent>,
    /// How to show it when both sides are texts.
    pub text: Option<RemoteConfigTextChange>,
}

/// A condition that is not the same in both versions.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteConfigConditionChange {
    /// Its name in the newer template (the older one's when removed).
    pub name: String,
    pub kind: RemoteConfigChangeKind,
    pub old: Option<RemoteConfigConditionInfo>,
    pub new: Option<RemoteConfigConditionInfo>,
    pub fields: Vec<RemoteConfigConditionField>,
}

/// One thing that changed in a condition.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum RemoteConfigConditionField {
    Name {
        from: String,
        to: String,
    },
    Expression {
        from: String,
        to: String,
    },
    Color {
        from: RemoteConfigTagColor,
        to: RemoteConfigTagColor,
    },
    Description {
        from: String,
        to: String,
    },
}

/// The first condition that matches wins, so their order is content.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RemoteConfigConditionOrderChange {
    /// Every condition's name in the older template's order (the newer name
    /// of a renamed one).
    pub before: Vec<String>,
    pub after: Vec<String>,
    /// The fewest conditions that moved, in the newer order.
    pub moved: Vec<RemoteConfigMovedCondition>,
    /// Parameters with values for two or more conditions whose relative order
    /// changed: another value may win now. By name.
    pub affected_parameters: Vec<String>,
}

/// A condition that moved: its priority in each whole list, from 1.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RemoteConfigMovedCondition {
    pub name: String,
    pub from: u32,
    pub to: u32,
}

/// A group added, removed or with another description.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RemoteConfigGroupChange {
    pub name: String,
    pub kind: RemoteConfigChangeKind,
    pub old_description: String,
    pub new_description: String,
}
