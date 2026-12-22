//! Changes to one condition of the published template. They edit its JSON in
//! place, so everything else is sent back exactly as it was read.

use super::codec::{decode_template, encode_condition};
use super::json_text::{JsonText, Member};
use super::model::RemoteConfigConditionInfo;
use crate::providers::google::error::GoogleApiError;

/// `template` with `condition` last, which is the lowest priority.
///
/// # Errors
/// [`GoogleApiError::DuplicateName`] when the name is taken.
pub(super) fn append_condition(
    mut template: JsonText,
    condition: &RemoteConfigConditionInfo,
) -> Result<JsonText, GoogleApiError> {
    if position(&template, &condition.name)?.is_some() {
        return Err(GoogleApiError::DuplicateName {
            name: condition.name.clone(),
        });
    }
    let node = encode_condition(condition)?;
    let members = root(&mut template)?;
    match value_mut(members, "conditions") {
        Some(JsonText::Array(conditions)) => conditions.push(node),
        // Absent or `null`.
        _ => {
            members.retain(|member| !member.is("conditions"));
            members.push(Member::new("conditions", JsonText::Array(vec![node])));
        }
    }
    Ok(template)
}

/// `template` with the condition named `original_name` replaced where it is.
/// A rename also renames it in the values of every parameter, so none is left
/// pointing to a missing condition.
///
/// # Errors
/// [`GoogleApiError::ConditionNotFound`] when it is no longer there,
/// [`GoogleApiError::DuplicateName`] when another one has the new name.
pub(super) fn replace_condition(
    mut template: JsonText,
    original_name: &str,
    condition: &RemoteConfigConditionInfo,
) -> Result<JsonText, GoogleApiError> {
    let index =
        position(&template, original_name)?.ok_or_else(|| GoogleApiError::ConditionNotFound {
            name: original_name.to_string(),
        })?;
    let is_rename = condition.name != original_name;
    if is_rename && position(&template, &condition.name)?.is_some() {
        return Err(GoogleApiError::DuplicateName {
            name: condition.name.clone(),
        });
    }

    let node = encode_condition(condition)?;
    let members = root(&mut template)?;
    if let Some(JsonText::Array(conditions)) = value_mut(members, "conditions") {
        if let Some(slot) = conditions.get_mut(index) {
            *slot = node;
        }
    }
    if is_rename {
        rename_in_parameters(members, original_name, &condition.name);
        if let Some(JsonText::Object(groups)) = value_mut(members, "parameterGroups") {
            for group in groups {
                if let JsonText::Object(group) = &mut group.value {
                    rename_in_parameters(group, original_name, &condition.name);
                }
            }
        }
    }
    Ok(template)
}

/// Renames the conditional values under `owner.parameters`.
fn rename_in_parameters(owner: &mut [Member], from: &str, to: &str) {
    let Some(JsonText::Object(parameters)) = value_mut(owner, "parameters") else {
        return;
    };
    for parameter in parameters {
        let JsonText::Object(parameter) = &mut parameter.value else {
            continue;
        };
        let Some(JsonText::Object(values)) = value_mut(parameter, "conditionalValues") else {
            continue;
        };
        if values.iter().any(|m| m.name().as_deref() == Some(from)) {
            // A stray value already under the new name gives way.
            values.retain(|m| m.name().as_deref() != Some(to));
            for value in values {
                if value.name().as_deref() == Some(from) {
                    *value = Member::new(to, value.value.clone());
                }
            }
        }
    }
}

/// Where the condition named `name` is. Also checks that the template is one
/// the core understands, before anything is changed in it.
fn position(template: &JsonText, name: &str) -> Result<Option<usize>, GoogleApiError> {
    Ok(decode_template(template)?
        .conditions
        .iter()
        .position(|condition| condition.name == name))
}

fn root(template: &mut JsonText) -> Result<&mut Vec<Member>, GoogleApiError> {
    match template {
        JsonText::Object(members) => Ok(members),
        _ => Err(GoogleApiError::decode(
            "Remote Config template: the template is not an object",
        )),
    }
}

fn value_mut<'a>(members: &'a mut [Member], key: &str) -> Option<&'a mut JsonText> {
    members
        .iter_mut()
        .find(|member| member.is(key))
        .map(|member| &mut member.value)
}

