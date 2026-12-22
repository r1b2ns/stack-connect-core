//! The template between its JSON and [`RemoteConfigTemplateInfo`]. Both ways
//! go through [`JsonText`], so what the core does not know is carried
//! verbatim in the `extra_json` of the record it belongs to.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::json_text::{JsonText, Member};
use super::model::{
    RemoteConfigConditionInfo, RemoteConfigGroupInfo, RemoteConfigParameterInfo,
    RemoteConfigTagColor, RemoteConfigTemplateInfo, RemoteConfigValueContent,
    RemoteConfigValueInfo, RemoteConfigValueType, RemoteConfigVariantInfo,
};
use super::version::VersionDto;
use crate::providers::google::error::GoogleApiError;

/// Members the core reads, per object. `etag` and `version` are Google's own
/// bookkeeping: read, never written back.
const TEMPLATE_KEYS: [&str; 5] = [
    "conditions",
    "parameters",
    "parameterGroups",
    "version",
    "etag",
];
const CONDITION_KEYS: [&str; 5] = ["name", "expression", "tagColor", "description", "etag"];
const PARAMETER_KEYS: [&str; 5] = [
    "defaultValue",
    "conditionalValues",
    "description",
    "valueType",
    "etag",
];
const GROUP_KEYS: [&str; 3] = ["description", "parameters", "etag"];

// ---- reading ---------------------------------------------------------------

/// Reads a template.
///
/// # Errors
/// [`crate::StackError::Decode`]; the message names the field at fault and
/// never quotes the template, which may hold anything.
pub(super) fn decode_template(root: &JsonText) -> Result<RemoteConfigTemplateInfo, GoogleApiError> {
    let template = object(root, "the template")?;
    let mut conditions = Vec::new();
    for node in array(template, "conditions")? {
        conditions.push(decode_condition(node)?);
    }

    let mut parameters = Vec::new();
    let mut names = HashSet::new();
    for (name, node) in entries(template, "parameters")? {
        if names.insert(name.clone()) {
            parameters.push(decode_parameter(name, None, node)?);
        }
    }
    let mut groups = Vec::new();
    // By name, so which group keeps a name found in two does not depend on
    // the order of the answer.
    let by_name: BTreeMap<String, &JsonText> =
        entries(template, "parameterGroups")?.into_iter().collect();
    for (group_name, node) in by_name {
        let group = object(node, "a parameter group")?;
        for (name, node) in entries(group, "parameters")? {
            if names.insert(name.clone()) {
                parameters.push(decode_parameter(name, Some(group_name.clone()), node)?);
            }
        }
        groups.push(RemoteConfigGroupInfo {
            name: group_name,
            description: string(group, "description")?,
            extra_json: extra(group, &GROUP_KEYS),
        });
    }
    parameters.sort_by(|a, b| a.name.cmp(&b.name));

    let version = member(template, "version")
        .and_then(|node| serde_json::from_str::<VersionDto>(&node.compact()).ok())
        .and_then(VersionDto::into_info);
    Ok(RemoteConfigTemplateInfo {
        conditions,
        parameters,
        groups,
        version,
        extra_json: extra(template, &TEMPLATE_KEYS),
    })
}

fn decode_condition(node: &JsonText) -> Result<RemoteConfigConditionInfo, GoogleApiError> {
    let condition = object(node, "a condition")?;
    Ok(RemoteConfigConditionInfo {
        name: string(condition, "name")?.ok_or_else(|| malformed("a condition has no name"))?,
        expression: string(condition, "expression")?,
        tag_color: string(condition, "tagColor")?.map(RemoteConfigTagColor::from_raw),
        description: string(condition, "description")?,
        extra_json: extra(condition, &CONDITION_KEYS),
    })
}

fn decode_parameter(
    name: String,
    group: Option<String>,
    node: &JsonText,
) -> Result<RemoteConfigParameterInfo, GoogleApiError> {
    let parameter = object(node, "a parameter")?;
    let mut conditional_values = HashMap::new();
    for (condition, node) in entries(parameter, "conditionalValues")? {
        conditional_values.insert(condition, decode_value(node)?);
    }
    Ok(RemoteConfigParameterInfo {
        name,
        group,
        default_value: member(parameter, "defaultValue")
            .map(decode_value)
            .transpose()?,
        conditional_values,
        description: string(parameter, "description")?,
        value_type: string(parameter, "valueType")?.map(RemoteConfigValueType::from_raw),
        extra_json: extra(parameter, &PARAMETER_KEYS),
    })
}

