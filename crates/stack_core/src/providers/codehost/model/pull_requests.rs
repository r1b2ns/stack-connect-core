//! Pull requests (GitHub, Azure DevOps) and merge requests (GitLab): their
//! state, reviews, conversation and merge.

use super::history::{CodeDiffLine, CodeDiffLineKind, CodeFileChange};
use super::CodeHostUser;
use crate::providers::codehost::kind::CodeHostKind;

/// A pull request as a list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodePullRequest {
    /// The number people see.
    pub number: i64,
    pub title: String,
    pub author: Option<String>,
    pub created_at_ms: Option<i64>,
    pub web_url: Option<String>,
    pub is_draft: bool,
    pub source_branch: Option<String>,
    pub target_branch: Option<String>,
    /// Who is asked to review and has not yet: logins, or identity ids on
    /// Azure DevOps. Teams are left out.
    pub requested_reviewers: Vec<String>,
    pub head_sha: Option<String>,
    /// How it left the open list; `None` while open.
    pub closure: Option<CodePullRequestClosure>,
    pub closed_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodePullRequestClosure {
    Merged,
    /// Closed or abandoned without merging.
    Closed,
}

/// Whether `user` is asked to review `pull_request`.
#[uniffi::export]
pub fn code_pull_request_awaits_review_from(
    pull_request: CodePullRequest,
    user: CodeHostUser,
) -> bool {
    pull_request
        .requested_reviewers
        .iter()
        .any(|reviewer| user.is_named(reviewer))
}

/// How many pull requests are open, from a single page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct CodePullRequestCount {
    pub count: u32,
    /// There are at least this many: shown as `100+`.
    pub is_lower_bound: bool,
}

/// A comment on a pull request, for a sync.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeComment {
    /// Unique in its repository, the same on every read.
    pub id: String,
    pub pull_request_number: i64,
    pub author: Option<String>,
    /// Its first 1,000 characters.
    pub body: String,
    /// The file a comment on the diff is on.
    pub file_path: Option<String>,
    pub line: Option<u32>,
    pub created_at_ms: i64,
    pub web_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodePullRequestState {
    Open,
    /// Open, and marked as a draft.
    Draft,
    Merged,
    Closed,
}

/// How a pull request is merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeMergeMethod {
    /// A merge commit.
    Merge,
    /// One squashed commit.
    Squash,
    /// The commits rebased onto the target, without a merge commit.
    Rebase,
    /// Rebased, then a merge commit (GitLab, Azure DevOps).
    RebaseMerge,
    /// Fast-forward only (GitLab).
    FastForward,
}

/// Whether a merge with `method` writes a commit, whose title and message can
/// be given.
#[uniffi::export]
pub fn code_merge_method_takes_message(method: CodeMergeMethod) -> bool {
    match method {
        CodeMergeMethod::Merge | CodeMergeMethod::Squash | CodeMergeMethod::RebaseMerge => true,
        CodeMergeMethod::Rebase | CodeMergeMethod::FastForward => false,
    }
}

/// Why a pull request cannot be merged right now.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeMergeBlock {
    /// Merged or closed already.
    NotOpen,
    Draft,
    Conflicts,
    ChecksFailing,
    ChecksPending,
    /// `missing` when the host says how many.
    ApprovalsMissing {
        missing: Option<u32>,
    },
    ChangesRequested,
    /// The source branch must be updated with the target first.
    BehindTarget,
    /// GitLab, Azure DevOps.
    UnresolvedThreads,
    /// An Azure DevOps branch policy, by its name.
    Policy {
        name: String,
    },
    /// The host's own word, when it gave one: do not show it as is.
    Other {
        code: Option<String>,
    },
}

impl CodeMergeBlock {
    /// Whether it is a rule of the branch that someone allowed to can merge
    /// without. Conflicts, a draft and a closed pull request never are, and
    /// GitLab has no bypass.
    fn is_bypassable(&self, host: CodeHostKind) -> bool {
        match (self, host) {
            (Self::NotOpen | Self::Draft | Self::Conflicts, _) | (_, CodeHostKind::GitLab) => false,
            (
                Self::ChecksFailing
                | Self::ChecksPending
                | Self::ApprovalsMissing { .. }
                | Self::ChangesRequested,
                _,
            ) => true,
            (Self::BehindTarget, host) => host == CodeHostKind::GitHub,
            (Self::UnresolvedThreads | Self::Policy { .. }, host) => {
                host == CodeHostKind::AzureDevOps
            }
            (Self::Other { code }, CodeHostKind::GitHub) => code.as_deref() == Some("blocked"),
            (Self::Other { code }, CodeHostKind::AzureDevOps) => {
                code.as_deref() == Some("rejectedByPolicy")
            }
        }
    }
}

/// Whether a pull request can be merged, as far as the host said.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeMergeability {
    /// Every reason the host gave; empty when it can be merged, or when that
    /// is unknown.
    pub blocks: Vec<CodeMergeBlock>,
    /// The host has not worked it out yet: the merge decides.
    pub is_unknown: bool,
}