/// `template` without what must not be published: its version and ETag.
pub(super) fn publishable(template: JsonText) -> JsonText {
    match template {
        JsonText::Object(members) => JsonText::Object(
            members
                .into_iter()
                .filter(|member| !member.is("version") && !member.is("etag"))
                .collect(),
        ),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMPLATE: &str = r#"{"conditions":[{"name":"Beta","x":1.10},{"name":"iOS"}],"parameters":{"a":{"conditionalValues":{"iOS":{"value":"1"},"Beta":{"value":"2","y":12345678901234567890}}},"b":{"defaultValue":{"value":"z"}}},"parameterGroups":{"G":{"parameters":{"c":{"conditionalValues":{"Beta":{"value":"3"}}}}}},"future":true}"#;

    fn parse(json: &str) -> JsonText {
        JsonText::parse(json).unwrap()
    }

    fn condition(name: &str) -> RemoteConfigConditionInfo {
        RemoteConfigConditionInfo {
            name: name.into(),
            expression: Some("true".into()),
            tag_color: None,
            description: None,
            extra_json: None,
        }
    }

    #[test]
    fn a_new_condition_goes_last_and_the_rest_is_untouched() {
        let updated = append_condition(parse(TEMPLATE), &condition("New")).unwrap();
        assert_eq!(
            updated.compact(),
            TEMPLATE.replace(
                r#"{"name":"iOS"}]"#,
                r#"{"name":"iOS"},{"name":"New","expression":"true"}]"#
            )
        );
        for empty in ["{}", r#"{"conditions":null}"#] {
            assert_eq!(
                append_condition(parse(empty), &condition("New"))
                    .unwrap()
                    .compact(),
                r#"{"conditions":[{"name":"New","expression":"true"}]}"#
            );
        }
    }

    #[test]
    fn a_taken_name_is_refused() {
        assert!(matches!(
            append_condition(parse(TEMPLATE), &condition("iOS")),
            Err(GoogleApiError::DuplicateName { name }) if name == "iOS"
        ));
        assert!(matches!(
            replace_condition(parse(TEMPLATE), "Beta", &condition("iOS")),
            Err(GoogleApiError::DuplicateName { name }) if name == "iOS"
        ));
        assert!(matches!(
            replace_condition(parse(TEMPLATE), "Gone", &condition("iOS")),
            Err(GoogleApiError::ConditionNotFound { name }) if name == "Gone"
        ));
    }

    #[test]
    fn a_condition_is_replaced_in_place() {
        let updated = replace_condition(parse(TEMPLATE), "Beta", &condition("Beta")).unwrap();
        assert_eq!(
            updated.compact(),
            TEMPLATE.replace(
                r#"{"name":"Beta","x":1.10}"#,
                r#"{"name":"Beta","expression":"true"}"#
            )
        );
    }

    #[test]
    fn a_rename_follows_into_every_parameter() {
        let updated = replace_condition(parse(TEMPLATE), "Beta", &condition("Testers")).unwrap();
        assert_eq!(
            updated.compact(),
            TEMPLATE
                .replace(
                    r#"{"name":"Beta","x":1.10}"#,
                    r#"{"name":"Testers","expression":"true"}"#
                )
                .replace(r#""Beta":"#, r#""Testers":"#)
        );
    }

    #[test]
    fn an_escaped_name_is_the_same_name() {
        let template = parse(
            r#"{"conditions":[{"name":"\u0042eta"}],"parameters":{"a":{"conditionalValues":{"B\u0065ta":{"value":"1"},"New":{"value":"stray"}}}}}"#,
        );
        let updated = replace_condition(template, "Beta", &condition("New")).unwrap();
        assert_eq!(
            updated.compact(),
            r#"{"conditions":[{"name":"New","expression":"true"}],"parameters":{"a":{"conditionalValues":{"New":{"value":"1"}}}}}"#
        );
    }

    #[test]
    fn the_version_and_the_etag_are_dropped() {
        assert_eq!(
            publishable(parse(
                r#"{"version":{},"etag":"e","parameters":{"etag":{}}}"#
            ))
            .compact(),
            r#"{"parameters":{"etag":{}}}"#
        );
    }
}
