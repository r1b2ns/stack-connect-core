//! A small, tolerant reader of the parts of a GitHub Actions workflow file the
//! core needs. Not a YAML parser: block mappings and sequences, inline lists,
//! quoted scalars and comments. Whoever uses it gives up (`None`) on anything
//! else rather than guess.

/// A line with content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Line<'a> {
    pub(crate) indent: usize,
    /// Without its indentation, comment and trailing spaces; never empty.
    pub(crate) text: &'a str,
}

/// `text` as `key: value` (the value empty after a bare `key:`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry<'a> {
    pub(crate) key: String,
    pub(crate) value: &'a str,
}

impl Entry<'_> {
    /// An anchor or an alias, which nothing here follows.
    pub(crate) fn is_reference(&self) -> bool {
        self.value.starts_with(['&', '*'])
    }

    /// A block scalar (`|`, `>-`): its text is on the lines below.
    pub(crate) fn is_block_scalar(&self) -> bool {
        self.value.starts_with(['|', '>'])
    }
}

/// The lines with content; `None` when one is indented with tabs.
pub(crate) fn significant_lines(yaml: &str) -> Option<Vec<Line<'_>>> {
    let mut lines = Vec::new();
    for raw in yaml.lines() {
        let content = raw.trim_start_matches([' ', '\t']);
        let indent = raw.len() - content.len();
        if raw.as_bytes()[..indent].contains(&b'\t') {
            return None;
        }
        let text = strip_comment(content).trim();
        if !matches!(text, "" | "---" | "...") {
            lines.push(Line { indent, text });
        }
    }
    Some(lines)
}

/// The lines after `index` that are deeper than `indent`: the block under it.
pub(crate) fn block_under<'a, 'b>(
    lines: &'b [Line<'a>],
    index: usize,
    indent: usize,
) -> &'b [Line<'a>] {
    let rest = lines.get(index + 1..).unwrap_or_default();
    let end = rest
        .iter()
        .position(|line| line.indent <= indent)
        .unwrap_or(rest.len());
    &rest[..end]
}

/// `text` without a `#` comment: at its start or after a blank, outside
/// quotes.
fn strip_comment(text: &str) -> &str {
    let mut quote = None;
    let mut previous = ' ';
    for (at, character) in text.char_indices() {
        match (quote, character) {
            (Some(open), _) => {
                if character == open {
                    quote = None;
                }
            }
            (None, '"' | '\'') if at == 0 || matches!(previous, ' ' | ':' | '[' | ',') => {
                quote = Some(character);
            }
            (None, '#') if at == 0 || matches!(previous, ' ' | '\t') => return &text[..at],
            _ => {}
        }
        previous = character;
    }
    text
}

/// `text` as a mapping entry, whose key may be quoted; `None` for a list item
/// or a plain scalar.
pub(crate) fn entry(text: &str) -> Option<Entry<'_>> {
    if text.starts_with('-') {
        return None;
    }
    let mut quote = None;
    for (at, character) in text.char_indices() {
        match (quote, character) {
            (Some(open), _) => {
                if character == open {
                    quote = None;
                }
            }
            (None, '"' | '\'') if at == 0 => quote = Some(character),
            (None, ':') => {
                let rest = &text[at + 1..];
                if !(rest.is_empty() || rest.starts_with(' ')) {
                    continue;
                }
                let key = unquote(text[..at].trim());
                return (!key.is_empty()).then(|| Entry {
                    key,
                    value: rest.trim(),
                });
            }
            _ => {}
        }
    }
    None
}

/// The entry on `line` when it is at `indent` and its key is `key`.
pub(crate) fn find<'a>(
    lines: &[Line<'a>],
    indent: usize,
    keys: &[&str],
) -> Option<(usize, Entry<'a>)> {
    lines.iter().enumerate().find_map(|(index, line)| {
        let entry = entry(line.text).filter(|_| line.indent == indent)?;
        keys.contains(&entry.key.as_str()).then_some((index, entry))
    })
}

/// The text of a list item (`- 'main'`).
pub(crate) fn list_item(text: &str) -> Option<String> {
    Some(unquote(text.strip_prefix('-')?.trim()))
}

/// The text of a quoted scalar; a plain one as is.
pub(crate) fn unquote(text: &str) -> String {
    let inner = |quote| text.strip_prefix(quote)?.strip_suffix(quote);
    if let Some(inner) = inner('\'') {
        return inner.replace("''", "'");
    }
    match inner('"') {
        Some(inner) => inner.replace("\\\"", "\"").replace("\\\\", "\\"),
        None => text.to_string(),
    }
}

/// The items of `[a, 'b']`; `None` when it is not closed or nests another.
pub(crate) fn inline_list(text: &str) -> Option<Vec<String>> {
    let inner = text.strip_prefix('[')?.strip_suffix(']')?;
    let mut items = Vec::new();
    let mut quote = None;
    let mut start = 0;
    for (at, character) in inner.char_indices() {
        match (quote, character) {
            (Some(open), _) => {
                if character == open {
                    quote = None;
                }
            }
            (None, '"' | '\'') => quote = Some(character),
            (None, '[' | '{') => return None,
            (None, ',') => {
                items.push(&inner[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    items.push(&inner[start..]);
    Some(
        items
            .into_iter()
            .map(|item| unquote(item.trim()))
            .filter(|item| !item.is_empty())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_go_unless_quoted_or_glued() {
        for (text, expected) in [
            ("a: b # note", "a: b "),
            ("# all of it", ""),
            ("a: 'x # y'", "a: 'x # y'"),
            ("a: b#c", "a: b#c"),
            ("a: it's # note", "a: it's "),
        ] {
            assert_eq!(strip_comment(text), expected);
        }
    }

    #[test]
    fn an_entry_needs_a_colon_and_a_space() {
        let entry = |text| entry(text).map(|e| (e.key, e.value.to_string()));
        let pair = |key: &str, value: &str| Some((key.to_string(), value.to_string()));
        assert_eq!(entry("name: CI"), pair("name", "CI"));
        assert_eq!(entry("'on': push"), pair("on", "push"));
        assert_eq!(entry("jobs:"), pair("jobs", ""));
        assert_eq!(
            entry("url: https://a.example"),
            pair("url", "https://a.example")
        );
        assert_eq!(entry("https://a.example"), None);
        assert_eq!(entry("- name: x"), None);
    }

    #[test]
    fn inline_lists_keep_quoted_commas() {
        assert_eq!(
            inline_list("[a, 'b, c', \"d\"]").unwrap(),
            ["a", "b, c", "d"]
        );
        assert_eq!(inline_list("[]").unwrap(), Vec::<String>::new());
        assert_eq!(inline_list("[a, b"), None);
        assert_eq!(inline_list("[a, [b]]"), None);
    }

    #[test]
    fn a_lone_quote_is_text() {
        assert_eq!(unquote("'"), "'");
        assert_eq!(unquote("'it''s'"), "it's");
        assert_eq!(unquote(r#""a \"b\"""#), r#"a "b""#);
    }
}
