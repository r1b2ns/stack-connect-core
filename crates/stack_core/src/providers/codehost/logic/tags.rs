//! Whether git takes a tag name.

/// Why a tag name cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CodeTagNameIssue {
    Empty,
    /// It breaks git's rules (`git check-ref-format`).
    Invalid,
    /// The repository already has it.
    Exists,
}

/// The first problem of `name`, `None` when a tag can be created with it.
/// `existing` are the names the repository already has.
#[uniffi::export]
pub fn code_tag_name_issue(name: String, existing: Vec<String>) -> Option<CodeTagNameIssue> {
    if name.is_empty() {
        Some(CodeTagNameIssue::Empty)
    } else if !is_valid(&name) {
        Some(CodeTagNameIssue::Invalid)
    } else if existing.contains(&name) {
        Some(CodeTagNameIssue::Exists)
    } else {
        None
    }
}

/// The rules of `git check-ref-format` for `refs/tags/<name>`.
pub(crate) fn is_valid(name: &str) -> bool {
    let has_forbidden_character = name.chars().any(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    });
    let has_bad_component = name.split('/').any(|component| {
        component.is_empty() || component.starts_with('.') || component.ends_with(".lock")
    });
    !(name == "@"
        || has_forbidden_character
        || has_bad_component
        || name.contains("..")
        || name.contains("@{")
        || name.starts_with('-')
        || name.ends_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_names_pass() {
        for name in [
            "v2.6.1",
            "2.6.1",
            "release/2026-12",
            "v1.0.0-beta.1",
            "build+42",
            "a",
        ] {
            assert!(is_valid(name), "{name}");
        }
    }

    #[test]
    fn invalid_names_follow_gits_rules() {
        for name in [
            "", "@", "v 1", "v1~", "v^1", "a:b", "a?", "a*", "a[b", "a\\b", "a..b", "a@{1}", "-v1",
            "/v1", "v1/", "v1.", "a//b", "a/.b", ".a", "a.lock", "a/b.lock", "v1\t", "v\u{7}1",
        ] {
            assert!(!is_valid(name), "{name:?}");
        }
    }

    #[test]
    fn the_first_problem_is_named() {
        let issue =
            |name: &str, existing: &str| code_tag_name_issue(name.into(), vec![existing.into()]);
        assert_eq!(issue("", "v1"), Some(CodeTagNameIssue::Empty));
        assert_eq!(issue("v 1", "v 1"), Some(CodeTagNameIssue::Invalid));
        assert_eq!(issue("v1", "v1"), Some(CodeTagNameIssue::Exists));
        assert_eq!(issue("v2", "v1"), None);
    }
}