/// Reads a value: a managed one first, then the in-app default, then text.
/// Whatever else the object holds goes to `extra_json`.
fn decode_value(node: &JsonText) -> Result<RemoteConfigValueInfo, GoogleApiError> {
    let value = object(node, "a parameter value")?;
    let (key, content) = if let Some(node) = member(value, "rolloutValue") {
        let rollout = object(node, "a rollout")?;
        let content = RemoteConfigValueContent::Rollout {
            rollout_id: string(rollout, "rolloutId")?,
            value: string(rollout, "value")?,
            percent: number(rollout, "percent")?,
            json: node.compact(),
        };
        ("rolloutValue", content)
    } else if let Some(node) = member(value, "personalizationValue") {
        let content = RemoteConfigValueContent::Personalization {
            personalization_id: string(object(node, "a personalization")?, "personalizationId")?,
            json: node.compact(),
        };
        ("personalizationValue", content)
    } else if let Some(node) = member(value, "experimentValue") {
        let experiment = object(node, "an experiment")?;
        let mut variants = Vec::new();
        for node in array(experiment, "variantValue")? {
            let variant = object(node, "an experiment variant")?;
            variants.push(RemoteConfigVariantInfo {
                variant_id: string(variant, "variantId")?,
                value: string(variant, "value")?,
                no_change: boolean(variant, "noChange")?,
            });
        }
        let content = RemoteConfigValueContent::Experiment {
            experiment_id: string(experiment, "experimentId")?,
            variants,
            exposure_percent: number(experiment, "exposurePercent")?,
            json: node.compact(),
        };
        ("experimentValue", content)
    } else if boolean(value, "useInAppDefault")? == Some(true) {
        ("useInAppDefault", RemoteConfigValueContent::InAppDefault)
    } else if let Some(text) = string(value, "value")? {
        ("value", RemoteConfigValueContent::Text { value: text })
    } else {
        ("", RemoteConfigValueContent::Empty)
    };
    Ok(RemoteConfigValueInfo {
        content,
        extra_json: extra(value, &[key]),
    })
}

fn malformed(detail: &str) -> GoogleApiError {
    GoogleApiError::decode(format!("Remote Config template: {detail}"))
}

fn object<'a>(node: &'a JsonText, what: &str) -> Result<&'a [Member], GoogleApiError> {
    node.members()
        .ok_or_else(|| malformed(&format!("{what} is not an object")))
}

/// A member that is there and not `null`.
fn member<'a>(members: &'a [Member], key: &str) -> Option<&'a JsonText> {
    members
        .iter()
        .find(|member| member.is(key))
        .map(|member| &member.value)
        .filter(|value| !value.is_null())
}

fn array<'a>(members: &'a [Member], key: &str) -> Result<&'a [JsonText], GoogleApiError> {
    member(members, key).map_or(Ok(&[]), |node| {
        node.items()
            .ok_or_else(|| malformed(&format!("{key} is not a list")))
    })
}

/// The members of the object at `key` with their unescaped names.
fn entries<'a>(
    members: &'a [Member],
    key: &str,
) -> Result<Vec<(String, &'a JsonText)>, GoogleApiError> {
    let Some(node) = member(members, key) else {
        return Ok(Vec::new());
    };
    object(node, key)?
        .iter()
        .map(|member| {
            let name = member
                .name()
                .ok_or_else(|| malformed(&format!("a name in {key} is not valid text")))?;
            Ok((name, &member.value))
        })
        .collect()
}

fn string(members: &[Member], key: &str) -> Result<Option<String>, GoogleApiError> {
    member(members, key)
        .map(|node| {
            node.as_string()
                .ok_or_else(|| malformed(&format!("{key} is not text")))
        })
        .transpose()
}

fn boolean(members: &[Member], key: &str) -> Result<Option<bool>, GoogleApiError> {
    match member(members, key) {
        None => Ok(None),
        Some(JsonText::Scalar(text)) if text == "true" => Ok(Some(true)),
        Some(JsonText::Scalar(text)) if text == "false" => Ok(Some(false)),
        Some(_) => Err(malformed(&format!("{key} is not a boolean"))),
    }
}

