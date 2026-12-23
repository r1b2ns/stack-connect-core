//! Issues (GitHub, GitLab) and work items (Azure DevOps).

/// A label, or an Azure DevOps tag (no color).
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeLabel {
    pub name: String,
    /// Six lowercase hexadecimal digits, without `#`.
    pub color_hex: Option<String>,
}

impl CodeLabel {
    pub(crate) fn new(name: String, color: Option<&str>) -> Self {
        let color_hex = color
            .map(|color| color.trim().trim_start_matches('#').to_ascii_lowercase())
            .filter(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
        Self { name, color_hex }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeIssueState {
    Open,
    Closed,
}

/// Why an issue was closed (GitHub).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeIssueCloseReason {
    Completed,
    NotPlanned,
    Duplicate,
}

/// `completed` of `total` tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeTaskProgress {
    pub completed: u32,
    pub total: u32,
}

/// The Azure DevOps fields of a work item.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeWorkItemFields {
    /// `Bug`, `User Story`, `Task`.
    pub item_type: String,
    /// As the process names it (`New`, `Active`).
    pub process_state: String,
    pub area_path: Option<String>,
    pub iteration_path: Option<String>,
}

/// A sub-issue (GitHub) or a child work item (Azure DevOps).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeIssueReference {
    pub number: i64,
    pub title: String,
    pub state: CodeIssueState,
    pub web_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeIssue {
    pub number: i64,
    pub title: String,
    pub state: CodeIssueState,
    pub close_reason: Option<CodeIssueCloseReason>,
    /// A login (GitHub, GitLab) or a display name (Azure DevOps).
    pub author: Option<String>,
    pub labels: Vec<CodeLabel>,
    pub assignees: Vec<String>,
    pub created_at_ms: Option<i64>,
    pub updated_at_ms: Option<i64>,
    pub closed_at_ms: Option<i64>,
    pub comment_count: Option<u32>,
    /// Markdown, or plain text on Azure DevOps, whose list leaves it out.
    pub body: Option<String>,
    /// The tasks done: the host's count, else the body's task list.
    pub task_progress: Option<CodeTaskProgress>,
    /// Only in the detail.
    pub sub_issues: Vec<CodeIssueReference>,
    /// How many sub-issues are done (GitHub's list says it too).
    pub sub_issue_progress: Option<CodeTaskProgress>,
    pub web_url: Option<String>,
    /// Azure DevOps.
    pub work_item: Option<CodeWorkItemFields>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeIssuePage {
    pub items: Vec<CodeIssue>,
    /// Asks for the next page; `None` on the last one. Opaque.
    pub next_cursor: Option<String>,
}

/// The chips of the issues list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeIssueFilter {
    Open,
    AssignedToMe,
    Mine,
    Closed,
    /// Azure DevOps: work in progress.
    Active,
    /// Azure DevOps: not started.
    New,
    /// Azure DevOps: resolved or closed.
    Resolved,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeIssueComment {
    pub id: String,
    pub author: Option<String>,
    pub body: String,
    pub created_at_ms: Option<i64>,
    pub web_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeIssueDraft {
    pub title: String,
    pub body: String,
    #[uniffi(default = [])]
    pub labels: Vec<String>,
    #[uniffi(default = [])]
    pub assignees: Vec<String>,
    /// Azure DevOps: the type to create; a bug when `None`.
    #[uniffi(default = None)]
    pub work_item_type: Option<String>,
}

/// The fields of an issue to change; `None` leaves one as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct CodeIssueEdit {
    #[uniffi(default = None)]
    pub title: Option<String>,
    #[uniffi(default = None)]
    pub body: Option<String>,
    #[uniffi(default = None)]
    pub labels: Option<Vec<String>>,
    #[uniffi(default = None)]
    pub assignees: Option<Vec<String>>,
    #[uniffi(default = None)]
    pub state: Option<CodeIssueState>,
    #[uniffi(default = None)]
    pub close_reason: Option<CodeIssueCloseReason>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_color_is_six_digits_or_nothing() {
        let hex = |raw| CodeLabel::new("bug".into(), Some(raw)).color_hex;
        assert_eq!(hex("#30B0C7").as_deref(), Some("30b0c7"));
        assert_eq!(hex("30b0c7").as_deref(), Some("30b0c7"));
        assert_eq!(hex("red"), None);
        assert_eq!(hex("#fff"), None);
    }
}
