//! Unified diffs read from a host's patch, and diffs worked out from two
//! texts when the host sends none.

use crate::providers::codehost::model::history::{
    CodeDiff, CodeDiffHunk, CodeDiffLine, CodeDiffLineKind, CodeFileChange,
};
use crate::providers::firebase::remote_config::line_diff::{self, TextDiffLineKind};

/// The most bytes of a patch, or of one side of a diff, that are read.
pub(crate) const MAX_BYTES: usize = 1_048_576;
/// The most lines of one side of a diff that are compared.
const MAX_LINES: usize = 10_000;
const BINARY_SNIFF_BYTES: usize = 8_000;

/// Reads the unified diff of one file: hunks only (GitHub's `patch`, GitLab's
/// `diff`) or a whole `git diff` section, whose headers are skipped. A
/// "Binary files … differ" section is a binary diff. Reads the first file of
/// a diff of several.
#[uniffi::export]
pub fn code_unified_diff(patch: String) -> CodeDiff {
    if patch.len() > MAX_BYTES {
        return CodeDiff::too_large();
    }
    parse(&patch)
}

/// The diff of `file` from the patch its host sent; empty when it only moved,
/// binary or too large when the host left it out for that. Azure DevOps sends
/// none: read it through the client.
#[uniffi::export]
pub fn code_file_diff(file: CodeFileChange) -> CodeDiff {
    if file.is_binary {
        return CodeDiff::binary();
    }
    match file.patch {
        Some(patch) if !patch.is_empty() => code_unified_diff(patch),
        _ if file.is_too_large => CodeDiff::too_large(),
        _ => CodeDiff::default(),
    }
}

/// The diff from `old` to `new`, for a host that sends the contents of a file
/// but no patch. `None` for a side that does not exist: an added or a deleted
/// file.
#[uniffi::export]
pub fn code_contents_diff(old: Option<Vec<u8>>, new: Option<Vec<u8>>) -> CodeDiff {
    let (old, new) = (old.unwrap_or_default(), new.unwrap_or_default());
    if old.len() > MAX_BYTES || new.len() > MAX_BYTES {
        return CodeDiff::too_large();
    }
    let (Some(old), Some(new)) = (text(&old), text(&new)) else {
        return CodeDiff::binary();
    };
    let (old, new) = (line_diff::lines(old), line_diff::lines(new));
    if old.len() > MAX_LINES || new.len() > MAX_LINES {
        return CodeDiff::too_large();
    }
    let hunks = line_diff::diff(&old, &new)
        .into_iter()
        .map(|hunk| CodeDiffHunk {
            old_start: hunk.old_start,
            old_count: hunk.old_count,
            new_start: hunk.new_start,
            new_count: hunk.new_count,
            section: None,
            lines: hunk
                .lines
                .into_iter()
                .map(|line| CodeDiffLine {
                    kind: match line.kind {
                        TextDiffLineKind::Context => CodeDiffLineKind::Context,
                        TextDiffLineKind::Removed => CodeDiffLineKind::Removed,
                        TextDiffLineKind::Added => CodeDiffLineKind::Added,
                    },
                    old_number: line.old_number,
                    new_number: line.new_number,
                    text: line.text,
                })
                .collect(),
        })
        .collect();
    CodeDiff::of(hunks)
}

