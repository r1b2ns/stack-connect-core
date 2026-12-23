//! Azure DevOps writes descriptions and comments in HTML: they are shown, and
//! typed, as plain text.

/// The entities its editor writes. `&amp;` is one of them: `&amp;lt;` is the
/// text `&lt;`.
const ENTITIES: [(&str, char); 7] = [
    ("&nbsp;", ' '),
    ("&lt;", '<'),
    ("&gt;", '>'),
    ("&quot;", '"'),
    ("&#39;", '\''),
    ("&apos;", '\''),
    ("&amp;", '&'),
];

/// The text of `html`: line breaks and list items kept, the other tags
/// dropped. `None` when nothing is left.
pub(crate) fn plain_text(html: &str) -> Option<String> {
    let mut text = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(['<', '&']) {
        text.push_str(&rest[..at]);
        rest = &rest[at..];
        let tag_end = rest.starts_with('<').then(|| rest.find('>')).flatten();
        if let Some(end) = tag_end {
            text.push_str(tag_text(&rest[1..end]));
            rest = &rest[end + 1..];
        } else if let Some((entity, character)) =
            ENTITIES.iter().find(|(entity, _)| rest.starts_with(entity))
        {
            text.push(*character);
            rest = &rest[entity.len()..];
        } else {
            // Neither a tag nor an entity: both are one byte.
            text.push_str(&rest[..1]);
            rest = &rest[1..];
        }
    }
    text.push_str(rest);

    let mut lines: Vec<&str> = Vec::new();
    let mut blank = 0;
    for line in text.trim().split('\n') {
        blank = if line.is_empty() { blank + 1 } else { 0 };
        // One blank line in a row is enough.
        if blank < 2 {
            lines.push(line);
        }
    }
    let text = lines.join("\n");
    (!text.is_empty()).then_some(text)
}

/// What a tag, without its brackets, leaves in the text.
fn tag_text(tag: &str) -> &'static str {
    let (slash, name) = match tag.strip_prefix('/') {
        Some(name) => ("/", name),
        None => ("", tag),
    };
    let end = name
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(name.len());
    match format!("{slash}{}", name[..end].to_ascii_lowercase()).as_str() {
        "br" | "/p" | "/div" | "/li" | "/h1" | "/h2" | "/h3" | "/h4" | "/h5" | "/h6" => "\n",
        "li" => "- ",
        _ => "",
    }
}

/// `text` as the HTML Azure DevOps stores. Markdown marks stay as typed.
pub(crate) fn from_plain_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\n', "<br>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_description_keeps_its_lines_and_loses_its_tags() {
        for (html, expected) in [
            ("<div>First</div><div>Second</div>", "First\nSecond"),
            ("One<br>Two<br/>Three<BR />Four", "One\nTwo\nThree\nFour"),
            (
                "<ul><li>Café</li><li class=\"x\">Tea</li></ul>",
                "- Café\n- Tea",
            ),
            (
                "<h2 id=a>Title</h2><p>Go <a href=\"https://example.com\">there</a>.</p>",
                "Title\nGo there.",
            ),
            ("<p>a</p><br><br><br><p>b</p>", "a\n\nb"),
            (
                "1 &lt; 2 &amp;&amp; &quot;x&quot;&nbsp;&#39;y&#39;",
                "1 < 2 && \"x\" 'y'",
            ),
            ("&amp;lt;b&amp;gt;", "&lt;b&gt;"),
            ("a < b & c &unknown;", "a < b & c &unknown;"),
            ("<link rel=x>plain", "plain"),
        ] {
            assert_eq!(plain_text(html).as_deref(), Some(expected), "{html}");
        }
    }

    #[test]
    fn nothing_to_read_is_no_text() {
        for html in ["", "<div><br></div>", "&nbsp;", "<>", "<é>"] {
            assert_eq!(plain_text(html), None, "{html}");
        }
    }

    #[test]
    fn what_is_typed_comes_back_as_typed() {
        for text in ["Tom & \"Jerry\" <b>\n- [ ] one\n\nend", "a &lt; b", "plain"] {
            assert_eq!(plain_text(&from_plain_text(text)).as_deref(), Some(text));
        }
        assert_eq!(from_plain_text("a\r\nb"), "a<br>b");
    }
}
