//! How to show the change from one text value to another.

use super::json_text::format_json;
use super::line_diff::{diff, lines, TextDiffHunk};

/// The longest text shown in place, on one line, in characters.
const MAX_SHORT_CHARS: usize = 80;
/// The most lines of one side compared.
const MAX_LINES: usize = 5_000;
/// The longest line compared, in bytes: a viewer cuts longer ones, and a
/// change past the cut would not show.
const MAX_LINE_BYTES: usize = 1_000;

/// How to show the change from one text to another.
///
/// Append only: both bindings encode a variant by its position.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum RemoteConfigTextChange {
    /// Both fit on a line: the two values, one under the other.
    Short,
    /// The same content with other spacing, line endings or (JSON) key order.
    FormattingOnly,
    /// Line by line. `is_json`: both sides were re-indented with sorted keys
    /// first (see [`crate::format_json`]).
    Lines {
        hunks: Vec<TextDiffHunk>,
        is_json: bool,
    },
    /// Too long to compare line by line: show the two whole texts.
    TooLarge,
}

/// The change from `old` to `new`. `is_json`: compare them as JSON when both
/// are.
#[uniffi::export]
pub fn remote_config_text_change(old: &str, new: &str, is_json: bool) -> RemoteConfigTextChange {
    let formatted = if is_json {
        format_json(old).zip(format_json(new))
    } else {
        None
    };
    if formatted.as_ref().is_some_and(|(old, new)| old == new) {
        return RemoteConfigTextChange::FormattingOnly;
    }
    if is_short(old) && is_short(new) {
        return RemoteConfigTextChange::Short;
    }
    match &formatted {
        Some((old, new)) => line_change(old, new, true),
        None => line_change(old, new, false),
    }
}

/// The line-by-line change alone, whatever the length of the texts: for two
/// whole templates (`raw_json` of two snapshots, with `is_json`) or a value
/// opened on its own. `is_json` only marks the result.
#[uniffi::export]
pub fn remote_config_line_change(old: &str, new: &str, is_json: bool) -> RemoteConfigTextChange {
    line_change(old, new, is_json)
}

fn line_change(old: &str, new: &str, is_json: bool) -> RemoteConfigTextChange {
    let (old, new) = (lines(old), lines(new));
    let is_long = |line: &&str| line.len() > MAX_LINE_BYTES;
    if old.len().max(new.len()) > MAX_LINES || old.iter().chain(&new).any(is_long) {
        return RemoteConfigTextChange::TooLarge;
    }
    let hunks = diff(&old, &new);
    if hunks.is_empty() {
        // Lines are compared without their endings and the final break.
        RemoteConfigTextChange::FormattingOnly
    } else {
        RemoteConfigTextChange::Lines { hunks, is_json }
    }
}

fn is_short(text: &str) -> bool {
    !text.contains('\n') && text.chars().nth(MAX_SHORT_CHARS).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_lines(change: &RemoteConfigTextChange, json: bool) -> bool {
        matches!(change, RemoteConfigTextChange::Lines { is_json, .. } if *is_json == json)
    }

    #[test]
    fn short_texts_are_shown_in_place() {
        let at_limit = "é".repeat(MAX_SHORT_CHARS);
        assert_eq!(
            remote_config_text_change("a", &at_limit, false),
            RemoteConfigTextChange::Short
        );
        assert!(is_lines(
            &remote_config_text_change("a", &format!("{at_limit}x"), false),
            false
        ));
        assert!(is_lines(
            &remote_config_text_change("a", "a\nb", false),
            false
        ));
        assert_eq!(
            remote_config_text_change(r#"{"a":1}"#, r#"{"a":2}"#, true),
            RemoteConfigTextChange::Short
        );
    }

    #[test]
    fn json_with_the_same_content_is_only_formatting() {
        let (old, new) = (r#"{"a":1,"b":[1,2]}"#, "{ \"b\": [1, 2],\n \"a\": 1 }");
        assert_eq!(
            remote_config_text_change(old, new, true),
            RemoteConfigTextChange::FormattingOnly
        );
        assert!(is_lines(&remote_config_text_change(old, new, false), false));
        assert_ne!(
            remote_config_text_change(old, "{\"b\": [2, 1],\n\"a\": 1}", true),
            RemoteConfigTextChange::FormattingOnly
        );
        assert_eq!(
            remote_config_text_change("a\nb", "a\r\nb\n", false),
            RemoteConfigTextChange::FormattingOnly
        );
    }

    #[test]
    fn long_json_is_compared_formatted_and_invalid_json_as_text() {
        let padding = "x".repeat(90);
        let old = format!(r#"{{"b":1,"a":"{padding}"}}"#);
        let new = format!(r#"{{"a":"{padding}","b":2}}"#);
        let RemoteConfigTextChange::Lines { hunks, is_json } =
            remote_config_text_change(&old, &new, true)
        else {
            panic!("not a line diff");
        };
        assert!(is_json);
        let changed: Vec<&str> = hunks[0]
            .lines
            .iter()
            .filter(|line| line.old_number.is_none() || line.new_number.is_none())
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(changed, [r#"  "b": 1"#, r#"  "b": 2"#]);
        assert!(is_lines(
            &remote_config_text_change(&old, &new.replace('}', ""), true),
            false
        ));
    }

    #[test]
    fn what_is_too_long_is_not_compared() {
        let many = |count: usize| "a\n".repeat(count);
        assert!(is_lines(
            &remote_config_line_change(&many(MAX_LINES), "b", false),
            false
        ));
        assert_eq!(
            remote_config_line_change(&many(MAX_LINES + 1), "b", false),
            RemoteConfigTextChange::TooLarge
        );
        let line = "a".repeat(MAX_LINE_BYTES);
        assert!(is_lines(&remote_config_line_change(&line, "b", true), true));
        assert_eq!(
            remote_config_line_change("b", &format!("{line}a"), false),
            RemoteConfigTextChange::TooLarge
        );
    }
}
