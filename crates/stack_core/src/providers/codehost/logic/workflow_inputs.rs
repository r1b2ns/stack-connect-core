//! Whether a GitHub Actions workflow can be started by hand, and with what.

use super::workflow_yaml::{
    block_under, entry, find, inline_list, list_item, significant_lines, unquote, Line,
};
use crate::providers::codehost::model::pipelines::{CodeWorkflowInput, CodeWorkflowInputKind};

const DISPATCH: &str = "workflow_dispatch";

/// The inputs of a GitHub Actions workflow file that can be started by hand
/// (`on: workflow_dispatch`): empty when it takes none, `None` when it cannot
/// be, or when the file is too unusual to be read safely (a workflow is left
/// out rather than offered with a wrong form).
#[uniffi::export]
pub fn code_workflow_inputs(yaml: String) -> Option<Vec<CodeWorkflowInput>> {
    parse(&yaml)
}

/// Whether `value` (or the input's default when blank or `None`) can be sent:
/// present when required, one of the options of a choice, `true` or `false`
/// for a boolean, a number for a number.
#[uniffi::export]
pub fn code_workflow_input_accepts(input: CodeWorkflowInput, value: Option<String>) -> bool {
    let value = value
        .filter(|value| !value.is_empty())
        .or(input.default_value)
        .unwrap_or_default();
    if value.is_empty() {
        return !input.is_required;
    }
    match input.kind {
        CodeWorkflowInputKind::Text => true,
        CodeWorkflowInputKind::Choice => input.options.contains(&value),
        CodeWorkflowInputKind::Boolean => matches!(value.as_str(), "true" | "false"),
        CodeWorkflowInputKind::Number => value.trim().parse::<f64>().is_ok_and(|n| n.is_finite()),
    }
}

fn parse(yaml: &str) -> Option<Vec<CodeWorkflowInput>> {
    let lines = significant_lines(yaml)?;
    // `true` is how YAML 1.1 reads a bare `on`.
    let (on_index, on) = find(&lines, 0, &["on", "true"])?;
    if !on.value.is_empty() {
        return declares_dispatch(on.value).then(Vec::new);
    }
    let events = block_under(&lines, on_index, 0);
    let event_indent = events.first()?.indent;
    if events.first()?.text.starts_with('-') {
        return events
            .iter()
            .filter(|line| line.indent == event_indent)
            .filter_map(|line| list_item(line.text))
            .any(|event| event == DISPATCH)
            .then(Vec::new);
    }
    let (dispatch_index, dispatch) = find(events, event_indent, &[DISPATCH])?;
    if !dispatch.value.is_empty() {
        // `{}`, `null` or `~`.
        return Some(Vec::new());
    }
    let fields = block_under(events, dispatch_index, event_indent);
    let Some(field_indent) = fields.first().map(|line| line.indent) else {
        return Some(Vec::new());
    };
    let Some((inputs_index, inputs)) = find(fields, field_indent, &["inputs"]) else {
        return Some(Vec::new());
    };
    match inputs.value {
        "" => parse_inputs(block_under(fields, inputs_index, field_indent)),
        "{}" => Some(Vec::new()),
        _ => None,
    }
}

/// `workflow_dispatch`, `[push, workflow_dispatch]` or
/// `{ workflow_dispatch: … }`.
fn declares_dispatch(value: &str) -> bool {
    if value.starts_with('[') {
        inline_list(value).is_some_and(|events| events.iter().any(|event| event == DISPATCH))
    } else if value.starts_with('{') {
        value.contains(DISPATCH)
    } else {
        unquote(value) == DISPATCH
    }
}

