//! Branches, tags, commits and the diffs between them.

use super::CodeHostUser;
use crate::providers::codehost::logic::natural_order;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeRefKind {
    Branch,
    Tag,
}

/// A branch or a tag, by its short name (`main`, `v2.6.0`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeRef {
    /// Without `refs/heads/` or `refs/tags/`.
    pub name: String,
    pub kind: CodeRefKind,
}

/// A branch, with its last commit.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeBranch {
    /// Without `refs/heads/`.
    pub name: String,
    pub commit_sha: Option<String>,
    pub is_default: bool,
    /// Protected (GitHub, GitLab) or locked (Azure DevOps).
    pub is_protected: bool,
    /// The last commit's author. On GitHub only the first branches say.
    pub last_commit_author: Option<String>,
    /// Their login (GitHub) or e-mail (GitLab, Azure DevOps).
    pub last_commit_author_login: Option<String>,
    pub last_commit_at_ms: Option<i64>,
    pub last_commit_title: Option<String>,
    /// Commits ahead of the default branch (Azure DevOps).
    pub ahead_count: Option<u32>,
    pub behind_count: Option<u32>,
    pub web_url: Option<String>,
}

/// Whether `user` wrote the last commit of `branch`: by login, display name
/// or, on Azure DevOps, identity id, ignoring case.
#[uniffi::export]
pub fn code_branch_is_authored_by(branch: CodeBranch, user: CodeHostUser) -> bool {
    [branch.last_commit_author, branch.last_commit_author_login]
        .iter()
        .flatten()
        .any(|author| user.is_named(author))
}

/// The default branch first, then the most recent last commit, then the name.
pub(crate) fn sort_branches(branches: &mut [CodeBranch]) {
    branches.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| b.last_commit_at_ms.cmp(&a.last_commit_at_ms))
            .then_with(|| natural_order::compare(&a.name, &b.name))
    });
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeTag {
    /// Without `refs/tags/`.
    pub name: String,
    /// The commit it points to.
    pub commit_sha: Option<String>,
    pub date_ms: Option<i64>,
    /// The first line of that commit's message, when known.
    pub commit_title: Option<String>,
    pub commit_author: Option<String>,
    /// An annotated tag's message (GitLab).
    pub message: Option<String>,
    /// Whether a release is attached; `None` when the host cannot tell.
    pub has_release: Option<bool>,
    pub web_url: Option<String>,
}

/// The tags with a date first, newest first; then the others by name, highest
/// version first (`v2.10.0` before `v2.9.0`).
pub(crate) fn sort_tags(tags: &mut [CodeTag]) {
    tags.sort_by(|a, b| {
        b.date_ms
            .cmp(&a.date_ms)
            .then_with(|| natural_order::compare(&b.name, &a.name))
    });
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeCommit {
    pub sha: String,
    /// The first line of the message.
    pub title: String,
    pub author: Option<String>,
    pub date_ms: Option<i64>,
    pub web_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeCommitPage {
    pub items: Vec<CodeCommit>,
    /// Asks for the next page; `None` on the last one. Opaque.
    pub next_cursor: Option<String>,
}

/// One commit in full.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeCommitDetail {
    pub commit: CodeCommit,
    /// The whole message, its first line included.
    pub message: String,
    /// GitHub login, when the commit is linked to an account.
    pub author_login: Option<String>,
    pub author_email: Option<String>,
    /// Two or more for a merge, none for a root commit.
    pub parent_shas: Vec<String>,
    pub files: Vec<CodeFileChange>,
    /// The host lists more files than were read.
    pub files_truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeFileChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
}

/// One file a commit or a pull request changed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeFileChange {
    /// Without a leading slash; the path before the change for a deleted file.
    pub path: String,
    /// The path before a rename.
    pub previous_path: Option<String>,
    pub kind: CodeFileChangeKind,
    /// `None` when the host does not say (Azure DevOps).
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
    /// The hunks of its unified diff; `None` when the host left them out or
    /// never sends them (Azure DevOps).
    pub patch: Option<String>,
    pub is_binary: bool,
    /// The diff was left out for its size.
    pub is_too_large: bool,
    /// Azure DevOps: the blob after the change.
    pub object_id: Option<String>,
    /// Azure DevOps: the blob before the change.
    pub previous_object_id: Option<String>,
    /// Azure DevOps pull requests: what a line comment refers to.
    pub change_tracking_id: Option<i64>,
}

/// One page of the files a pull request changed.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeFileChangePage {
    pub items: Vec<CodeFileChange>,
    /// Asks for the next page; `None` on the last one. Opaque.
    pub next_cursor: Option<String>,
}

