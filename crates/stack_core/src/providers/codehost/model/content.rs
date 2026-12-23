//! The files of a repository.

use crate::providers::codehost::logic::natural_order;

/// The most bytes of a file shown (512 KB): a larger one is
/// [`CodeFileBody::TooLarge`].
pub(crate) const MAX_FILE_BYTES: usize = 512 * 1_024;
/// The bytes looked at for a NUL, as git does to tell a binary file.
const BINARY_SNIFF_BYTES: usize = 8_000;
/// The most characters of a README kept.
const MAX_README_CHARS: usize = 200_000;

/// One entry of a directory.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeTreeEntry {
    pub name: String,
    /// From the root, without a leading slash.
    pub path: String,
    pub kind: CodeTreeEntryKind,
    /// In bytes, when the listing says (GitHub).
    pub size_bytes: Option<i64>,
    pub web_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeTreeEntryKind {
    Directory,
    File,
    Symlink,
    /// Another repository pinned at a commit: not browsable here.
    Submodule,
}

/// Folders first, then the rest, each by name.
pub(crate) fn sort_entries(entries: &mut [CodeTreeEntry]) {
    entries.sort_by(|a, b| {
        let is_file = |entry: &CodeTreeEntry| entry.kind != CodeTreeEntryKind::Directory;
        is_file(a)
            .cmp(&is_file(b))
            .then_with(|| natural_order::compare(&a.name, &b.name))
    });
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeFileContent {
    pub path: String,
    pub body: CodeFileBody,
    pub web_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum CodeFileBody {
    Text {
        text: String,
    },
    /// Not UTF-8 text.
    Binary,
    /// Over 512 KB.
    TooLarge,
}

impl CodeFileBody {
    /// What `bytes` show as.
    pub(crate) fn of(bytes: Vec<u8>) -> Self {
        if bytes.len() > MAX_FILE_BYTES {
            return Self::TooLarge;
        }
        if bytes.iter().take(BINARY_SNIFF_BYTES).any(|byte| *byte == 0) {
            return Self::Binary;
        }
        match String::from_utf8(bytes) {
            Ok(text) => Self::Text { text },
            Err(_) => Self::Binary,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeReadme {
    /// `README.md`, `docs/README.md`.
    pub path: String,
    /// Markdown, usually; its first 200,000 characters.
    pub text: String,
    pub web_url: Option<String>,
}

impl CodeReadme {
    pub(crate) fn new(path: String, text: String, web_url: Option<String>) -> Self {
        let text = match text.char_indices().nth(MAX_README_CHARS) {
            Some((end, _)) => text[..end].to_string(),
            None => text,
        };
        Self {
            path,
            text,
            web_url,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_shows_as_text_binary_or_too_large() {
        assert_eq!(
            CodeFileBody::of("olá\n".into()),
            CodeFileBody::Text {
                text: "olá\n".into()
            }
        );
        assert_eq!(CodeFileBody::of(vec![b'a', 0, b'b']), CodeFileBody::Binary);
        assert_eq!(CodeFileBody::of(vec![0xff, 0xfe]), CodeFileBody::Binary);
        assert!(matches!(
            CodeFileBody::of(vec![b'a'; MAX_FILE_BYTES]),
            CodeFileBody::Text { .. }
        ));
        assert_eq!(
            CodeFileBody::of(vec![b'a'; MAX_FILE_BYTES + 1]),
            CodeFileBody::TooLarge
        );
    }

    #[test]
    fn folders_come_first_and_numbers_read_as_numbers() {
        let entry = |name: &str, kind| CodeTreeEntry {
            name: name.into(),
            path: name.into(),
            kind,
            size_bytes: None,
            web_url: None,
        };
        let mut entries = vec![
            entry("file10", CodeTreeEntryKind::File),
            entry("file2", CodeTreeEntryKind::File),
            entry("Zeta", CodeTreeEntryKind::Directory),
            entry("alpha", CodeTreeEntryKind::Directory),
        ];
        sort_entries(&mut entries);
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Zeta", "file2", "file10"]);
    }

    #[test]
    fn a_long_readme_is_cut_on_a_character() {
        let readme = CodeReadme::new("README.md".into(), "é".repeat(MAX_README_CHARS + 1), None);
        assert_eq!(readme.text.chars().count(), MAX_README_CHARS);
    }
}