impl CodeMergeability {
    pub(crate) fn mergeable() -> Self {
        Self {
            blocks: Vec::new(),
            is_unknown: false,
        }
    }

    pub(crate) fn unknown() -> Self {
        Self {
            blocks: Vec::new(),
            is_unknown: true,
        }
    }

    pub(crate) fn blocked(blocks: Vec<CodeMergeBlock>) -> Self {
        Self {
            blocks,
            is_unknown: false,
        }
    }
}

/// One pull request in full.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodePullRequestDetail {
    pub number: i64,
    pub title: String,
    /// Markdown; empty when there is none.
    pub body: String,
    pub author: Option<String>,
    /// GitLab.
    pub author_display_name: Option<String>,
    pub state: CodePullRequestState,
    pub source_branch: String,
    pub target_branch: String,
    /// The commit a review is made on and a merge expects.
    pub head_sha: Option<String>,
    /// The diff's base.
    pub base_sha: Option<String>,
    /// GitLab: part of a line comment's position.
    pub start_sha: Option<String>,
    /// Azure DevOps: the last push, which a line comment refers to.
    pub latest_iteration_id: Option<i64>,
    pub created_at_ms: Option<i64>,
    pub web_url: Option<String>,
    /// The viewer opened it: they can only comment.
    pub is_viewer_author: bool,
    pub mergeability: CodeMergeability,
    /// In the order a sheet lists them; never empty for an open one.
    pub allowed_merge_methods: Vec<CodeMergeMethod>,
    /// One of the allowed ones.
    pub default_merge_method: Option<CodeMergeMethod>,
    pub deletes_source_branch_by_default: bool,
    pub changed_files_count: Option<u32>,
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
    /// GitHub: the source branch lives in a fork, and is never deleted.
    pub is_from_fork: bool,
    /// GitHub: the viewer may merge without waiting for the branch rules.
    /// Worked out only for a blocked one; `false` when unknown.
    pub viewer_can_bypass_rules: bool,
}

/// Whether the merge sheet may offer to merge without waiting for the branch
/// rules: the pull request is open, only rules hold it back, and the host lets
/// the viewer try. GitHub says up front; Azure DevOps only when merging, so
/// it is always offered there; GitLab never.
#[uniffi::export]
pub fn code_merge_bypass_is_offered(host: CodeHostKind, detail: CodePullRequestDetail) -> bool {
    let blocks = &detail.mergeability.blocks;
    detail.state == CodePullRequestState::Open
        && !blocks.is_empty()
        && blocks.iter().all(|block| block.is_bypassable(host))
        && match host {
            CodeHostKind::GitHub => detail.viewer_can_bypass_rules,
            CodeHostKind::AzureDevOps => true,
            CodeHostKind::GitLab => false,
        }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeReviewVerdict {
    Approved,
    ChangesRequested,
    /// Reviewed without a verdict.
    Commented,
    /// Asked, and has not reviewed yet.
    Pending,
    /// Azure DevOps.
    ApprovedWithSuggestions,
    /// Azure DevOps.
    WaitingForAuthor,
}

impl CodeReviewVerdict {
    fn is_approval(self) -> bool {
        matches!(self, Self::Approved | Self::ApprovedWithSuggestions)
    }

    fn is_blocking(self) -> bool {
        matches!(self, Self::ChangesRequested | Self::WaitingForAuthor)
    }
}

/// Someone asked to review a pull request, or who did.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeReviewer {
    /// A login, or an identity id on Azure DevOps.
    pub id: String,
    pub login: Option<String>,
    pub display_name: Option<String>,
    pub verdict: CodeReviewVerdict,
    /// Azure DevOps.
    pub is_required: bool,
    pub is_viewer: bool,
    pub is_team: bool,
}

/// Which side of a diff a line comment sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeReviewLineSide {
    /// The line before the change: a removed one.
    Old,
    /// The line after the change: an added or an unchanged one.
    New,
}

/// Where a line comment sits.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeReviewLinePosition {
    /// The path after the change.
    pub path: String,
    /// The path before a rename.
    pub old_path: Option<String>,
    /// `None` for an added line.
    pub old_line: Option<u32>,
    /// `None` for a removed line.
    pub new_line: Option<u32>,
    pub side: CodeReviewLineSide,
}

impl CodeReviewLinePosition {
    /// The line's number on its side.
    pub(crate) fn line(&self) -> Option<u32> {
        match self.side {
            CodeReviewLineSide::Old => self.old_line,
            CodeReviewLineSide::New => self.new_line,
        }
    }
}

