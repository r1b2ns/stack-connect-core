//! The version a new tag may take, read from the tags there are, and the
//! notes of a release written from its commits.

use std::cmp::Ordering;

use super::natural_order;
use crate::providers::codehost::model::history::CodeCommit;

/// Commits listed in the notes at most; the rest is counted.
const MAX_NOTED_COMMITS: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeVersionBump {
    Patch,
    Minor,
    Major,
}

/// The name a bump gives.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeVersionSuggestion {
    pub bump: CodeVersionBump,
    pub name: String,
}

/// The names to suggest for a new tag.
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct CodeVersionSuggestions {
    /// The highest stable version there is.
    pub latest: Option<String>,
    /// The patch, minor and major after it; empty when no tag is a version.
    pub suggestions: Vec<CodeVersionSuggestion>,
}

/// What a new tag may be called: the next patch, minor and major after the
/// highest stable `MAJOR.MINOR.PATCH` among `tag_names`, its `v` kept.
#[uniffi::export]
pub fn code_version_suggestions(tag_names: Vec<String>) -> CodeVersionSuggestions {
    let latest = tag_names
        .iter()
        .filter_map(|name| Version::parse(name))
        .filter(Version::is_stable)
        .max_by(Version::compare);
    let Some(latest) = latest else {
        return CodeVersionSuggestions::default();
    };
    let suggestions = [
        CodeVersionBump::Patch,
        CodeVersionBump::Minor,
        CodeVersionBump::Major,
    ]
    .into_iter()
    .map(|bump| CodeVersionSuggestion {
        bump,
        name: latest.bumped(bump),
    })
    .collect();
    CodeVersionSuggestions {
        latest: Some(latest.name()),
        suggestions,
    }
}

/// The tag a release of `tag_name` is compared with: the highest stable
/// version below it, else the newest other tag (`tags` come newest first).
#[uniffi::export]
pub fn code_previous_tag(tag_name: String, tags: Vec<String>) -> Option<String> {
    let mut others = tags.iter().filter(|name| **name != tag_name);
    let lower = Version::parse(&tag_name).and_then(|version| {
        others
            .clone()
            .filter_map(|name| Version::parse(name).map(|parsed| (name, parsed)))
            .filter(|(_, other)| other.is_stable() && other.compare(&version).is_lt())
            .max_by(|(_, a), (_, b)| a.compare(b))
            .map(|(name, _)| name)
    });
    lower.or_else(|| others.next()).cloned()
}

/// Release notes from the commits since the previous tag, newest first, in
/// Markdown: for a host that does not write them. In English, like the ones
/// the hosts write.
#[uniffi::export]
pub fn code_release_notes(commits: Vec<CodeCommit>, previous_tag: Option<String>) -> String {
    let title = match previous_tag {
        Some(tag) => format!("## Changes since {tag}"),
        None => "## Changes".to_string(),
    };
    let mut lines = vec![title, String::new()];
    if commits.is_empty() {
        lines.push("- No changes".to_string());
    }
    lines.extend(commits.iter().take(MAX_NOTED_COMMITS).map(|commit| {
        let sha: String = commit.sha.chars().take(7).collect();
        format!("- {} ({sha})", commit.title)
    }));
    match commits.len().saturating_sub(MAX_NOTED_COMMITS) {
        0 => {}
        1 => lines.push("- 1 more commit".to_string()),
        more => lines.push(format!("- {more} more commits")),
    }
    lines.join("\n")
}

/// A `MAJOR.MINOR.PATCH` read from a tag name.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Version {
    prefix: String,
    numbers: [u64; 3],
    prerelease: Option<String>,
}

impl Version {
    /// `v2.6.0-rc.1+build.5`; `None` for anything that is not semantic
    /// versioning with an optional `v`.
    fn parse(name: &str) -> Option<Self> {
        let prefix = if name.starts_with(['v', 'V']) {
            &name[..1]
        } else {
            ""
        };
        let is_identifiers = |text: &str| {
            !text.is_empty()
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        };
        let mut rest = &name[prefix.len()..];
        if let Some((version, build)) = rest.split_once('+') {
            if !is_identifiers(build) {
                return None;
            }
            rest = version;
        }
        let prerelease = match rest.split_once('-') {
            Some((version, prerelease)) => {
                if !is_identifiers(prerelease) {
                    return None;
                }
                rest = version;
                Some(prerelease.to_string())
            }
            None => None,
        };
        let numbers: Vec<u64> = rest.split('.').map(number).collect::<Option<_>>()?;
        Some(Self {
            prefix: prefix.to_string(),
            numbers: numbers.try_into().ok()?,
            prerelease,
        })
    }

    fn is_stable(&self) -> bool {
        self.prerelease.is_none()
    }

    fn name(&self) -> String {
        let [major, minor, patch] = self.numbers;
        let prerelease = self
            .prerelease
            .as_ref()
            .map(|prerelease| format!("-{prerelease}"))
            .unwrap_or_default();
        format!("{}{major}.{minor}.{patch}{prerelease}", self.prefix)
    }

