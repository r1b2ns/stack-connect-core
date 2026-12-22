//! A whole template to read: its conditions in order and its parameters by
//! group.

use super::json_text::format_json;
use super::line_diff::lines;
use super::model::{
    RemoteConfigConditionInfo, RemoteConfigParameterInfo, RemoteConfigTemplateInfo,
    RemoteConfigValueContent, RemoteConfigValueType,
};

/// A template arranged for reading (see [`crate::remote_config_contents`]).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteConfigContents {
    pub conditions: Vec<RemoteConfigPrioritizedCondition>,
    /// By name; the parameters without a group last.
    pub groups: Vec<RemoteConfigContentsGroup>,
    pub parameter_count: u32,
}

/// A condition and its priority, from 1: the first one that matches wins.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RemoteConfigPrioritizedCondition {
    pub priority: u32,
    pub condition: RemoteConfigConditionInfo,
}

/// A group with its parameters.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteConfigContentsGroup {
    /// `None`: the parameters outside every group.
    pub name: Option<String>,
    pub description: String,
    /// By name.
    pub parameters: Vec<RemoteConfigContentsParameter>,
}

/// A parameter to read.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteConfigContentsParameter {
    pub parameter: RemoteConfigParameterInfo,
    /// Lines of the formatted default value, when it is JSON.
    pub json_line_count: Option<u32>,
}

/// `template` arranged for reading. It formats every JSON value: call it off
/// the main thread.
#[uniffi::export]
pub fn remote_config_contents(template: &RemoteConfigTemplateInfo) -> RemoteConfigContents {
    let parameters = |group: Option<&str>| -> Vec<RemoteConfigContentsParameter> {
        template
            .parameters
            .iter()
            .filter(|parameter| parameter.group.as_deref() == group)
            .map(|parameter| RemoteConfigContentsParameter {
                parameter: parameter.clone(),
                json_line_count: json_line_count(parameter),
            })
            .collect()
    };
    let mut groups: Vec<RemoteConfigContentsGroup> = template
        .groups
        .iter()
        .map(|group| RemoteConfigContentsGroup {
            name: Some(group.name.clone()),
            description: group.description.clone().unwrap_or_default(),
            parameters: parameters(Some(&group.name)),
        })
        .collect();
    let ungrouped = parameters(None);
    if !ungrouped.is_empty() {
        groups.push(RemoteConfigContentsGroup {
            name: None,
            description: String::new(),
            parameters: ungrouped,
        });
    }
    RemoteConfigContents {
        conditions: (1..)
            .zip(&template.conditions)
            .map(|(priority, condition)| RemoteConfigPrioritizedCondition {
                priority,
                condition: condition.clone(),
            })
            .collect(),
        parameter_count: count(groups.iter().map(|group| group.parameters.len()).sum()),
        groups,
    }
}

fn json_line_count(parameter: &RemoteConfigParameterInfo) -> Option<u32> {
    if parameter.value_type != Some(RemoteConfigValueType::Json) {
        return None;
    }
    match &parameter.default_value.as_ref()?.content {
        RemoteConfigValueContent::Text { value } => Some(count(match format_json(value) {
            Some(formatted) => lines(&formatted).len(),
            None => lines(value).len(),
        })),
        _ => None,
    }
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::super::snapshot::testing::snapshot;
    use super::*;

    #[test]
    fn a_template_is_arranged_by_group_with_the_rest_last() {
        let template = snapshot(
            "1",
            r#"{"conditions": [{"name": "b"}, {"name": "a"}],
                "parameters": {"z": {}, "json": {"valueType": "JSON", "defaultValue": {"value": "{\"a\":1}"}},
                               "bad": {"valueType": "JSON", "defaultValue": {"value": "{\n1"}},
                               "text": {"valueType": "STRING", "defaultValue": {"value": "{\"a\":1}"}},
                               "app": {"valueType": "JSON", "defaultValue": {"useInAppDefault": true}}},
                "parameterGroups": {"Shop": {"description": "Buy", "parameters": {"fee": {}}}, "Empty": {}}}"#,
        )
        .template;
        let contents = remote_config_contents(&template);

        let priorities: Vec<(u32, &str)> = contents
            .conditions
            .iter()
            .map(|c| (c.priority, c.condition.name.as_str()))
            .collect();
        assert_eq!(priorities, [(1, "b"), (2, "a")]);
        let groups: Vec<(Option<&str>, &str, usize)> = contents
            .groups
            .iter()
            .map(|g| {
                (
                    g.name.as_deref(),
                    g.description.as_str(),
                    g.parameters.len(),
                )
            })
            .collect();
        assert_eq!(
            groups,
            [
                (Some("Empty"), "", 0),
                (Some("Shop"), "Buy", 1),
                (None, "", 5)
            ]
        );
        assert_eq!(contents.parameter_count, 6);
        let counts: Vec<(&str, Option<u32>)> = contents.groups[2]
            .parameters
            .iter()
            .map(|p| (p.parameter.name.as_str(), p.json_line_count))
            .collect();
        assert_eq!(
            counts,
            [
                ("app", None),
                ("bad", Some(2)),
                ("json", Some(3)),
                ("text", None),
                ("z", None)
            ]
        );
    }

    #[test]
    fn an_empty_template_has_nothing_to_read() {
        let contents = remote_config_contents(&snapshot("1", "{}").template);
        assert!(contents.conditions.is_empty() && contents.groups.is_empty());
    }
}