/// The position of a comment on `line`, a row of the diff of `file`. `None`
/// for a row without the number its side needs.
#[uniffi::export]
pub fn code_review_line_position(
    line: CodeDiffLine,
    file: CodeFileChange,
) -> Option<CodeReviewLinePosition> {
    let old_path = file.previous_path.filter(|previous| *previous != file.path);
    let (old_line, new_line, side) = match line.kind {
        CodeDiffLineKind::Added => (None, Some(line.new_number?), CodeReviewLineSide::New),
        CodeDiffLineKind::Removed => (Some(line.old_number?), None, CodeReviewLineSide::Old),
        CodeDiffLineKind::Context => (
            line.old_number,
            Some(line.new_number?),
            CodeReviewLineSide::New,
        ),
    };
    Some(CodeReviewLinePosition {
        path: file.path,
        old_path,
        old_line,
        new_line,
        side,
    })
}

/// Whether `position` is on `line`, a row of the diff of the file at `path`.
#[uniffi::export]
pub fn code_review_position_matches(
    position: CodeReviewLinePosition,
    line: CodeDiffLine,
    path: String,
) -> bool {
    let is_removed = line.kind == CodeDiffLineKind::Removed;
    position.path == path
        && match position.side {
            CodeReviewLineSide::New => {
                !is_removed && position.new_line.is_some() && line.new_number == position.new_line
            }
            CodeReviewLineSide::Old => {
                is_removed && position.old_line.is_some() && line.old_number == position.old_line
            }
        }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeReviewComment {
    pub id: String,
    pub author: Option<String>,
    pub body: String,
    pub created_at_ms: Option<i64>,
    /// A review's summary carries its verdict.
    pub verdict: Option<CodeReviewVerdict>,
    pub is_viewer: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeReviewThreadKind {
    /// On the pull request itself.
    General,
    /// On a line of the diff.
    Line,
    /// The summary of a review.
    Review,
}

/// A conversation thread.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeReviewThread {
    /// What a reply is sent to.
    pub id: String,
    pub kind: CodeReviewThreadKind,
    /// Where a line thread sits.
    pub position: Option<CodeReviewLinePosition>,
    /// The first one, then the replies, oldest first. Never empty.
    pub comments: Vec<CodeReviewComment>,
    /// `None` when the host does not say (GitHub).
    pub is_resolved: Option<bool>,
    /// The line changed since.
    pub is_outdated: bool,
    /// GitHub only takes replies on a line's thread.
    pub can_reply: bool,
}

/// Oldest thread first, those without a date last.
pub(crate) fn sort_threads(threads: &mut [CodeReviewThread]) {
    threads.sort_by_key(|thread| {
        thread
            .comments
            .iter()
            .filter_map(|comment| comment.created_at_ms)
            .min()
            .unwrap_or(i64::MAX)
    });
}

/// What a list row says of a pull request's reviews.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeReviewSummary {
    pub pull_request_number: i64,
    pub approvals: u32,
    pub changes_requested: bool,
    /// The viewer is asked and has not reviewed yet.
    pub awaits_viewer: bool,
    /// `None` when unknown (GitHub).
    pub has_conflicts: Option<bool>,
}

impl CodeReviewSummary {
    pub(crate) fn of(
        pull_request_number: i64,
        reviewers: &[CodeReviewer],
        has_conflicts: Option<bool>,
    ) -> Self {
        Self {
            pull_request_number,
            approvals: super::count(
                reviewers
                    .iter()
                    .filter(|reviewer| reviewer.verdict.is_approval())
                    .count(),
            ),
            changes_requested: reviewers
                .iter()
                .any(|reviewer| reviewer.verdict.is_blocking()),
            awaits_viewer: reviewers.iter().any(|reviewer| {
                reviewer.is_viewer && reviewer.verdict == CodeReviewVerdict::Pending
            }),
            has_conflicts,
        }
    }
}

/// The verdict a review is sent with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeReviewSubmissionVerdict {
    Comment,
    Approve,
    RequestChanges,
    /// Azure DevOps.
    ApproveWithSuggestions,
    /// Azure DevOps.
    WaitForAuthor,
}

/// A line comment of a review to send.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeReviewDraftComment {
    pub position: CodeReviewLinePosition,
    pub body: String,
}

/// A review to send: its verdict, summary and line comments, together.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeReviewSubmission {
    pub verdict: CodeReviewSubmissionVerdict,
    pub summary: String,
    pub comments: Vec<CodeReviewDraftComment>,
}

/// How to merge.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeMergeOptions {
    pub method: CodeMergeMethod,
    /// The commit's title; the host's own when blank or `None`.
    #[uniffi(default = None)]
    pub title: Option<String>,
    /// The commit's message; the host's own when blank or `None`.
    #[uniffi(default = None)]
    pub commit_message: Option<String>,
    pub delete_source_branch: bool,
    /// The head the person saw: the host refuses the merge when the branch
    /// moved since.
    pub expected_head_sha: Option<String>,
    /// Merge without waiting for the branch rules.
    #[uniffi(default = false)]
    pub bypass_rules: bool,
    /// Azure DevOps: required when bypassing.
    #[uniffi(default = None)]
    pub bypass_reason: Option<String>,
}

#[cfg(test)]
#[path = "pull_requests_tests.rs"]
mod tests;
