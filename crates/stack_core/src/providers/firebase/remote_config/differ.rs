//! Compares two versions of a template, always from the older to the newer.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::diff::{
    RemoteConfigChangeKind, RemoteConfigConditionChange, RemoteConfigConditionField,
    RemoteConfigConditionOrderChange, RemoteConfigDiff, RemoteConfigGroupChange,
    RemoteConfigMovedCondition, RemoteConfigParameterChange, RemoteConfigParameterField,
    RemoteConfigValueChange,
};
use super::model::{
    RemoteConfigConditionInfo, RemoteConfigParameterInfo, RemoteConfigTagColor,
    RemoteConfigTemplateInfo, RemoteConfigValueContent, RemoteConfigValueInfo,
    RemoteConfigValueType,
};
use super::snapshot::RemoteConfigSnapshotInfo;
use super::text_change::remote_config_text_change;

/// What changed from `old` to `new`, where `old` is the older version (see
/// [`crate::is_remote_config_version_older`]). Pure, but a template can hold
/// thousands of parameters: call it off the main thread.
#[uniffi::export]
pub fn remote_config_diff(
    old: &RemoteConfigSnapshotInfo,
    new: &RemoteConfigSnapshotInfo,
) -> RemoteConfigDiff {
    let mut diff = diff_templates(&old.template, &new.template);
    diff.has_unrecognized_changes = diff.change_count == 0 && old.raw_json != new.raw_json;
    diff
}

fn diff_templates(
    old: &RemoteConfigTemplateInfo,
    new: &RemoteConfigTemplateInfo,
) -> RemoteConfigDiff {
    let pairing = ConditionPairing::new(&old.conditions, &new.conditions);
    let parameters = parameter_changes(old, new, &pairing);
    let conditions = pairing.changes();
    let condition_order = pairing.order_change(new);
    let groups = group_changes(old, new);

    let moved = condition_order.iter().flat_map(|order| &order.moved);
    let changed_conditions: HashSet<&str> = conditions
        .iter()
        .map(|change| change.name.as_str())
        .chain(moved.map(|moved| moved.name.as_str()))
        .collect();
    let changed_condition_count = count(changed_conditions.len());
    RemoteConfigDiff {
        changed_condition_count,
        change_count: count(parameters.len())
            .saturating_add(changed_condition_count)
            .saturating_add(count(groups.len())),
        parameters,
        conditions,
        condition_order,
        groups,
        has_unrecognized_changes: false,
    }
}

// ---- parameters ------------------------------------------------------------

fn parameter_changes(
    old: &RemoteConfigTemplateInfo,
    new: &RemoteConfigTemplateInfo,
    pairing: &ConditionPairing<'_>,
) -> Vec<RemoteConfigParameterChange> {
    let before: BTreeMap<&str, RemoteConfigParameterInfo> = old
        .parameters
        .iter()
        .map(|parameter| (parameter.name.as_str(), pairing.renamed_values(parameter)))
        .collect();
    let after: BTreeMap<&str, &RemoteConfigParameterInfo> = new
        .parameters
        .iter()
        .map(|p| (p.name.as_str(), p))
        .collect();

    let names: BTreeSet<&str> = before.keys().chain(after.keys()).copied().collect();
    names
        .into_iter()
        .filter_map(|name| {
            let (old, new) = (before.get(name), after.get(name).copied());
            let (kind, fields) = match (old, new) {
                (Some(old), Some(new)) => {
                    let fields = parameter_fields(old, new, pairing);
                    let is_move = fields
                        .iter()
                        .all(|field| matches!(field, RemoteConfigParameterField::Group { .. }));
                    match (fields.is_empty(), is_move) {
                        // Nothing the user would see.
                        (true, _) => return None,
                        (false, true) => (RemoteConfigChangeKind::Moved, fields),
                        (false, false) => (RemoteConfigChangeKind::Changed, fields),
                    }
                }
                (None, _) => (RemoteConfigChangeKind::Added, Vec::new()),
                (_, None) => (RemoteConfigChangeKind::Removed, Vec::new()),
            };
            Some(RemoteConfigParameterChange {
                name: name.to_string(),
                kind,
                old: old.cloned(),
                new: new.cloned(),
                fields,
            })
        })
        .collect()
}