fn parse_inputs(lines: &[Line<'_>]) -> Option<Vec<CodeWorkflowInput>> {
    let Some(indent) = lines.first().map(|line| line.indent) else {
        return Some(Vec::new());
    };
    let mut inputs = Vec::new();
    let mut index = 0;
    while let Some(line) = lines.get(index) {
        let input = entry(line.text).filter(|_| line.indent == indent)?;
        if !matches!(input.value, "" | "{}") {
            return None;
        }
        let fields = block_under(lines, index, indent);
        inputs.push(parse_input(input.key, fields)?);
        index += 1 + fields.len();
    }
    Some(inputs)
}

fn parse_input(name: String, lines: &[Line<'_>]) -> Option<CodeWorkflowInput> {
    let mut summary = None;
    let mut kind = String::new();
    let mut default_value = None;
    let mut is_required = false;
    let mut options = Vec::new();

    let indent = lines.first().map_or(0, |line| line.indent);
    let mut index = 0;
    while let Some(line) = lines.get(index) {
        let field = entry(line.text).filter(|_| line.indent == indent)?;
        index += 1;
        let start = index;
        // A list may sit at the indentation of its own field.
        while lines.get(index).is_some_and(|line| {
            line.indent > indent || (line.indent == indent && line.text.starts_with('-'))
        }) {
            index += 1;
        }
        let nested = &lines[start..index];
        if field.is_reference() {
            return None;
        }
        match field.key.as_str() {
            "options" if field.value.is_empty() => {
                options = nested
                    .iter()
                    .map(|line| list_item(line.text))
                    .collect::<Option<Vec<_>>>()?;
                options.retain(|option| !option.is_empty());
            }
            "options" => options = inline_list(field.value)?,
            "description" if field.value.is_empty() || field.is_block_scalar() => {
                let lines: Vec<_> = nested.iter().map(|line| line.text).collect();
                summary = Some(lines.join(" "));
            }
            _ if field.value.is_empty() => {}
            "description" => summary = Some(unquote(field.value)),
            "type" => kind = unquote(field.value).to_lowercase(),
            "default" => default_value = Some(unquote(field.value)),
            "required" => is_required = unquote(field.value).eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    let kind = match kind.as_str() {
        // A choice without options is free text.
        "choice" if !options.is_empty() => CodeWorkflowInputKind::Choice,
        "boolean" => CodeWorkflowInputKind::Boolean,
        "number" => CodeWorkflowInputKind::Number,
        _ => CodeWorkflowInputKind::Text,
    };
    if kind == CodeWorkflowInputKind::Boolean {
        default_value = default_value.map(|value| value.eq_ignore_ascii_case("true").to_string());
    }
    if kind != CodeWorkflowInputKind::Choice {
        options.clear();
    }
    Some(CodeWorkflowInput {
        name,
        summary: summary.filter(|summary| !summary.is_empty()),
        kind,
        default_value,
        options,
        is_required,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_startable(yaml: &str) -> bool {
        parse(yaml) == Some(vec![])
    }

    #[test]
    fn the_event_is_found_in_every_form() {
        for yaml in [
            "on: workflow_dispatch\njobs:\n  a:\n    runs-on: x\n",
            "on: [push, workflow_dispatch]\n",
            "'on': 'workflow_dispatch'\n",
            "true: workflow_dispatch\n",
            "on: { workflow_dispatch: {} }\n",
            "on:\n  - push\n  - workflow_dispatch\n",
            "on:\n  push:\n    branches: [main]\n  workflow_dispatch:\njobs:\n  a:\n    runs-on: x\n",
            "on:\n  workflow_dispatch: {}\n",
            "on:\n  workflow_dispatch:\n    inputs: {}\n",
        ] {
            assert!(is_startable(yaml), "{yaml}");
        }
    }

    #[test]
    fn other_workflows_cannot_be_started() {
        for yaml in [
            "on: push\n",
            "on: [push, pull_request]\n",
            "on:\n  - push\n",
            "name: no trigger\njobs:\n  a:\n    runs-on: x\n",
            // A branch named like the event is not the event.
            "on:\n  push:\n    branches:\n      - workflow_dispatch\n",
            "",
        ] {
            assert_eq!(parse(yaml), None, "{yaml}");
        }
    }

    #[test]
    fn every_kind_of_input_is_read() {
        let yaml = r#"
name: Release
on:
  push:
    tags: ['v*']
  workflow_dispatch:
    inputs:
      edition:
        description: "Edition to build"
        required: true
        type: choice
        options:
          - aurora
          - 'aurora-qa'
      skip_tests:
        description: Skip the test step # a comment
        type: boolean
        default: True
      build_count:
        type: number
        default: 3
      environment:
        type: environment
        required: false
      notes:
        description: |
          What to test
          in this build
      flavor:
        type: choice
        options: [debug, release]
        default: release
      odd:
        type: choice
jobs:
  build:
    runs-on: macos-15
"#;
        let input = |name: &str, kind| CodeWorkflowInput {
            name: name.into(),
            summary: None,
            kind,
            default_value: None,
            options: vec![],
            is_required: false,
        };
        use CodeWorkflowInputKind::{Boolean, Choice, Number, Text};
        assert_eq!(
            code_workflow_inputs(yaml.into()).unwrap(),
            [
                CodeWorkflowInput {
                    summary: Some("Edition to build".into()),
                    options: vec!["aurora".into(), "aurora-qa".into()],
                    is_required: true,
                    ..input("edition", Choice)
                },
                CodeWorkflowInput {
                    summary: Some("Skip the test step".into()),
                    default_value: Some("true".into()),
                    ..input("skip_tests", Boolean)
                },
                CodeWorkflowInput {
                    default_value: Some("3".into()),
                    ..input("build_count", Number)
                },
                input("environment", Text),
                CodeWorkflowInput {
                    summary: Some("What to test in this build".into()),
                    ..input("notes", Text)
                },
                CodeWorkflowInput {
                    default_value: Some("release".into()),
                    options: vec!["debug".into(), "release".into()],
                    ..input("flavor", Choice)
                },
                input("odd", Text),
            ]
        );
    }

    #[test]
    fn files_that_cannot_be_followed_are_left_out() {
        for yaml in [
            "on:\n\tworkflow_dispatch:\n",
            "on:\n  workflow_dispatch:\n    inputs: *shared\n",
            "on:\n  workflow_dispatch:\n    inputs:\n      a:\n        type: &t string\n",
            "on:\n  workflow_dispatch:\n    inputs:\n      a: { type: string }\n",
            "on:\n  workflow_dispatch:\n    inputs:\n      a:\n        options:\n          x: y\n",
        ] {
            assert_eq!(parse(yaml), None, "{yaml}");
        }
    }

    #[test]
    fn a_value_is_checked_against_its_kind() {
        let accepts = |kind, required, default: Option<&str>, value: Option<&str>| {
            code_workflow_input_accepts(
                CodeWorkflowInput {
                    name: "i".into(),
                    summary: None,
                    kind,
                    default_value: default.map(str::to_string),
                    options: vec!["a".into(), "b".into()],
                    is_required: required,
                },
                value.map(str::to_string),
            )
        };
        use CodeWorkflowInputKind::{Boolean, Choice, Number, Text};
        assert!(!accepts(Choice, true, None, None));
        assert!(accepts(Choice, true, Some("a"), None), "the default");
        assert!(!accepts(Choice, true, None, Some("z")));
        assert!(accepts(Choice, true, None, Some("b")));
        assert!(accepts(Number, false, None, Some("")));
        assert!(accepts(Number, false, None, Some("2.5")));
        assert!(!accepts(Number, false, None, Some("two")));
        assert!(!accepts(Number, false, None, Some("inf")));
        assert!(accepts(Boolean, false, None, Some("false")));
        assert!(!accepts(Boolean, false, None, Some("no")));
        assert!(accepts(Text, true, None, Some("x")));
    }
}