fn number(members: &[Member], key: &str) -> Result<Option<f64>, GoogleApiError> {
    match member(members, key) {
        None => Ok(None),
        Some(JsonText::Scalar(text)) => text
            .parse()
            .map(Some)
            .map_err(|_| malformed(&format!("{key} is not a number"))),
        Some(_) => Err(malformed(&format!("{key} is not a number"))),
    }
}

/// The members outside `known`, as the text of an object; `None` when there
/// are none.
fn extra(members: &[Member], known: &[&str]) -> Option<String> {
    let unknown: Vec<Member> = members
        .iter()
        .filter(|member| !known.iter().any(|key| member.is(key)))
        .cloned()
        .collect();
    (!unknown.is_empty()).then(|| JsonText::Object(unknown).compact())
}

// ---- writing ---------------------------------------------------------------

/// The template to publish: each parameter in its own group, every group of
/// `groups` even without parameters, a group only a parameter names created
/// without description, and no version. A value for a condition the template
/// does not have is left out: Remote Config refuses it.
///
/// # Errors
/// [`GoogleApiError::DuplicateName`] for a condition name used twice,
/// [`GoogleApiError::InvalidArgument`] for a parameter or group used twice or
/// for a carried JSON text that is not one.
pub(super) fn encode_template(
    template: &RemoteConfigTemplateInfo,
) -> Result<JsonText, GoogleApiError> {
    let mut condition_names = HashSet::new();
    let mut conditions = Vec::new();
    for condition in &template.conditions {
        if !condition_names.insert(condition.name.as_str()) {
            return Err(GoogleApiError::DuplicateName {
                name: condition.name.clone(),
            });
        }
        conditions.push(encode_condition(condition)?);
    }

    let mut top_level = Vec::new();
    let mut grouped: BTreeMap<&str, Vec<Member>> = BTreeMap::new();
    let mut groups: BTreeMap<&str, &RemoteConfigGroupInfo> = BTreeMap::new();
    for group in &template.groups {
        if groups.insert(&group.name, group).is_some() {
            return Err(twice("group", &group.name));
        }
        grouped.insert(&group.name, Vec::new());
    }
    let mut parameter_names = HashSet::new();
    for parameter in &template.parameters {
        if !parameter_names.insert(parameter.name.as_str()) {
            return Err(twice("parameter", &parameter.name));
        }
        let member = Member::new(
            &parameter.name,
            encode_parameter(parameter, &condition_names)?,
        );
        match &parameter.group {
            Some(group) => grouped.entry(group).or_default().push(member),
            None => top_level.push(member),
        }
    }

    let mut members = vec![
        Member::new("conditions", JsonText::Array(conditions)),
        Member::new("parameters", JsonText::Object(top_level)),
    ];
    if !grouped.is_empty() {
        let mut encoded = Vec::new();
        for (name, parameters) in grouped {
            let group = groups.get(name);
            let mut members = Vec::new();
            push_string(
                &mut members,
                "description",
                group.and_then(|g| g.description.as_deref()),
            );
            members.push(Member::new("parameters", JsonText::Object(parameters)));
            push_extra(
                &mut members,
                group.and_then(|g| g.extra_json.as_deref()),
                &GROUP_KEYS,
            )?;
            encoded.push(Member::new(name, JsonText::Object(members)));
        }
        members.push(Member::new("parameterGroups", JsonText::Object(encoded)));
    }
    push_extra(&mut members, template.extra_json.as_deref(), &TEMPLATE_KEYS)?;
    Ok(JsonText::Object(members))
}

pub(super) fn encode_condition(
    condition: &RemoteConfigConditionInfo,
) -> Result<JsonText, GoogleApiError> {
    let mut members = vec![Member::new("name", JsonText::string(&condition.name))];
    push_string(&mut members, "expression", condition.expression.as_deref());
    push_string(
        &mut members,
        "tagColor",
        condition.tag_color.as_ref().map(RemoteConfigTagColor::raw),
    );
    push_string(
        &mut members,
        "description",
        condition.description.as_deref(),
    );
    push_extra(
        &mut members,
        condition.extra_json.as_deref(),
        &CONDITION_KEYS,
    )?;
    Ok(JsonText::Object(members))
}

