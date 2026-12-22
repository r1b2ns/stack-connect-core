//! JSON kept as its own text: numbers, strings and literals stay exactly as
//! written (`1.10`, `12345678901234567890`, `\u00e9`), which decoding into
//! numbers and strings would change. A Remote Config template is read and
//! written through it, so nothing the core does not know is altered.

/// Deeper text is not treated as JSON (reading it is recursive).
const MAX_DEPTH: usize = 200;
const INDENT: &str = "  ";

/// A JSON value as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum JsonText {
    /// Members in order; a repeated key is kept.
    Object(Vec<Member>),
    Array(Vec<JsonText>),
    /// A string (quotes included), a number, `true`, `false` or `null`.
    Scalar(String),
}

/// One member of an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Member {
    /// The key with its quotes, as written.
    pub(super) key: String,
    pub(super) value: JsonText,
}

impl Member {
    /// A member with an unescaped `name`.
    pub(super) fn new(name: &str, value: JsonText) -> Self {
        Self {
            key: quote(name),
            value,
        }
    }

    /// The unescaped key; `None` when it has an unpaired surrogate.
    pub(super) fn name(&self) -> Option<String> {
        unquote(&self.key)
    }

    /// Whether the key is `name`, for names that need no escaping.
    pub(super) fn is(&self, name: &str) -> bool {
        self.key
            .strip_prefix('"')
            .and_then(|key| key.strip_suffix('"'))
            == Some(name)
    }
}

/// `text` as a JSON string, quotes included.
pub(super) fn quote(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

fn unquote(literal: &str) -> Option<String> {
    serde_json::from_str(literal).ok()
}

impl JsonText {
    /// A string value.
    pub(super) fn string(text: &str) -> Self {
        Self::Scalar(quote(text))
    }

    /// Reads a whole document, strictly (RFC 8259); `None` when `text` is not
    /// valid JSON or nests deeper than [`MAX_DEPTH`].
    pub(super) fn parse(text: &str) -> Option<Self> {
        let mut parser = Parser { text, index: 0 };
        let node = parser.value(0)?;
        parser.skip_whitespace();
        (parser.index == text.len()).then_some(node)
    }

    pub(super) fn members(&self) -> Option<&[Member]> {
        match self {
            Self::Object(members) => Some(members),
            _ => None,
        }
    }

    pub(super) fn items(&self) -> Option<&[JsonText]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The unescaped text of a string.
    pub(super) fn as_string(&self) -> Option<String> {
        match self {
            Self::Scalar(text) if text.starts_with('"') => unquote(text),
            _ => None,
        }
    }

    pub(super) fn is_null(&self) -> bool {
        matches!(self, Self::Scalar(text) if text == "null")
    }

    pub(super) fn is_empty_collection(&self) -> bool {
        match self {
            Self::Object(members) => members.is_empty(),
            Self::Array(items) => items.is_empty(),
            Self::Scalar(_) => false,
        }
    }

    /// The value on one line, members in order.
    pub(super) fn compact(&self) -> String {
        let mut out = String::new();
        self.write_compact(&mut out);
        out
    }

    fn write_compact(&self, out: &mut String) {
        match self {
            Self::Scalar(text) => out.push_str(text),
            Self::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write_compact(out);
                }
                out.push(']');
            }
            Self::Object(members) => {
                out.push('{');
                for (index, member) in members.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&member.key);
                    out.push(':');
                    member.value.write_compact(out);
                }
                out.push('}');
            }
        }
    }

    /// The value indented by two spaces with the keys of every object sorted,
    /// so two texts with the same content are the same text. Arrays keep
    /// their order: it matters.
    pub(super) fn canonical(&self) -> String {
        let mut out = String::new();
        self.write_canonical(0, &mut out);
        out
    }

    fn write_canonical(&self, indent: usize, out: &mut String) {
        match self {
            Self::Scalar(text) => out.push_str(text),
            Self::Array(items) => write_items(items, ('[', ']'), indent, out, |item, out| {
                item.write_canonical(indent + 1, out);
            }),
            Self::Object(members) => {
                let mut sorted: Vec<&Member> = members.iter().collect();
                // Stable: a repeated key keeps its own order.
                sorted.sort_by(|a, b| a.key.cmp(&b.key));
                write_items(&sorted, ('{', '}'), indent, out, |member, out| {
                    out.push_str(&member.key);
                    out.push_str(": ");
                    member.value.write_canonical(indent + 1, out);
                });
            }
        }
    }
}

