//! The activity feed, a repository's activity and the inbox.

use super::history::CodePushReference;

/// Where a feed event or an inbox item opens. The repository is the item's
/// `repository_path`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeFeedTarget {
    PullRequest {
        number: i64,
        /// The comment to scroll to.
        comment_id: Option<String>,
        /// Open the review composer: a review was asked for.
        opens_review: bool,
    },
    Issue {
        number: i64,
        comment_id: Option<String>,
    },
    /// GitHub notifications name a release by id only.
    Release {
        tag: Option<String>,
        release_id: Option<String>,
    },
    Push {
        reference: CodePushReference,
    },
    /// `run_id` is `None` when the host does not say which.
    Run {
        run_id: Option<String>,
        job_id: Option<String>,
    },
    Commit {
        sha: String,
    },
    Repository {
        path: String,
    },
    /// Nothing in the app shows it: the host's page.
    Web {
        url: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeFeedEventKind {
    PullRequestOpened,
    PullRequestMerged,
    PullRequestClosed,
    PullRequestComment,
    PullRequestReview,
    IssueOpened,
    IssueClosed,
    IssueComment,
    ReleasePublished,
    Push,
    BranchCreated,
    TagCreated,
    Star,
    Fork,
}

/// The chips of the activity feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeFeedCategory {
    PullRequests,
    Releases,
    StarsAndForks,
    /// Only under "all".
    Other,
}

impl CodeFeedEventKind {
    pub(crate) fn category(self) -> CodeFeedCategory {
        match self {
            Self::PullRequestOpened
            | Self::PullRequestMerged
            | Self::PullRequestClosed
            | Self::PullRequestComment
            | Self::PullRequestReview => CodeFeedCategory::PullRequests,
            Self::ReleasePublished | Self::TagCreated => CodeFeedCategory::Releases,
            Self::Star | Self::Fork => CodeFeedCategory::StarsAndForks,
            Self::IssueOpened
            | Self::IssueClosed
            | Self::IssueComment
            | Self::Push
            | Self::BranchCreated => CodeFeedCategory::Other,
        }
    }
}

/// One event of the activity feed: `actor` did `kind` to `subject`.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeFeedEvent {
    pub id: String,
    pub kind: CodeFeedEventKind,
    /// The chip it falls under.
    pub category: CodeFeedCategory,
    pub actor: Option<String>,
    pub actor_avatar_url: Option<String>,
    pub repository_path: String,
    /// `#953`, a tag, a branch, a fork's path; `None` for a star.
    pub subject: Option<String>,
    /// A title, a release name, a comment's start.
    pub excerpt: Option<String>,
    pub date_ms: i64,
    pub target: CodeFeedTarget,
    pub web_url: Option<String>,
}

/// Why an inbox item is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeInboxReason {
    ReviewRequested,
    CiFailed,
    Mention,
    Author,
    Watching,
    Assigned,
    Comment,
    StateChange,
    ApprovalRequired,
    Other,
}

impl CodeInboxReason {
    /// The viewer takes part in it.
    pub(crate) fn is_participating(self) -> bool {
        matches!(
            self,
            Self::ReviewRequested
                | Self::Mention
                | Self::Author
                | Self::Assigned
                | Self::Comment
                | Self::ApprovalRequired
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeInboxSubjectKind {
    PullRequest,
    Issue,
    Release,
    Commit,
    Run,
    Discussion,
    Other,
}

/// A GitHub notification, a GitLab to-do or something pending on Azure DevOps
/// (which has no read state: always unread).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeInboxItem {
    pub id: String,
    pub repository_path: String,
    pub title: String,
    pub reason: CodeInboxReason,
    /// The viewer takes part in it: the Participating chip.
    pub is_participating: bool,
    pub subject_kind: CodeInboxSubjectKind,
    pub is_unread: bool,
    pub updated_at_ms: Option<i64>,
    pub target: CodeFeedTarget,
    pub web_url: Option<String>,
    pub can_mark_read: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeInboxFilter {
    Unread,
    Participating,
    All,
}

/// What happened in one repository, for a sync.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeActivityEvent {
    /// Unique in its repository, the same on every read.
    pub id: String,
    pub kind: CodeActivityKind,
    pub actor: Option<String>,
    /// The branch or the tag.
    pub reference: Option<String>,
    /// GitHub often leaves out a pull request's.
    pub title: Option<String>,
    /// The pull request's number.
    pub number: Option<i64>,
    pub date_ms: i64,
    pub web_url: Option<String>,
    /// Commits pushed, when the host says (GitLab).
    pub commit_count: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeActivityKind {
    Push,
    Merge,
    PullRequestOpened,
    Tag,
    Release,
    Comment,
}