fn encode_parameter(
    parameter: &RemoteConfigParameterInfo,
    conditions: &HashSet<&str>,
) -> Result<JsonText, GoogleApiError> {
    let mut members = Vec::new();
    if let Some(value) = &parameter.default_value {
        members.push(Member::new("defaultValue", encode_value(value)?));
    }
    // Sorted, so the same template is always the same text.
    let values: BTreeMap<&String, &RemoteConfigValueInfo> = parameter
        .conditional_values
        .iter()
        .filter(|(condition, _)| conditions.contains(condition.as_str()))
        .collect();
    if !values.is_empty() {
        let values = values
            .into_iter()
            .map(|(condition, value)| Ok(Member::new(condition, encode_value(value)?)))
            .collect::<Result<_, GoogleApiError>>()?;
        members.push(Member::new("conditionalValues", JsonText::Object(values)));
    }
    push_string(
        &mut members,
        "description",
        parameter.description.as_deref(),
    );
    push_string(
        &mut members,
        "valueType",
        parameter
            .value_type
            .as_ref()
            .map(RemoteConfigValueType::raw),
    );
    push_extra(
        &mut members,
        parameter.extra_json.as_deref(),
        &PARAMETER_KEYS,
    )?;
    Ok(JsonText::Object(members))
}

fn encode_value(value: &RemoteConfigValueInfo) -> Result<JsonText, GoogleApiError> {
    let member = match &value.content {
        RemoteConfigValueContent::Text { value } => {
            Some(Member::new("value", JsonText::string(value)))
        }
        RemoteConfigValueContent::InAppDefault => Some(Member::new(
            "useInAppDefault",
            JsonText::Scalar("true".to_string()),
        )),
        RemoteConfigValueContent::Rollout { json, .. } => {
            Some(Member::new("rolloutValue", carried(json)?))
        }
        RemoteConfigValueContent::Personalization { json, .. } => {
            Some(Member::new("personalizationValue", carried(json)?))
        }
        RemoteConfigValueContent::Experiment { json, .. } => {
            Some(Member::new("experimentValue", carried(json)?))
        }
        RemoteConfigValueContent::Empty => None,
    };
    let mut members: Vec<Member> = member.into_iter().collect();
    push_extra(&mut members, value.extra_json.as_deref(), &[])?;
    Ok(JsonText::Object(members))
}

fn twice(what: &str, name: &str) -> GoogleApiError {
    GoogleApiError::invalid_argument(format!("the {what} {name:?} is in the template twice"))
}

fn push_string(members: &mut Vec<Member>, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        members.push(Member::new(key, JsonText::string(value)));
    }
}

/// Adds the members of `extra`, except the ones the record itself owns.
fn push_extra(
    members: &mut Vec<Member>,
    extra: Option<&str>,
    known: &[&str],
) -> Result<(), GoogleApiError> {
    let Some(extra) = extra else {
        return Ok(());
    };
    let JsonText::Object(extra) = carried(extra)? else {
        return Err(not_carried());
    };
    for member in extra {
        let is_owned = known.iter().any(|key| member.is(key))
            || members.iter().any(|existing| existing.key == member.key);
        if !is_owned {
            members.push(member);
        }
    }
    Ok(())
}

/// JSON text the host carries for the core; always an object.
fn carried(json: &str) -> Result<JsonText, GoogleApiError> {
    JsonText::parse(json)
        .filter(|node| node.members().is_some())
        .ok_or_else(not_carried)
}