fn write_items<T>(
    items: &[T],
    (open, close): (char, char),
    indent: usize,
    out: &mut String,
    write: impl Fn(&T, &mut String),
) {
    out.push(open);
    for (index, item) in items.iter().enumerate() {
        out.push_str(if index == 0 { "\n" } else { ",\n" });
        out.push_str(&INDENT.repeat(indent + 1));
        write(item, out);
    }
    if !items.is_empty() {
        out.push('\n');
        out.push_str(&INDENT.repeat(indent));
    }
    out.push(close);
}

/// `text` re-indented with sorted keys; `None` when it is not valid JSON.
/// Numbers and strings stay exactly as written.
#[uniffi::export]
pub fn format_json(text: &str) -> Option<String> {
    JsonText::parse(text).map(|node| node.canonical())
}

struct Parser<'a> {
    text: &'a str,
    /// Always on a character boundary: only ASCII bytes are stepped over one
    /// at a time outside strings, and a string ends at an ASCII quote.
    index: usize,
}

impl Parser<'_> {
    fn current(&self) -> Option<u8> {
        self.text.as_bytes().get(self.index).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.current(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.index += 1;
        }
    }

    /// Skips spaces, then consumes `byte` when it is next.
    fn consume(&mut self, byte: u8) -> bool {
        self.skip_whitespace();
        let found = self.current() == Some(byte);
        if found {
            self.index += 1;
        }
        found
    }

    fn since(&self, start: usize) -> Option<String> {
        self.text.get(start..self.index).map(str::to_string)
    }

    fn value(&mut self, depth: usize) -> Option<JsonText> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.skip_whitespace();
        match self.current()? {
            b'{' => self.object(depth),
            b'[' => self.array(depth),
            b'"' => self.string().map(JsonText::Scalar),
            b't' => self.literal("true"),
            b'f' => self.literal("false"),
            b'n' => self.literal("null"),
            _ => self.number(),
        }
    }

    fn object(&mut self, depth: usize) -> Option<JsonText> {
        self.index += 1;
        let mut members = Vec::new();
        if self.consume(b'}') {
            return Some(JsonText::Object(members));
        }
        loop {
            self.skip_whitespace();
            let key = self.string()?;
            if !self.consume(b':') {
                return None;
            }
            let value = self.value(depth + 1)?;
            members.push(Member { key, value });
            if self.consume(b',') {
                continue;
            }
            return self.consume(b'}').then_some(JsonText::Object(members));
        }
    }

    fn array(&mut self, depth: usize) -> Option<JsonText> {
        self.index += 1;
        let mut items = Vec::new();
        if self.consume(b']') {
            return Some(JsonText::Array(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            if self.consume(b',') {
                continue;
            }
            return self.consume(b']').then_some(JsonText::Array(items));
        }
    }

    fn literal(&mut self, literal: &str) -> Option<JsonText> {
        self.text.get(self.index..)?.strip_prefix(literal)?;
        self.index += literal.len();
        Some(JsonText::Scalar(literal.to_string()))
    }

    fn string(&mut self) -> Option<String> {
        let start = self.index;
        if self.current() != Some(b'"') {
            return None;
        }
        self.index += 1;
        loop {
            let byte = self.current()?;
            self.index += 1;
            match byte {
                b'"' => return self.since(start),
                b'\\' => self.escape()?,
                0..=0x1f => return None,
                _ => {}
            }
        }
    }

    fn escape(&mut self) -> Option<()> {
        let escaped = self.current()?;
        self.index += 1;
        if escaped == b'u' {
            let digits = self.text.as_bytes().get(self.index..self.index + 4)?;
            if !digits.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            self.index += 4;
            return Some(());
        }
        b"\"\\/bfnrt".contains(&escaped).then_some(())
    }

    fn number(&mut self) -> Option<JsonText> {
        let start = self.index;
        if self.current() == Some(b'-') {
            self.index += 1;
        }
        if self.current() == Some(b'0') {
            self.index += 1;
        } else {
            self.digits()?;
        }
        if self.current() == Some(b'.') {
            self.index += 1;
            self.digits()?;
        }
        if matches!(self.current(), Some(b'e' | b'E')) {
            self.index += 1;
            if matches!(self.current(), Some(b'+' | b'-')) {
                self.index += 1;
            }
            self.digits()?;
        }
        self.since(start).map(JsonText::Scalar)
    }

    /// `None` when there is no digit.
    fn digits(&mut self) -> Option<()> {
        let start = self.index;
        while self.current().is_some_and(|byte| byte.is_ascii_digit()) {
            self.index += 1;
        }
        (self.index > start).then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_sorted_and_arrays_keep_their_order() {
        assert_eq!(
            format_json(r#"{"b":[3,1],"a":{"d":null,"c":true}}"#).unwrap(),
            "{\n  \"a\": {\n    \"c\": true,\n    \"d\": null\n  },\n  \"b\": [\n    3,\n    1\n  ]\n}"
        );
        assert_eq!(format_json(" { } ").unwrap(), "{}");
        assert_eq!(format_json("[\n]").unwrap(), "[]");
        assert_eq!(format_json("[{},[]]").unwrap(), "[\n  {},\n  []\n]");
    }

    #[test]
    fn numbers_and_strings_stay_as_written() {
        for text in [
            "1.10",
            "12345678901234567890",
            "-0",
            "1E+5",
            r#""\u00e9 \/ é 😀""#,
            "true",
            "null",
        ] {
            assert_eq!(format_json(text).as_deref(), Some(text));
        }
    }

    #[test]
    fn a_repeated_key_is_kept_in_its_order() {
        assert_eq!(
            format_json(r#"{"b":2,"a":2,"a":1}"#).unwrap(),
            "{\n  \"a\": 2,\n  \"a\": 1,\n  \"b\": 2\n}"
        );
    }

    #[test]
    fn what_is_not_json_is_refused() {
        for text in [
            "",
            " ",
            "{",
            "[1,]",
            r#"{"a":1,}"#,
            r#"{"a" 1}"#,
            r#"{a:1}"#,
            "01",
            "1.",
            ".5",
            "+1",
            "1e",
            "-",
            "tru",
            "nul",
            "'a'",
            "\"a",
            "\"\\x\"",
            "\"\\u12g4\"",
            "\"\\u12",
            "\"a\nb\"",
            "{} {}",
            "1 2",
            "NaN",
            "é",
            "\"\\",
            "\"\\ué000\"",
        ] {
            assert_eq!(format_json(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_depth_is_bounded() {
        let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(format_json(&nested(MAX_DEPTH + 1)).is_some());
        assert_eq!(format_json(&nested(MAX_DEPTH + 2)), None);
        assert_eq!(format_json(&"[".repeat(1_000_000)), None);
    }

    #[test]
    fn compact_text_round_trips() {
        let text = r#"{"b":[1.10,{"x":"é"}],"a":{},"a":null}"#;
        assert_eq!(JsonText::parse(text).unwrap().compact(), text);
    }

    #[test]
    fn keys_are_compared_unescaped() {
        let member = Member::new("a \"b\"", JsonText::string("x"));
        assert_eq!(member.name().as_deref(), Some("a \"b\""));
        assert!(Member::new("etag", JsonText::string("x")).is("etag"));
    }
}