/// The differences between two parameters of the same name: the default
/// value, the conditional ones in the newer condition order, then
/// description, type and group.
fn parameter_fields(
    old: &RemoteConfigParameterInfo,
    new: &RemoteConfigParameterInfo,
    pairing: &ConditionPairing<'_>,
) -> Vec<RemoteConfigParameterField> {
    let old_type = RemoteConfigValueType::normalized(old.value_type.as_ref());
    let new_type = RemoteConfigValueType::normalized(new.value_type.as_ref());
    let is_json = [&old_type, &new_type].contains(&&RemoteConfigValueType::Json);
    let mut fields = Vec::new();

    fields.extend(value_change(
        None,
        old.default_value.as_ref(),
        new.default_value.as_ref(),
        is_json,
    ));
    let conditions = old
        .conditional_values
        .keys()
        .chain(new.conditional_values.keys());
    for condition in pairing.sorted(conditions.map(String::as_str)) {
        fields.extend(value_change(
            Some(condition),
            old.conditional_values.get(condition),
            new.conditional_values.get(condition),
            is_json,
        ));
    }
    if let Some((from, to)) = text_change(old.description.as_ref(), new.description.as_ref()) {
        fields.push(RemoteConfigParameterField::Description { from, to });
    }
    if old_type != new_type {
        fields.push(RemoteConfigParameterField::Type {
            from: old_type,
            to: new_type,
        });
    }
    if old.group != new.group {
        fields.push(RemoteConfigParameterField::Group {
            from: old.group.clone(),
            to: new.group.clone(),
        });
    }
    fields
}

fn value_change(
    condition: Option<&str>,
    old: Option<&RemoteConfigValueInfo>,
    new: Option<&RemoteConfigValueInfo>,
    is_json: bool,
) -> Option<RemoteConfigParameterField> {
    // A value that says nothing is no value.
    let content = |value: Option<&RemoteConfigValueInfo>| {
        value
            .map(|value| value.content.clone())
            .filter(|content| *content != RemoteConfigValueContent::Empty)
    };
    let (old, new) = (content(old), content(new));
    let is_same = match (&old, &new) {
        (Some(old), Some(new)) => old.is_same(new),
        (old, new) => old.is_none() && new.is_none(),
    };
    if is_same {
        return None;
    }
    let text = match (&old, &new) {
        (
            Some(RemoteConfigValueContent::Text { value: old }),
            Some(RemoteConfigValueContent::Text { value: new }),
        ) => Some(remote_config_text_change(old, new, is_json)),
        _ => None,
    };
    Some(RemoteConfigParameterField::Value {
        change: RemoteConfigValueChange {
            condition: condition.map(str::to_string),
            old,
            new,
            text,
        },
    })
}

/// Both texts when they differ; a missing one is empty.
fn text_change(old: Option<&String>, new: Option<&String>) -> Option<(String, String)> {
    let (old, new) = (
        old.cloned().unwrap_or_default(),
        new.cloned().unwrap_or_default(),
    );
    (old != new).then_some((old, new))
}

// ---- groups ----------------------------------------------------------------

fn group_changes(
    old: &RemoteConfigTemplateInfo,
    new: &RemoteConfigTemplateInfo,
) -> Vec<RemoteConfigGroupChange> {
    fn descriptions(template: &RemoteConfigTemplateInfo) -> BTreeMap<&str, &str> {
        template
            .groups
            .iter()
            .map(|g| (g.name.as_str(), g.description.as_deref().unwrap_or("")))
            .collect()
    }
    let (before, after) = (descriptions(old), descriptions(new));
    let names: BTreeSet<&str> = before.keys().chain(after.keys()).copied().collect();
    names
        .into_iter()
        .filter_map(|name| {
            let (old, new) = (before.get(name), after.get(name));
            let kind = match (old, new) {
                (None, _) => RemoteConfigChangeKind::Added,
                (_, None) => RemoteConfigChangeKind::Removed,
                (Some(old), Some(new)) if old != new => RemoteConfigChangeKind::Changed,
                _ => return None,
            };
            Some(RemoteConfigGroupChange {
                name: name.to_string(),
                kind,
                old_description: old.copied().unwrap_or("").to_string(),
                new_description: new.copied().unwrap_or("").to_string(),
            })
        })
        .collect()
}

// ---- conditions ------------------------------------------------------------

/// Which condition of the newer template is which of the older one: by name,
/// or a rename.
struct ConditionPairing<'a> {
    old: &'a [RemoteConfigConditionInfo],
    new: &'a [RemoteConfigConditionInfo],
    /// Old name → new name, for the renamed conditions only.
    new_names: HashMap<&'a str, &'a str>,
    old_by_new_name: HashMap<&'a str, &'a RemoteConfigConditionInfo>,
    new_positions: HashMap<&'a str, usize>,
}