fn not_carried() -> GoogleApiError {
    GoogleApiError::invalid_argument("a carried JSON field of the template is not a JSON object")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::StackError;

    fn read(json: &str) -> RemoteConfigTemplateInfo {
        decode_template(&JsonText::parse(json).unwrap()).unwrap()
    }

    fn written(template: &RemoteConfigTemplateInfo) -> String {
        encode_template(template).unwrap().canonical()
    }

    fn canonical(json: &str) -> String {
        JsonText::parse(json).unwrap().canonical()
    }

    fn parameter<'a>(
        template: &'a RemoteConfigTemplateInfo,
        name: &str,
    ) -> &'a RemoteConfigParameterInfo {
        template.parameters.iter().find(|p| p.name == name).unwrap()
    }

    /// Every kind of value, with a field the core does not know at each
    /// level and a number no `f64` keeps.
    const FULL: &str = r#"{
        "conditions": [
            {"name": "Beta", "expression": "percent <= 10", "tagColor": "BLUE", "newField": 1.10},
            {"name": "iOS", "expression": "device.os == 'ios'", "tagColor": "MAGENTA", "description": "d"}
        ],
        "parameters": {
            "banner": {"defaultValue": {"value": "on"}, "description": "", "valueType": "BOOLEAN",
                       "conditionalValues": {"Beta": {"useInAppDefault": true}, "iOS": {"value": "off", "hint": "é"}},
                       "owner": {"team": "growth"}},
            "price": {"defaultValue": {"rolloutValue": {"rolloutId": "r1", "value": "9", "percent": 12.50, "seed": 12345678901234567890}}},
            "title": {"defaultValue": {"personalizationValue": {"personalizationId": "p1", "metric": "x"}}},
            "color": {"valueType": "COLOR", "defaultValue": {"futureValue": {"a": [1]}}}
        },
        "parameterGroups": {
            "Checkout": {"description": "Buy", "icon": "cart", "parameters": {
                "fee": {"defaultValue": {"experimentValue": {"experimentId": "e1", "exposurePercent": 50,
                        "variantValue": [{"variantId": "a", "value": "1", "w": 2}, {"variantId": "b", "noChange": true}]}},
                        "valueType": "NUMBER"}}},
            "Empty": {"parameters": {}}
        },
        "futureTopLevel": {"x": 1}
    }"#;

    #[test]
    fn reading_and_writing_loses_nothing() {
        assert_eq!(written(&read(FULL)), canonical(FULL));
    }

    #[test]
    fn the_version_and_etags_are_not_published() {
        let template = read(
            r#"{"version": {"versionNumber": "7"}, "etag": "e",
                "conditions": [{"name": "Beta", "etag": "e"}], "parameters": {}}"#,
        );
        assert_eq!(template.version.as_ref().unwrap().number, "7");
        assert_eq!(template.extra_json, None);
        assert_eq!(
            encode_template(&template).unwrap().compact(),
            r#"{"conditions":[{"name":"Beta"}],"parameters":{}}"#
        );
    }

    #[test]
    fn values_are_typed() {
        let template = read(FULL);
        let default = |name: &str| {
            parameter(&template, name)
                .default_value
                .clone()
                .unwrap()
                .content
        };
        assert_eq!(
            default("banner"),
            RemoteConfigValueContent::Text { value: "on".into() }
        );
        assert!(matches!(
            default("price"),
            RemoteConfigValueContent::Rollout { rollout_id: Some(id), percent: Some(percent), .. }
                if id == "r1" && percent == 12.5
        ));
        assert!(matches!(
            default("title"),
            RemoteConfigValueContent::Personalization { personalization_id: Some(id), .. } if id == "p1"
        ));
        let RemoteConfigValueContent::Experiment {
            variants,
            exposure_percent,
            ..
        } = default("fee")
        else {
            panic!("not an experiment");
        };
        assert_eq!(exposure_percent, Some(50.0));
        assert_eq!(variants[0].value.as_deref(), Some("1"));
        assert_eq!(variants[1].no_change, Some(true));
        assert_eq!(default("color"), RemoteConfigValueContent::Empty);
        assert_eq!(
            parameter(&template, "banner").conditional_values["Beta"].content,
            RemoteConfigValueContent::InAppDefault
        );
        assert_eq!(
            parameter(&template, "color").value_type,
            Some(RemoteConfigValueType::Unknown {
                raw: "COLOR".into()
            })
        );
        assert_eq!(
            template.conditions[1].tag_color,
            Some(RemoteConfigTagColor::Unknown {
                raw: "MAGENTA".into()
            })
        );
    }

    #[test]
    fn parameters_are_listed_by_name_and_outside_a_group_wins() {
        let template = read(
            r#"{"parameters": {"b": {"description": "top"}},
                "parameterGroups": {
                    "Z": {"parameters": {"a": {"description": "Z"}}},
                    "G": {"parameters": {"b": {"description": "grouped"}, "a": {"description": "G"}}}}}"#,
        );
        let listed: Vec<(&str, Option<&str>, Option<&str>)> = template
            .parameters
            .iter()
            .map(|p| {
                (
                    p.name.as_str(),
                    p.group.as_deref(),
                    p.description.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            [("a", Some("G"), Some("G")), ("b", None, Some("top"))]
        );
        let groups: Vec<&str> = template.groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(groups, ["G", "Z"]);
    }

    #[test]
    fn an_empty_answer_is_an_empty_template() {
        let template = read("{}");
        assert!(template.conditions.is_empty() && template.parameters.is_empty());
        assert!(template.groups.is_empty() && template.version.is_none());
        assert_eq!(
            read(r#"{"conditions": null, "parameters": null}"#),
            template
        );
    }

    #[test]
    fn a_value_of_a_missing_condition_is_not_published() {
        let mut template = read(FULL);
        template
            .conditions
            .retain(|condition| condition.name != "Beta");
        let sent = written(&template);
        assert!(!sent.contains("Beta"), "{sent}");
        assert!(sent.contains(r#""iOS": {"#), "{sent}");
        // The last one leaves no empty `conditionalValues` behind.
        template.conditions.clear();
        assert!(!written(&template).contains("conditionalValues"));
    }

    #[test]
    fn moving_a_parameter_keeps_groups_and_creates_the_missing_one() {
        let mut template = read(FULL);
        for parameter in &mut template.parameters {
            if parameter.name == "fee" {
                parameter.group = Some("New".into());
            }
        }
        let read_back = decode_template(&encode_template(&template).unwrap()).unwrap();
        let groups: Vec<&str> = read_back.groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(groups, ["Checkout", "Empty", "New"]);
        assert_eq!(read_back.groups[0].description.as_deref(), Some("Buy"));
        assert_eq!(
            read_back.groups[0].extra_json.as_deref(),
            Some(r#"{"icon":"cart"}"#)
        );
        assert_eq!(parameter(&read_back, "fee").group.as_deref(), Some("New"));
    }

    #[test]
    fn repeated_names_are_refused() {
        let mut template = read(FULL);
        template.conditions.push(template.conditions[0].clone());
        assert!(matches!(
            encode_template(&template),
            Err(GoogleApiError::DuplicateName { name }) if name == "Beta"
        ));
        let mut template = read(FULL);
        template.parameters.push(template.parameters[0].clone());
        assert!(matches!(
            encode_template(&template),
            Err(GoogleApiError::InvalidArgument { .. })
        ));
        let mut template = read(FULL);
        template.groups.push(template.groups[0].clone());
        assert!(matches!(
            encode_template(&template),
            Err(GoogleApiError::InvalidArgument { .. })
        ));
    }

    #[test]
    fn carried_json_cannot_override_the_records_own_fields() {
        let mut template = read(r#"{"conditions": [{"name": "Beta"}]}"#);
        template.conditions[0].extra_json =
            Some(r#"{"name": "Other", "etag": "e", "kept": true}"#.into());
        assert_eq!(
            encode_template(&template).unwrap().compact(),
            r#"{"conditions":[{"name":"Beta","kept":true}],"parameters":{}}"#
        );
        for bad in ["", "[]", "{", "1"] {
            template.conditions[0].extra_json = Some(bad.into());
            assert!(
                matches!(
                    encode_template(&template),
                    Err(GoogleApiError::InvalidArgument { .. })
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_malformed_template_is_refused_without_quoting_it() {
        for json in [
            "[]",
            r#"{"conditions": {}}"#,
            r#"{"conditions": [{"expression": "s3cret"}]}"#,
            r#"{"parameters": {"p": "s3cret"}}"#,
            r#"{"parameters": {"p": {"defaultValue": {"value": 1}}}}"#,
            r#"{"parameters": {"p": {"defaultValue": {"useInAppDefault": "s3cret"}}}}"#,
            r#"{"parameters": {"p": {"defaultValue": {"rolloutValue": {"percent": "s3cret"}}}}}"#,
            r#"{"parameters": {"\ud800": {}}}"#,
        ] {
            let error = decode_template(&JsonText::parse(json).unwrap())
                .err()
                .unwrap();
            assert!(!error.to_string().contains("s3cret"), "{error}");
            assert!(
                matches!(
                    error,
                    GoogleApiError::Core {
                        error: StackError::Decode { .. }
                    }
                ),
                "{json}"
            );
        }
    }
}