/// One file's diff.
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct CodeDiff {
    /// Empty when there is nothing to show (only a rename), or for a binary
    /// or too large file.
    pub hunks: Vec<CodeDiffHunk>,
    pub is_binary: bool,
    pub is_too_large: bool,
    pub additions: u32,
    pub deletions: u32,
}

impl CodeDiff {
    pub(crate) fn of(hunks: Vec<CodeDiffHunk>) -> Self {
        let lines = |kind| {
            super::count(
                hunks
                    .iter()
                    .flat_map(|hunk| &hunk.lines)
                    .filter(|line| line.kind == kind)
                    .count(),
            )
        };
        Self {
            additions: lines(CodeDiffLineKind::Added),
            deletions: lines(CodeDiffLineKind::Removed),
            hunks,
            is_binary: false,
            is_too_large: false,
        }
    }

    pub(crate) fn binary() -> Self {
        Self {
            is_binary: true,
            ..Self::default()
        }
    }

    pub(crate) fn too_large() -> Self {
        Self {
            is_too_large: true,
            ..Self::default()
        }
    }
}

/// `@@ -41,12 +41,20 @@ fn layout` and its lines.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeDiffHunk {
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    /// The text after the second `@@` (the enclosing function).
    pub section: Option<String>,
    pub lines: Vec<CodeDiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeDiffLine {
    pub kind: CodeDiffLineKind,
    /// Its number before the change; `None` for an added line.
    pub old_number: Option<u32>,
    /// Its number after the change; `None` for a removed line.
    pub new_number: Option<u32>,
    /// Without the leading ` `, `+` or `-` and without the line break.
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeDiffLineKind {
    Context,
    Added,
    Removed,
}

/// A push as the feed names it: enough to read its commits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodePushReference {
    pub branch: String,
    pub before_sha: Option<String>,
    pub head_sha: Option<String>,
    /// Azure DevOps.
    pub push_id: Option<String>,
    pub actor: Option<String>,
    pub date_ms: Option<i64>,
    /// When the event says.
    pub commit_count: Option<u32>,
}

/// The commits of one push, newest first.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodePushDetail {
    pub reference: CodePushReference,
    pub commits: Vec<CodeCommit>,
    /// May be more than `commits`.
    pub total_commits: u32,
    pub changed_files: Option<u32>,
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
    pub compare_url: Option<String>,
}

/// A tag to create.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeTagDraft {
    /// Without `refs/tags/`. Checked against git's rules before anything is
    /// sent (see
    /// [`code_tag_name_issue`](crate::providers::codehost::logic::tags::code_tag_name_issue)).
    pub name: String,
    /// The full SHA it points to.
    pub commit_sha: String,
    /// An annotated tag's message; blank or `None` for a lightweight one.
    pub message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn branch(name: &str, is_default: bool, date: Option<i64>) -> CodeBranch {
        CodeBranch {
            name: name.into(),
            commit_sha: None,
            is_default,
            is_protected: false,
            last_commit_author: None,
            last_commit_author_login: None,
            last_commit_at_ms: date,
            last_commit_title: None,
            ahead_count: None,
            behind_count: None,
            web_url: None,
        }
    }

    #[test]
    fn the_default_branch_comes_first_then_the_newest_commit() {
        let mut branches = vec![
            branch("z", false, None),
            branch("feature/10", false, None),
            branch("feature/9", false, None),
            branch("old", false, Some(1)),
            branch("new", false, Some(2)),
            branch("main", true, None),
        ];
        sort_branches(&mut branches);
        let names: Vec<_> = branches.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(
            names,
            ["main", "new", "old", "feature/9", "feature/10", "z"]
        );
    }

    #[test]
    fn dated_tags_come_first_then_the_highest_version() {
        let tag = |name: &str, date_ms| CodeTag {
            name: name.into(),
            date_ms,
            ..CodeTag::default()
        };
        let mut tags = vec![
            tag("v2.9.0", None),
            tag("v2.10.0", None),
            tag("v1.0.0", Some(5)),
            tag("v0.9.0", Some(9)),
        ];
        sort_tags(&mut tags);
        let names: Vec<_> = tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["v0.9.0", "v1.0.0", "v2.10.0", "v2.9.0"]);
    }

    #[test]
    fn a_branch_is_yours_by_login_or_name() {
        let mut branch = branch("fix", false, None);
        branch.last_commit_author_login = Some("ANA-lima".into());
        let user = |login: &str| CodeHostUser {
            login: login.into(),
            display_name: None,
            id: None,
        };
        assert!(code_branch_is_authored_by(branch.clone(), user("ana-lima")));
        assert!(!code_branch_is_authored_by(branch, user("someone")));
    }
}