impl<'a> ConditionPairing<'a> {
    fn new(old: &'a [RemoteConfigConditionInfo], new: &'a [RemoteConfigConditionInfo]) -> Self {
        // A rename: one removed and one added condition with the same
        // expression, and no other candidate on either side.
        let removed = by_expression(old, new);
        let added = by_expression(new, old);
        let new_names: HashMap<&str, &str> = removed
            .into_iter()
            .filter_map(|(expression, names)| {
                match (names.as_slice(), added.get(expression)?.as_slice()) {
                    ([from], [to]) => Some((*from, *to)),
                    _ => None,
                }
            })
            .collect();

        let mut old_by_new_name = HashMap::new();
        for condition in old {
            let name = new_name(&new_names, &condition.name);
            old_by_new_name.entry(name).or_insert(condition);
        }
        Self {
            old,
            new,
            old_by_new_name,
            new_positions: positions(new.iter().map(|c| c.name.as_str())),
            new_names,
        }
    }

    /// `parameter` with its values under the conditions' newer names: a
    /// renamed condition is still the same one for its values.
    fn renamed_values(&self, parameter: &RemoteConfigParameterInfo) -> RemoteConfigParameterInfo {
        let mut parameter = parameter.clone();
        if parameter
            .conditional_values
            .keys()
            .any(|name| self.new_names.contains_key(name.as_str()))
        {
            parameter.conditional_values = parameter
                .conditional_values
                .into_iter()
                .map(|(name, value)| (new_name(&self.new_names, &name).to_string(), value))
                .collect();
        }
        parameter
    }

    /// `names` once each, in the newer template's order, then the ones it
    /// does not have by name.
    fn sorted<'n>(&self, names: impl Iterator<Item = &'n str>) -> Vec<&'n str> {
        let unique: BTreeSet<(usize, &str)> = names
            .map(|name| {
                let position = self.new_positions.get(name).copied();
                (position.unwrap_or(usize::MAX), name)
            })
            .collect();
        unique.into_iter().map(|(_, name)| name).collect()
    }

    fn changes(&self) -> Vec<RemoteConfigConditionChange> {
        let current = self.new.iter().filter_map(|condition| {
            let old = self.old_by_new_name.get(condition.name.as_str()).copied();
            let (kind, fields) = match old {
                None => (RemoteConfigChangeKind::Added, Vec::new()),
                Some(old) => {
                    let fields = condition_fields(old, condition);
                    let is_rename = fields
                        .iter()
                        .all(|field| matches!(field, RemoteConfigConditionField::Name { .. }));
                    match (fields.is_empty(), is_rename) {
                        (true, _) => return None,
                        (false, true) => (RemoteConfigChangeKind::Renamed, fields),
                        (false, false) => (RemoteConfigChangeKind::Changed, fields),
                    }
                }
            };
            Some(RemoteConfigConditionChange {
                name: condition.name.clone(),
                kind,
                old: old.cloned(),
                new: Some(condition.clone()),
                fields,
            })
        });
        let removed = self
            .old
            .iter()
            .filter(|condition| {
                !self
                    .new_positions
                    .contains_key(new_name(&self.new_names, &condition.name))
            })
            .map(|condition| RemoteConfigConditionChange {
                name: condition.name.clone(),
                kind: RemoteConfigChangeKind::Removed,
                old: Some(condition.clone()),
                new: None,
                fields: Vec::new(),
            });
        current.chain(removed).collect()
    }

    fn order_change(
        &self,
        new: &RemoteConfigTemplateInfo,
    ) -> Option<RemoteConfigConditionOrderChange> {
        let before: Vec<&str> = self
            .old
            .iter()
            .map(|condition| new_name(&self.new_names, &condition.name))
            .collect();
        let old_positions = positions(before.iter().copied());
        let position = |positions: &HashMap<&str, usize>, name: &str| positions.get(name).copied();

        // Only the conditions on both sides: adding or removing one moves
        // nothing.
        let shared: Vec<(&str, usize)> = self
            .new
            .iter()
            .filter_map(|c| Some((c.name.as_str(), position(&old_positions, &c.name)?)))
            .collect();
        let old_order: Vec<usize> = shared.iter().map(|(_, old)| *old).collect();
        let kept: HashSet<usize> = longest_increasing_subsequence(&old_order)
            .into_iter()
            .collect();
        let moved: Vec<RemoteConfigMovedCondition> = shared
            .iter()
            .enumerate()
            .filter(|(index, _)| !kept.contains(index))
            .map(|(_, (name, old))| RemoteConfigMovedCondition {
                name: (*name).to_string(),
                from: count(old + 1),
                to: count(position(&self.new_positions, name).unwrap_or(0) + 1),
            })
            .collect();
        if moved.is_empty() {
            return None;
        }

        let is_affected = |parameter: &&RemoteConfigParameterInfo| {
            let old_order: Vec<usize> = self
                .sorted(parameter.conditional_values.keys().map(String::as_str))
                .into_iter()
                .filter(|name| self.new_positions.contains_key(name))
                .filter_map(|name| position(&old_positions, name))
                .collect();
            !old_order.is_sorted()
        };
        Some(RemoteConfigConditionOrderChange {
            before: before.into_iter().map(str::to_string).collect(),
            after: self.new.iter().map(|c| c.name.clone()).collect(),
            moved,
            affected_parameters: new
                .parameters
                .iter()
                .filter(is_affected)
                .map(|parameter| parameter.name.clone())
                .collect(),
        })
    }
}