    fn bumped(&self, bump: CodeVersionBump) -> String {
        let [major, minor, patch] = self.numbers;
        let numbers = match bump {
            CodeVersionBump::Patch => [major, minor, patch.saturating_add(1)],
            CodeVersionBump::Minor => [major, minor.saturating_add(1), 0],
            CodeVersionBump::Major => [major.saturating_add(1), 0, 0],
        };
        Self {
            prefix: self.prefix.clone(),
            numbers,
            prerelease: None,
        }
        .name()
    }

    /// By number, a prerelease before its stable version.
    fn compare(&self, other: &Self) -> Ordering {
        self.numbers
            .cmp(&other.numbers)
            .then_with(|| match (&self.prerelease, &other.prerelease) {
                (Some(a), Some(b)) => natural_order::compare(a, b),
                (a, b) => b.is_some().cmp(&a.is_some()),
            })
    }
}

/// Digits without a leading zero.
fn number(text: &str) -> Option<u64> {
    let is_plain =
        text.bytes().all(|b| b.is_ascii_digit()) && (text == "0" || !text.starts_with('0'));
    is_plain.then(|| text.parse().ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_version_keeps_its_prefix_and_prerelease() {
        let version = Version::parse("v2.6.0-rc.1+build.5").unwrap();
        assert_eq!(version.numbers, [2, 6, 0]);
        assert_eq!(version.name(), "v2.6.0-rc.1");
        assert!(!version.is_stable());
        assert_eq!(Version::parse("2.6.0").unwrap().prefix, "");
        for name in [
            "v2.6",
            "release-2",
            "02.1.0",
            "v2.6.0.1",
            "latest",
            "v1.0.0-",
            "v1.0.0+",
            "é.1.2",
        ] {
            assert_eq!(Version::parse(name), None, "{name}");
        }
    }

    #[test]
    fn versions_order_by_number_and_prereleases_come_first() {
        let less = |a: &str, b: &str| {
            Version::parse(a)
                .unwrap()
                .compare(&Version::parse(b).unwrap())
                .is_lt()
        };
        assert!(less("v2.9.0", "v2.10.0"));
        assert!(less("v2.6.0-rc.1", "v2.6.0"));
        assert!(!less("v2.6.0", "v2.6.0-rc.1"));
        assert!(less("v2.6.0-rc.2", "v2.6.0-rc.10"));
    }

    #[test]
    fn the_next_versions_follow_the_highest_stable_one() {
        let suggested =
            code_version_suggestions(names(&["v2.5.9", "v2.6.3", "v2.7.0-rc.1", "nightly"]));
        assert_eq!(suggested.latest.as_deref(), Some("v2.6.3"));
        let next: Vec<_> = suggested
            .suggestions
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(next, ["v2.6.4", "v2.7.0", "v3.0.0"]);
        assert_eq!(
            code_version_suggestions(names(&["nightly"])),
            CodeVersionSuggestions::default()
        );
    }

    #[test]
    fn the_previous_tag_is_the_version_below() {
        let previous = |tag: &str, tags: &[&str]| code_previous_tag(tag.into(), names(tags));
        let tags = ["v2.7.0", "v2.6.1-rc.1", "v2.6.0", "v2.5.0", "nightly"];
        assert_eq!(previous("v2.6.1", &tags).as_deref(), Some("v2.6.0"));
        assert_eq!(previous("v2.6.0", &tags).as_deref(), Some("v2.5.0"));
        assert_eq!(
            previous("hotfix", &["nightly", "v1.0.0"]).as_deref(),
            Some("nightly")
        );
        assert_eq!(
            previous("v0.1.0", &["v0.1.0", "v1.0.0"]).as_deref(),
            Some("v1.0.0")
        );
        assert_eq!(previous("v1.0.0", &["v1.0.0"]), None);
    }

    fn commit(sha: &str, title: &str) -> CodeCommit {
        CodeCommit {
            sha: sha.into(),
            title: title.into(),
            author: None,
            date_ms: None,
            web_url: None,
        }
    }

    #[test]
    fn notes_list_the_commits_and_count_the_rest() {
        let notes = code_release_notes(
            vec![
                commit("7d2e1f3bbbbbbb", "Add the watch app"),
                commit("a41c9e0aaaaaaa", "Fix a crash"),
            ],
            Some("v2.6.0".into()),
        );
        assert_eq!(
            notes,
            "## Changes since v2.6.0\n\n- Add the watch app (7d2e1f3)\n- Fix a crash (a41c9e0)"
        );
        assert_eq!(
            code_release_notes(vec![], None),
            "## Changes\n\n- No changes"
        );
        let last_line = |count| {
            let notes = code_release_notes(vec![commit("a", "C"); count], None);
            notes.lines().last().unwrap().to_string()
        };
        assert_eq!(last_line(30), "- C (a)");
        assert_eq!(last_line(31), "- 1 more commit");
        assert_eq!(last_line(33), "- 3 more commits");
    }
}