/// `bytes` as text without its byte order mark; `None` for a binary file.
fn text(bytes: &[u8]) -> Option<&str> {
    if bytes.iter().take(BINARY_SNIFF_BYTES).any(|byte| *byte == 0) {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    Some(text.strip_prefix('\u{feff}').unwrap_or(text))
}

fn parse(patch: &str) -> CodeDiff {
    let mut hunks: Vec<CodeDiffHunk> = Vec::new();
    // Whether the last hunk still takes lines, and the numbers of the next
    // line on each side.
    let mut in_hunk = false;
    let (mut old, mut new) = (0u32, 0u32);
    let mut is_binary = false;

    for line in line_diff::lines(patch) {
        if line.starts_with("@@") {
            let header = parse_header(line);
            in_hunk = header.is_some();
            if let Some(header) = header {
                (old, new) = (header.old_start, header.new_start);
                hunks.push(header);
            }
            continue;
        }
        if !in_hunk {
            is_binary |= line.starts_with("Binary files ") || line == "GIT binary patch";
            continue;
        }
        if line.starts_with("diff --git ") {
            break;
        }
        let Some(hunk) = hunks.last_mut() else {
            continue;
        };
        let (kind, text) = match line.split_at_checked(1) {
            Some(("+", text)) => (CodeDiffLineKind::Added, text),
            Some(("-", text)) => (CodeDiffLineKind::Removed, text),
            Some((" ", text)) => (CodeDiffLineKind::Context, text),
            // A blank context line whose leading space something trimmed.
            _ if line.is_empty() => (CodeDiffLineKind::Context, ""),
            // "\ No newline at end of file", and anything unknown.
            _ => continue,
        };
        let is_old = kind != CodeDiffLineKind::Added;
        let is_new = kind != CodeDiffLineKind::Removed;
        hunk.lines.push(CodeDiffLine {
            kind,
            old_number: is_old.then_some(old),
            new_number: is_new.then_some(new),
            text: text.to_string(),
        });
        old = old.saturating_add(u32::from(is_old));
        new = new.saturating_add(u32::from(is_new));
    }
    if hunks.is_empty() && is_binary {
        return CodeDiff::binary();
    }
    CodeDiff::of(hunks)
}

/// `@@ -41,12 +41,20 @@ fn layout` as an empty hunk.
fn parse_header(line: &str) -> Option<CodeDiffHunk> {
    let (ranges, section) = line.strip_prefix("@@ ")?.split_once(" @@")?;
    let mut ranges = ranges.split_whitespace();
    let old = parse_range(ranges.next()?.strip_prefix('-')?)?;
    let new = parse_range(ranges.next()?.strip_prefix('+')?)?;
    if ranges.next().is_some() {
        return None;
    }
    let section = section.trim();
    Some(CodeDiffHunk {
        old_start: old.0,
        old_count: old.1,
        new_start: new.0,
        new_count: new.1,
        section: (!section.is_empty()).then(|| section.to_string()),
        lines: Vec::new(),
    })
}

/// `41,12`, or `3` for a single line.
fn parse_range(text: &str) -> Option<(u32, u32)> {
    match text.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((text.parse().ok()?, 1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::codehost::model::history::CodeFileChangeKind;

    const PATCH: &str = "@@ -41,4 +41,5 @@ struct Layout {\n     let a = 1\n-    let b = 2\n+    let b = 3\n+    let c = 4\n }\n\n";

    fn file(patch: Option<&str>) -> CodeFileChange {
        CodeFileChange {
            path: "Sources/App.swift".into(),
            previous_path: None,
            kind: CodeFileChangeKind::Modified,
            additions: None,
            deletions: None,
            patch: patch.map(str::to_string),
            is_binary: false,
            is_too_large: false,
            object_id: None,
            previous_object_id: None,
            change_tracking_id: None,
        }
    }

    #[test]
    fn a_patch_reads_into_numbered_lines() {
        let diff = code_unified_diff(PATCH.into());
        assert_eq!((diff.additions, diff.deletions), (2, 1));
        let hunk = &diff.hunks[0];
        assert_eq!((hunk.old_start, hunk.old_count), (41, 4));
        assert_eq!((hunk.new_start, hunk.new_count), (41, 5));
        assert_eq!(hunk.section.as_deref(), Some("struct Layout {"));
        let numbers: Vec<_> = hunk
            .lines
            .iter()
            .map(|line| {
                (
                    line.kind,
                    line.old_number,
                    line.new_number,
                    line.text.as_str(),
                )
            })
            .collect();
        use CodeDiffLineKind::{Added, Context, Removed};
        assert_eq!(
            numbers,
            [
                (Context, Some(41), Some(41), "    let a = 1"),
                (Removed, Some(42), None, "    let b = 2"),
                (Added, None, Some(42), "    let b = 3"),
                (Added, None, Some(43), "    let c = 4"),
                (Context, Some(43), Some(44), "}"),
                (Context, Some(44), Some(45), ""),
            ]
        );
    }

    #[test]
    fn headers_crlf_and_the_no_newline_marker_are_skipped() {
        let patch = "diff --git a/x b/x\r\nindex 1..2 100644\r\n--- a/x\r\n+++ b/x\r\n@@ -3 +3 @@\r\n-old\r\n+new\r\n\\ No newline at end of file\r\ndiff --git a/y b/y\r\n@@ -1 +1 @@\r\n-a\r\n+b\r\n";
        let diff = code_unified_diff(patch.into());
        assert_eq!(diff.hunks.len(), 1, "only the first file");
        assert_eq!((diff.hunks[0].old_start, diff.hunks[0].old_count), (3, 1));
        assert_eq!(diff.hunks[0].section, None);
        let texts: Vec<_> = diff.hunks[0]
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect();
        assert_eq!(texts, ["old", "new"]);
    }

    #[test]
    fn several_hunks_restart_their_numbers() {
        let diff = code_unified_diff("@@ -1,1 +1,1 @@\n a\n@@ -10,1 +12,1 @@\n b\n".into());
        assert_eq!(diff.hunks.len(), 2);
        assert_eq!(diff.hunks[1].lines[0].new_number, Some(12));
    }

    #[test]
    fn binary_malformed_and_empty_patches_have_no_hunks() {
        let binary = code_unified_diff("Binary files a/i.png and b/i.png differ\n".into());
        assert!(binary.is_binary);
        for patch in [
            "",
            "@@ nonsense @@\n+a",
            "@@ -1 +1 +1 @@\n a",
            "+a\n-b",
            "@@ -é +1 @@\né",
        ] {
            let diff = code_unified_diff(patch.into());
            assert_eq!(diff, CodeDiff::default(), "{patch}");
        }
        assert!(code_unified_diff("a".repeat(MAX_BYTES + 1)).is_too_large);
    }

    #[test]
    fn a_file_without_a_patch_says_why() {
        assert_eq!(code_file_diff(file(Some(PATCH))).hunks.len(), 1);
        assert_eq!(code_file_diff(file(None)), CodeDiff::default());
        let too_large = CodeFileChange {
            is_too_large: true,
            ..file(None)
        };
        assert!(code_file_diff(too_large).is_too_large);
        let binary = CodeFileChange {
            is_binary: true,
            ..file(Some(PATCH))
        };
        assert!(code_file_diff(binary).is_binary);
    }

    #[test]
    fn contents_are_compared_line_by_line() {
        let diff = code_contents_diff(Some("a\nb\nc\n".into()), Some("a\nB\nc\n".into()));
        assert_eq!((diff.additions, diff.deletions), (1, 1));
        assert_eq!((diff.hunks[0].old_start, diff.hunks[0].old_count), (1, 3));
        let added = code_contents_diff(None, Some("a\nb\n".into()));
        assert_eq!((added.additions, added.deletions), (2, 0));
        assert_eq!((added.hunks[0].old_start, added.hunks[0].old_count), (0, 0));
        let same = code_contents_diff(Some("\u{feff}a".into()), Some("a".into()));
        assert!(same.hunks.is_empty(), "the byte order mark is no change");
    }

    #[test]
    fn contents_that_cannot_be_compared_say_why() {
        assert!(code_contents_diff(Some(vec![0]), None).is_binary);
        assert!(code_contents_diff(None, Some(vec![0xff])).is_binary);
        assert!(code_contents_diff(None, Some(vec![b'a'; MAX_BYTES + 1])).is_too_large);
        assert!(code_contents_diff(None, Some(vec![b'\n'; MAX_LINES + 1])).is_too_large);
    }
}