/// The names of the `conditions` that `others` lacks, by expression.
fn by_expression<'a>(
    conditions: &'a [RemoteConfigConditionInfo],
    others: &[RemoteConfigConditionInfo],
) -> HashMap<&'a str, Vec<&'a str>> {
    let known: HashSet<&str> = others.iter().map(|c| c.name.as_str()).collect();
    let mut result: HashMap<&str, Vec<&str>> = HashMap::new();
    for condition in conditions {
        if !known.contains(condition.name.as_str()) {
            result
                .entry(condition.expression.as_deref().unwrap_or(""))
                .or_default()
                .push(&condition.name);
        }
    }
    result
}

fn new_name<'n>(new_names: &HashMap<&str, &'n str>, name: &'n str) -> &'n str {
    new_names.get(name).copied().unwrap_or(name)
}

/// The first position of each name.
fn positions<'n>(names: impl Iterator<Item = &'n str>) -> HashMap<&'n str, usize> {
    let mut positions = HashMap::new();
    for (position, name) in names.enumerate() {
        positions.entry(name).or_insert(position);
    }
    positions
}

fn condition_fields(
    old: &RemoteConfigConditionInfo,
    new: &RemoteConfigConditionInfo,
) -> Vec<RemoteConfigConditionField> {
    let mut fields = Vec::new();
    if old.name != new.name {
        fields.push(RemoteConfigConditionField::Name {
            from: old.name.clone(),
            to: new.name.clone(),
        });
    }
    if let Some((from, to)) = text_change(old.expression.as_ref(), new.expression.as_ref()) {
        fields.push(RemoteConfigConditionField::Expression { from, to });
    }
    let color = |condition: &RemoteConfigConditionInfo| {
        condition
            .tag_color
            .clone()
            .unwrap_or(RemoteConfigTagColor::Unspecified)
    };
    let (from, to) = (color(old), color(new));
    if from != to {
        fields.push(RemoteConfigConditionField::Color { from, to });
    }
    if let Some((from, to)) = text_change(old.description.as_ref(), new.description.as_ref()) {
        fields.push(RemoteConfigConditionField::Description { from, to });
    }
    fields
}

