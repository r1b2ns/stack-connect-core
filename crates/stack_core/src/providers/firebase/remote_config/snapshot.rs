//! A published version with its content, and the template's JSON as text to
//! compare: what tells two versions apart when the typed model cannot.

use super::codec::decode_template;
use super::json_text::{JsonText, Member};
use super::model::{RemoteConfigTagColor, RemoteConfigTemplateInfo, UNSPECIFIED_VALUE_TYPE};
use super::version::RemoteConfigVersionInfo;
use crate::providers::google::error::GoogleApiError;

/// A published version with its content. It never carries an ETag, so it
/// cannot be published by mistake.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteConfigSnapshotInfo {
    pub version: RemoteConfigVersionInfo,
    pub template: RemoteConfigTemplateInfo,
    /// The template's own JSON, indented and with sorted keys, without its
    /// version and the fields that only repeat a default: it differs between
    /// two versions only when their content does.
    pub raw_json: String,
}

/// Builds the snapshot of `version` from the body of
/// `GET …/remoteConfig?versionNumber=N`. [`crate::RemoteConfigTemplates`]
/// does it for the host; this is for demo data and tests.
///
/// # Errors
/// [`crate::StackError::Decode`] when `json` is not a template. The message
/// never quotes it.
#[uniffi::export]
pub fn remote_config_snapshot(
    version: RemoteConfigVersionInfo,
    json: &str,
) -> Result<RemoteConfigSnapshotInfo, GoogleApiError> {
    let root = parse_template(json)?;
    Ok(RemoteConfigSnapshotInfo {
        version,
        template: decode_template(&root)?,
        raw_json: normalized(root).canonical(),
    })
}

/// # Errors
/// [`crate::StackError::Decode`] when `json` is not JSON.
pub(super) fn parse_template(json: &str) -> Result<JsonText, GoogleApiError> {
    let json = if json.trim().is_empty() { "{}" } else { json };
    JsonText::parse(json)
        .ok_or_else(|| GoogleApiError::decode("Remote Config template: the answer is not JSON"))
}

/// The template without what is not content.
fn normalized(root: JsonText) -> JsonText {
    let root = dropping(root, |member| {
        member.is("version") || member.is("etag") || member.value.is_empty_collection()
    });
    map_members(root, |member| {
        if member.is("conditions") {
            map_items(member.value, normalized_condition)
        } else if member.is("parameters") {
            map_members(member.value, |parameter| {
                normalized_parameter(parameter.value)
            })
        } else if member.is("parameterGroups") {
            map_members(member.value, |group| normalized_group(group.value))
        } else {
            member.value
        }
    })
}

fn normalized_condition(node: JsonText) -> JsonText {
    let no_color = JsonText::string(RemoteConfigTagColor::Unspecified.raw());
    dropping(node, |member| {
        member.is("etag")
            || (member.is("tagColor") && member.value == no_color)
            || is_empty_description(member)
    })
}

fn normalized_group(node: JsonText) -> JsonText {
    let group = dropping(node, |member| {
        member.is("etag")
            || is_empty_description(member)
            || (member.is("parameters") && member.value.is_empty_collection())
    });
    map_members(group, |member| {
        if member.is("parameters") {
            map_members(member.value, |parameter| {
                normalized_parameter(parameter.value)
            })
        } else {
            member.value
        }
    })
}

fn normalized_parameter(node: JsonText) -> JsonText {
    let no_type = [
        JsonText::string("STRING"),
        JsonText::string(UNSPECIFIED_VALUE_TYPE),
    ];
    dropping(node, |member| {
        member.is("etag")
            || is_empty_description(member)
            || (member.is("conditionalValues") && member.value.is_empty_collection())
            || (member.is("valueType") && no_type.contains(&member.value))
    })
}

fn is_empty_description(member: &Member) -> bool {
    member.is("description") && member.value == JsonText::string("")
}