/// The positions in `values` (distinct numbers) of one longest increasing
/// subsequence: the items that kept their relative order, so the ones left
/// out are the fewest that moved.
fn longest_increasing_subsequence(values: &[usize]) -> Vec<usize> {
    // tails[n]: position and value of the smallest end of an increasing
    // subsequence of length n + 1.
    let mut tails: Vec<(usize, usize)> = Vec::new();
    let mut previous: Vec<Option<usize>> = Vec::with_capacity(values.len());
    for (position, value) in values.iter().copied().enumerate() {
        let length = tails.partition_point(|(_, tail)| *tail < value);
        previous.push(
            length
                .checked_sub(1)
                .and_then(|shorter| tails.get(shorter))
                .map(|(position, _)| *position),
        );
        match tails.get_mut(length) {
            Some(tail) => *tail = (position, value),
            None => tails.push((position, value)),
        }
    }
    let mut result: Vec<usize> =
        std::iter::successors(tails.last().map(|(position, _)| *position), |position| {
            previous.get(*position).copied().flatten()
        })
        .collect();
    result.reverse();
    result
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    //! The iOS app's `RemoteConfigDifferTests`, rule by rule.

    use super::super::snapshot::testing::snapshot;
    use super::super::text_change::RemoteConfigTextChange;
    use super::*;
    use RemoteConfigChangeKind as Kind;

    fn diff(old: &str, new: &str) -> RemoteConfigDiff {
        remote_config_diff(&snapshot("1", old), &snapshot("2", new))
    }

    /// The diff of one parameter "p", given each side's JSON.
    fn parameter_diff(old: &str, new: &str) -> RemoteConfigDiff {
        let template = |json| format!(r#"{{"parameters": {{"p": {json}}}}}"#);
        diff(&template(old), &template(new))
    }

    fn text(value: &str) -> Option<RemoteConfigValueContent> {
        Some(RemoteConfigValueContent::Text {
            value: value.into(),
        })
    }

    fn value_field(
        condition: Option<&str>,
        old: Option<RemoteConfigValueContent>,
        new: Option<RemoteConfigValueContent>,
        text: Option<RemoteConfigTextChange>,
    ) -> RemoteConfigParameterField {
        RemoteConfigParameterField::Value {
            change: RemoteConfigValueChange {
                condition: condition.map(str::to_string),
                old,
                new,
                text,
            },
        }
    }

    fn kinds(diff: &RemoteConfigDiff) -> Vec<Kind> {
        diff.conditions.iter().map(|change| change.kind).collect()
    }

    /// One condition per letter, and "p" with a value for each of `values`.
    fn conditions(names: &str, values: &[&str]) -> String {
        let list: Vec<String> = names
            .chars()
            .map(|name| {
                format!(
                    r#"{{"name": "{name}", "expression": "is {}"}}"#,
                    name.to_lowercase()
                )
            })
            .collect();
        let values: Vec<String> = values
            .iter()
            .map(|name| format!(r#""{name}": {{"value": "{name}"}}"#))
            .collect();
        format!(
            r#"{{"conditions": [{}], "parameters": {{"p": {{"conditionalValues": {{{}}}}}}}}}"#,
            list.join(","),
            values.join(",")
        )
    }

    #[test]
    fn identical_and_empty_templates_have_no_change() {
        let json = r#"{"conditions": [{"name": "A", "expression": "true"}], "parameters": {"p": {"defaultValue": {"value": "1"}}}}"#;
        let empty = r#"{"conditions": [], "parameters": {}, "parameterGroups": {}}"#;
        for (old, new) in [(json, json), ("{}", "{}"), ("{}", empty)] {
            let diff = diff(old, new);
            assert_eq!(diff.change_count, 0);
            assert!(!diff.has_unrecognized_changes);
        }
    }

    #[test]
    fn the_version_itself_and_repeated_defaults_are_not_changes() {
        let diff = diff(
            r#"{"version": {"versionNumber": "1"}, "conditions": [{"name": "A", "expression": "true"}],
                "parameterGroups": {"G": {"parameters": {"q": {"defaultValue": {"value": "1"}}}}},
                "parameters": {"version": {"defaultValue": {"value": "1"}}}}"#,
            r#"{"version": {"versionNumber": "2"},
                "parameters": {"version": {"valueType": "STRING", "description": "", "conditionalValues": {}, "defaultValue": {"value": "1"}}},
                "parameterGroups": {"G": {"description": "", "parameters": {"q": {"valueType": "PARAMETER_VALUE_TYPE_UNSPECIFIED", "defaultValue": {"value": "1"}}}}},
                "conditions": [{"expression": "true", "name": "A", "tagColor": "CONDITION_DISPLAY_COLOR_UNSPECIFIED"}]}"#,
        );
        assert_eq!(diff.change_count, 0);
        assert!(!diff.has_unrecognized_changes);
    }

    #[test]
    fn a_field_the_core_does_not_know_is_never_no_changes() {
        let known = r#"{"defaultValue": {"value": "1"}}"#;
        for other in [
            r#"{"defaultValue": {"value": "1"}, "audienceLock": true}"#,
            r#"{"defaultValue": {"value": "1", "futureValue": {"id": "x"}}}"#,
        ] {
            let diff = parameter_diff(known, other);
            assert_eq!(diff.change_count, 0);
            assert!(diff.has_unrecognized_changes);
        }
        for (old, new) in [
            (r#"{"futureSection": [1]}"#, r#"{"futureSection": [2]}"#),
            // A parameter named like the version is content.
            (
                r#"{"parameters": {"version": {"x": 1}}}"#,
                r#"{"parameters": {"version": {"x": 2}}}"#,
            ),
        ] {
            assert!(diff(old, new).has_unrecognized_changes);
        }
        let described = parameter_diff(
            r#"{"defaultValue": {"value": "1"}, "future": 1}"#,
            r#"{"defaultValue": {"value": "2"}, "future": 2}"#,
        );
        assert_eq!(described.parameters.len(), 1);
        assert!(!described.has_unrecognized_changes);
    }

    #[test]
    fn a_managed_values_unknown_field_is_not_shown_as_a_value_change() {
        let rollout = |extra: &str| {
            format!(r#"{{"defaultValue": {{"rolloutValue": {{"rolloutId": "r"{extra}}}}}}}"#)
        };
        let diff = parameter_diff(&rollout(""), &rollout(r#", "seed": 1"#));
        assert!(diff.parameters.is_empty());
        assert!(diff.has_unrecognized_changes);
    }

    #[test]
    fn added_and_removed_carry_the_whole_content_and_a_rename_is_both() {
        let diff = diff(
            r#"{"parameters": {"old_name": {"defaultValue": {"value": "false"}}}}"#,
            r#"{"parameterGroups": {"Maps": {"parameters": {"new_name": {"defaultValue": {"value": "false"}, "valueType": "BOOLEAN"}}}}}"#,
        );
        let listed: Vec<(&str, Kind)> = diff
            .parameters
            .iter()
            .map(|change| (change.name.as_str(), change.kind))
            .collect();
        assert_eq!(
            listed,
            [("new_name", Kind::Added), ("old_name", Kind::Removed)]
        );
        assert!(diff.parameters[0].old.is_none() && diff.parameters[1].new.is_none());
        let added = diff.parameters[0].new.as_ref().unwrap();
        assert_eq!(added.group.as_deref(), Some("Maps"));
        assert_eq!(added.value_type, Some(RemoteConfigValueType::Boolean));
        assert!(diff.parameters.iter().all(|c| c.fields.is_empty()));
    }

    #[test]
    fn default_values_change_by_kind_and_content() {
        let rollout =
            |percent| format!(r#"{{"rolloutValue": {{"rolloutId": "r", "percent": {percent}}}}}"#);
        let content = |json: &str| {
            snapshot(
                "1",
                &format!(r#"{{"parameters": {{"p": {{"defaultValue": {json}}}}}}}"#),
            )
            .template
            .parameters[0]
                .default_value
                .clone()
                .map(|value| value.content)
        };
        for (old, new) in [
            (r#"{"value": "1"}"#, r#"{"value": "2"}"#),
            (r#"{"value": ""}"#, r#"{"useInAppDefault": true}"#),
            (r#"{"useInAppDefault": true}"#, r#"{"value": "1"}"#),
            (r#"{"value": "1"}"#, &rollout(10)),
            (&rollout(10), &rollout(50)),
            (
                r#"{"personalizationValue": {"personalizationId": "p"}}"#,
                r#"{"experimentValue": {"experimentId": "e"}}"#,
            ),
        ] {
            let default = |json: &str| format!(r#"{{"defaultValue": {json}}}"#);
            let diff = parameter_diff(&default(old), &default(new));
            let RemoteConfigParameterField::Value { change } = &diff.parameters[0].fields[0] else {
                panic!("{old} -> {new}");
            };
            assert_eq!(change.condition, None);
            assert_eq!(change.old, content(old));
            assert_eq!(change.new, content(new));
            assert_eq!(change.text.is_some(), new.contains(r#""2""#));
        }
        for same in [
            r#"{"defaultValue": {"value": "1", "useInAppDefault": false}}"#,
            r#"{"defaultValue": {"value": "1"}}"#,
        ] {
            let diff = parameter_diff(r#"{"defaultValue": {"value": "1"}}"#, same);
            assert_eq!(diff.change_count, 0);
        }
        // No default value is not an empty one.
        let removed = parameter_diff(r#"{"defaultValue": {"value": ""}}"#, "{}");
        assert_eq!(
            removed.parameters[0].fields,
            [value_field(None, text(""), None, None)]
        );
    }

    #[test]
    fn conditional_values_follow_the_newer_condition_order() {
        let template = |values: &str| {
            format!(
                r#"{{"conditions": [{{"name": "Z", "expression": "1"}}, {{"name": "A", "expression": "2"}}],
                     "parameters": {{"p": {{"conditionalValues": {{{values}}}}}}}}}"#
            )
        };
        let diff = diff(
            &template(r#""A": {"value": "1"}, "Gone": {"value": "x"}"#),
            &template(r#""A": {"value": "2"}, "Z": {"useInAppDefault": true}"#),
        );
        assert_eq!(
            diff.parameters[0].fields,
            [
                value_field(
                    Some("Z"),
                    None,
                    Some(RemoteConfigValueContent::InAppDefault),
                    None
                ),
                value_field(
                    Some("A"),
                    text("1"),
                    text("2"),
                    Some(RemoteConfigTextChange::Short)
                ),
                value_field(Some("Gone"), text("x"), None, None),
            ]
        );
    }

    #[test]
    fn type_and_description_are_normalized() {
        assert_eq!(
            parameter_diff("{}", r#"{"valueType": "STRING", "description": ""}"#).change_count,
            0
        );
        let diff = parameter_diff(
            r#"{"description": "Old"}"#,
            r#"{"valueType": "JSON", "description": "New"}"#,
        );
        assert_eq!(diff.parameters[0].kind, Kind::Changed);
        assert_eq!(
            diff.parameters[0].fields,
            [
                RemoteConfigParameterField::Description {
                    from: "Old".into(),
                    to: "New".into()
                },
                RemoteConfigParameterField::Type {
                    from: RemoteConfigValueType::Text,
                    to: RemoteConfigValueType::Json
                }
            ]
        );
    }

    #[test]
    fn a_parameter_that_only_changed_group_moved() {
        let template = |group: Option<&str>, value: &str| {
            let parameter = format!(r#"{{"p": {{"defaultValue": {{"value": "{value}"}}}}}}"#);
            let of = |owner| {
                if group == owner {
                    parameter.as_str()
                } else {
                    "{}"
                }
            };
            format!(
                r#"{{"parameters": {}, "parameterGroups": {{"Maps": {{"parameters": {}}}, "Tracking": {{"parameters": {}}}}}}}"#,
                of(None),
                of(Some("Maps")),
                of(Some("Tracking"))
            )
        };
        for (from, to) in [
            (Some("Maps"), Some("Tracking")),
            (None, Some("Maps")),
            (Some("Maps"), None),
        ] {
            let diff = diff(&template(from, "1"), &template(to, "1"));
            assert_eq!(diff.parameters[0].kind, Kind::Moved);
            assert_eq!(
                diff.parameters[0].fields,
                [RemoteConfigParameterField::Group {
                    from: from.map(str::to_string),
                    to: to.map(str::to_string)
                }]
            );
            assert!(diff.groups.is_empty());
        }
        // A move with another change is a change.
        let with_value = diff(&template(Some("Maps"), "1"), &template(None, "2"));
        assert_eq!(with_value.parameters[0].kind, Kind::Changed);
        assert_eq!(with_value.parameters[0].fields.len(), 2);
    }

    #[test]
    fn groups_change_by_presence_and_description() {
        let diff = diff(
            r#"{"parameterGroups": {"A": {"description": "x"}, "B": {"description": "one"}, "Same": {}}}"#,
            r#"{"parameterGroups": {"B": {"description": "two"}, "C": {}, "Same": {"description": ""}}}"#,
        );
        let listed: Vec<(&str, Kind, &str, &str)> = diff
            .groups
            .iter()
            .map(|g| {
                (
                    g.name.as_str(),
                    g.kind,
                    g.old_description.as_str(),
                    g.new_description.as_str(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                ("A", Kind::Removed, "x", ""),
                ("B", Kind::Changed, "one", "two"),
                ("C", Kind::Added, "", "")
            ]
        );
        assert_eq!(diff.change_count, 3);
        assert!(!diff.has_unrecognized_changes);
    }

    #[test]
    fn conditions_are_added_removed_and_edited() {
        let diff = diff(
            r#"{"conditions": [{"name": "A", "expression": "1"}, {"name": "B", "expression": "2"}, {"name": "C", "expression": "3", "tagColor": "BLUE"}]}"#,
            r#"{"conditions": [{"name": "B", "expression": "2 changed"}, {"name": "C", "expression": "3", "description": "d"}, {"name": "D", "expression": "4"}]}"#,
        );
        let names: Vec<&str> = diff.conditions.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["B", "C", "D", "A"]);
        assert_eq!(
            kinds(&diff),
            [Kind::Changed, Kind::Changed, Kind::Added, Kind::Removed]
        );
        assert_eq!(
            diff.conditions[0].fields,
            [RemoteConfigConditionField::Expression {
                from: "2".into(),
                to: "2 changed".into()
            }]
        );
        assert_eq!(
            diff.conditions[1].fields,
            [
                RemoteConfigConditionField::Color {
                    from: RemoteConfigTagColor::Blue,
                    to: RemoteConfigTagColor::Unspecified
                },
                RemoteConfigConditionField::Description {
                    from: String::new(),
                    to: "d".into()
                }
            ]
        );
        assert_eq!(diff.condition_order, None);
        assert_eq!(diff.changed_condition_count, 4);
    }

    #[test]
    fn a_rename_keeps_its_conditional_values() {
        let template = |name: &str, q: &str| {
            format!(
                r#"{{"conditions": [{{"name": "{name}", "expression": "x"}}],
                     "parameters": {{"p": {{"conditionalValues": {{"{name}": {{"value": "1"}}}}}},
                                     "q": {{"conditionalValues": {{"{name}": {{"value": "{q}"}}}}}}}}}}"#
            )
        };
        let diff = diff(&template("Beta", "1"), &template("Testers", "2"));
        assert_eq!(kinds(&diff), [Kind::Renamed]);
        assert_eq!(
            diff.conditions[0].fields,
            [RemoteConfigConditionField::Name {
                from: "Beta".into(),
                to: "Testers".into()
            }]
        );
        assert_eq!(
            diff.parameters.len(),
            1,
            "the rename alone does not change p"
        );
        assert_eq!(diff.parameters[0].name, "q");
        assert_eq!(
            diff.parameters[0].fields,
            [value_field(
                Some("Testers"),
                text("1"),
                text("2"),
                Some(RemoteConfigTextChange::Short)
            )]
        );
    }

    #[test]
    fn an_ambiguous_rename_is_not_guessed() {
        let twins = r#"{"conditions": [{"name": "A", "expression": "x"}, {"name": "B", "expression": "x"}]}"#;
        let one = r#"{"conditions": [{"name": "C", "expression": "x"}]}"#;
        assert_eq!(
            kinds(&diff(twins, one)),
            [Kind::Added, Kind::Removed, Kind::Removed]
        );
        assert_eq!(
            kinds(&diff(one, twins)),
            [Kind::Added, Kind::Added, Kind::Removed]
        );
        let other = r#"{"conditions": [{"name": "D", "expression": "y"}]}"#;
        assert_eq!(kinds(&diff(one, other)), [Kind::Added, Kind::Removed]);
    }

    #[test]
    fn a_reorder_reports_the_fewest_moves() {
        for (old, new, moved) in [
            ("ABCD", "ACBD", vec![("C", 3, 2)]),
            ("ABCD", "BCDA", vec![("A", 1, 4)]),
            ("ABCD", "DABC", vec![("D", 4, 1)]),
            ("ABC", "CBA", vec![("C", 3, 1), ("B", 2, 2)]),
            ("ABCD", "ABCD", vec![]),
            ("ABC", "AXBC", vec![]),
            ("ABC", "AC", vec![]),
            ("ABC", "XCAB", vec![("C", 3, 2)]),
        ] {
            let order = diff(&conditions(old, &[]), &conditions(new, &[])).condition_order;
            let listed: Vec<(&str, u32, u32)> = order
                .iter()
                .flat_map(|order| &order.moved)
                .map(|moved| (moved.name.as_str(), moved.from, moved.to))
                .collect();
            assert_eq!(listed, moved, "{old} -> {new}");
            if let Some(order) = order {
                assert_eq!(order.before.concat(), old);
                assert_eq!(order.after.concat(), new);
            }
        }
    }

    #[test]
    fn a_reorder_names_the_parameters_it_can_affect() {
        let affected = |values: &[&str]| {
            diff(&conditions("ABCD", values), &conditions("ACBD", values))
                .condition_order
                .unwrap()
                .affected_parameters
        };
        assert_eq!(affected(&["B", "C"]), ["p"]);
        assert_eq!(affected(&["A", "B", "C", "D"]), ["p"]);
        assert!(affected(&["A", "B"]).is_empty(), "same relative order");
        assert!(affected(&["C"]).is_empty(), "one value has no rival");
        // It may change which value wins; it never changed the value.
        let values = ["B", "C"];
        let diff = diff(&conditions("ABCD", &values), &conditions("ACBD", &values));
        assert!(diff.parameters.is_empty());
    }

    #[test]
    fn a_reordered_and_edited_condition_counts_once() {
        let diff = diff(
            r#"{"conditions": [{"name": "A", "expression": "1"}, {"name": "B", "expression": "2"}]}"#,
            r#"{"conditions": [{"name": "B", "expression": "2b"}, {"name": "A", "expression": "1"}]}"#,
        );
        assert_eq!(diff.condition_order.as_ref().unwrap().moved[0].name, "B");
        assert_eq!(diff.changed_condition_count, 1);
        assert_eq!(diff.change_count, 1);
    }

    #[test]
    fn the_largest_template_is_compared() {
        // The documented limit: 3,000 parameters.
        let template = |suffix: &str| {
            let parameters: Vec<String> = (0..3_000)
                .map(|i| {
                    format!(
                        r#""parameter_{i}": {{"valueType": "JSON", "defaultValue": {{"value": "{{\"key\": \"{suffix}{i}\"}}"}}}}"#
                    )
                })
                .collect();
            format!(r#"{{"parameters": {{{}}}}}"#, parameters.join(","))
        };
        assert_eq!(diff(&template("a"), &template("b")).parameters.len(), 3_000);
    }

    #[test]
    fn the_longest_increasing_subsequence_is_found() {
        assert_eq!(longest_increasing_subsequence(&[]), Vec::<usize>::new());
        assert_eq!(longest_increasing_subsequence(&[3, 1, 2, 5, 4]), [1, 2, 4]);
        assert_eq!(longest_increasing_subsequence(&[2, 1, 0]), [2]);
    }
}