fn dropping(node: JsonText, is_dropped: impl Fn(&Member) -> bool) -> JsonText {
    match node {
        JsonText::Object(mut members) => {
            members.retain(|member| !is_dropped(member));
            JsonText::Object(members)
        }
        other => other,
    }
}

fn map_members(node: JsonText, transform: impl Fn(Member) -> JsonText) -> JsonText {
    match node {
        JsonText::Object(members) => JsonText::Object(
            members
                .into_iter()
                .map(|member| Member {
                    key: member.key.clone(),
                    value: transform(member),
                })
                .collect(),
        ),
        other => other,
    }
}

fn map_items(node: JsonText, transform: impl Fn(JsonText) -> JsonText) -> JsonText {
    match node {
        JsonText::Array(items) => JsonText::Array(items.into_iter().map(transform).collect()),
        other => other,
    }
}

#[cfg(test)]
pub(super) mod testing {
    use super::super::version::testing::version;
    use super::*;

    pub(crate) fn snapshot(number: &str, json: &str) -> RemoteConfigSnapshotInfo {
        remote_config_snapshot(version(number), json).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::super::version::testing::version;
    use super::testing::snapshot;
    use super::*;

    fn raw(json: &str) -> String {
        snapshot("1", json).raw_json
    }

    #[test]
    fn a_default_written_or_left_out_is_the_same_text() {
        let explicit = raw(
            r#"{"version": {"versionNumber": "9"}, "etag": "a", "parameterGroups": {},
                "conditions": [{"tagColor": "CONDITION_DISPLAY_COLOR_UNSPECIFIED", "name": "Beta", "description": "", "etag": "b"}],
                "parameters": {"p": {"valueType": "STRING", "description": "", "conditionalValues": {}, "etag": "c", "defaultValue": {"value": "x"}},
                               "q": {"valueType": "PARAMETER_VALUE_TYPE_UNSPECIFIED"}}}"#,
        );
        let implicit = raw(
            r#"{"parameters": {"q": {}, "p": {"defaultValue": {"value": "x"}}}, "conditions": [{"name": "Beta"}]}"#,
        );
        assert_eq!(explicit, implicit);
        assert_eq!(raw(r#"{"parameters": {}, "conditions": []}"#), "{}");
    }

    #[test]
    fn groups_are_normalized_with_their_parameters() {
        assert_eq!(
            raw(
                r#"{"parameterGroups": {"G": {"description": "", "etag": "e", "parameters": {"p": {"valueType": "STRING"}}},
                                        "Empty": {"parameters": {}}}}"#
            ),
            raw(r#"{"parameterGroups": {"Empty": {}, "G": {"parameters": {"p": {}}}}}"#)
        );
    }

    #[test]
    fn names_that_look_like_bookkeeping_are_content() {
        let text = raw(
            r#"{"parameters": {"etag": {"defaultValue": {"value": "1"}}, "version": {}, "description": {}},
                "parameterGroups": {"etag": {"parameters": {"valueType": {"description": "d"}}}}}"#,
        );
        for name in [
            r#""etag": {"#,
            r#""version": {}"#,
            r#""description": {}"#,
            r#""valueType": {"#,
        ] {
            assert!(text.contains(name), "{name} in {text}");
        }
    }

    #[test]
    fn a_field_the_core_does_not_know_is_in_the_text() {
        assert!(raw(r#"{"parameters": {"p": {"rollout": 1.10}}}"#).contains(r#""rollout": 1.10"#));
        assert!(raw(r#"{"parameters": {"p": {"valueType": "JSON"}}}"#).contains("JSON"));
    }

    #[test]
    fn what_is_not_a_template_is_refused_without_quoting_it() {
        for json in ["s3cret", "[]", r#"{"conditions": "s3cret"}"#] {
            let error = remote_config_snapshot(version("1"), json).err().unwrap();
            assert!(!error.to_string().contains("s3cret"), "{error}");
        }
        assert_eq!(raw(""), "{}");
    }
}
