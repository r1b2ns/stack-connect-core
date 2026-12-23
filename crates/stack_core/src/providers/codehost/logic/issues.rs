//! The chips of the issues list.

use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::model::issues::{CodeIssue, CodeIssueFilter, CodeIssueState};
use crate::providers::codehost::model::CodeHostUser;

/// The states of a work item that has not started, in every process.
pub(crate) const NEW_WORK_ITEM_STATES: [&str; 3] = ["New", "To Do", "Proposed"];
pub(crate) const ACTIVE_WORK_ITEM_STATES: [&str; 5] =
    ["Active", "Approved", "Committed", "Doing", "In Progress"];
pub(crate) const RESOLVED_WORK_ITEM_STATES: [&str; 3] = ["Resolved", "Closed", "Done"];

/// The chips of `host`'s issues list, in order; the first is selected on
/// opening.
#[uniffi::export]
pub fn code_issue_filters(host: CodeHostKind) -> Vec<CodeIssueFilter> {
    use CodeIssueFilter::{Active, AssignedToMe, Closed, Mine, New, Open, Resolved};
    match host {
        CodeHostKind::GitHub | CodeHostKind::GitLab => vec![Open, AssignedToMe, Mine, Closed],
        CodeHostKind::AzureDevOps => vec![AssignedToMe, Active, New, Resolved],
    }
}

/// Whether `issue` belongs under `filter` for `viewer`: for a list already
/// read (after an edit, say). The Azure DevOps chips read the work item's own
/// state.
#[uniffi::export]
pub fn code_issue_matches(
    issue: CodeIssue,
    filter: CodeIssueFilter,
    viewer: Option<CodeHostUser>,
) -> bool {
    let is_open = issue.state == CodeIssueState::Open;
    let process_state = issue.work_item.map(|item| item.process_state);
    let is_in = |states: &[&str]| {
        process_state
            .as_deref()
            .map(|state| states.contains(&state))
    };
    let is_viewer = |name: &str| viewer.as_ref().is_some_and(|viewer| viewer.is_named(name));
    match filter {
        CodeIssueFilter::Open => is_open,
        CodeIssueFilter::Closed => !is_open,
        CodeIssueFilter::AssignedToMe => {
            is_open
                && issue.assignees.iter().any(|assignee| is_viewer(assignee))
                && is_in(&RESOLVED_WORK_ITEM_STATES) != Some(true)
        }
        CodeIssueFilter::Mine => is_open && issue.author.as_deref().is_some_and(is_viewer),
        CodeIssueFilter::Active => is_in(&ACTIVE_WORK_ITEM_STATES).unwrap_or(false),
        CodeIssueFilter::New => is_in(&NEW_WORK_ITEM_STATES).unwrap_or(false),
        CodeIssueFilter::Resolved => is_in(&RESOLVED_WORK_ITEM_STATES).unwrap_or(!is_open),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::codehost::model::issues::CodeWorkItemFields;

    fn issue(state: CodeIssueState, author: &str, assignee: &str) -> CodeIssue {
        CodeIssue {
            number: 1,
            title: "a".into(),
            state,
            close_reason: None,
            author: Some(author.into()),
            labels: vec![],
            assignees: vec![assignee.into()],
            created_at_ms: None,
            updated_at_ms: None,
            closed_at_ms: None,
            comment_count: None,
            body: None,
            task_progress: None,
            sub_issues: vec![],
            sub_issue_progress: None,
            web_url: None,
            work_item: None,
        }
    }

    fn viewer() -> Option<CodeHostUser> {
        Some(CodeHostUser {
            login: "octocat".into(),
            display_name: Some("The Octocat".into()),
            id: None,
        })
    }

    #[test]
    fn filters_read_the_issue_as_the_viewer() {
        use CodeIssueFilter::{AssignedToMe, Closed, Mine, Open};
        let mine = issue(CodeIssueState::Open, "OCTOCAT", "mona");
        let assigned = issue(CodeIssueState::Open, "mona", "The Octocat");
        let closed = issue(CodeIssueState::Closed, "octocat", "octocat");
        for (issue, open, assigned_to_me, is_mine, is_closed) in [
            (&mine, true, false, true, false),
            (&assigned, true, true, false, false),
            (&closed, false, false, false, true),
        ] {
            let matches = |filter| code_issue_matches(issue.clone(), filter, viewer());
            assert_eq!(matches(Open), open);
            assert_eq!(matches(AssignedToMe), assigned_to_me);
            assert_eq!(matches(Mine), is_mine);
            assert_eq!(matches(Closed), is_closed);
        }
        assert!(!code_issue_matches(mine, Mine, None));
    }

    #[test]
    fn work_items_are_read_by_their_own_state() {
        let item = |state: &str| CodeIssue {
            work_item: Some(CodeWorkItemFields {
                item_type: "Bug".into(),
                process_state: state.into(),
                area_path: None,
                iteration_path: None,
            }),
            ..issue(CodeIssueState::Open, "mona", "octocat")
        };
        let matches = |state, filter| code_issue_matches(item(state), filter, viewer());
        assert!(matches("Doing", CodeIssueFilter::Active));
        assert!(matches("To Do", CodeIssueFilter::New));
        assert!(matches("Resolved", CodeIssueFilter::Resolved));
        assert!(!matches("Resolved", CodeIssueFilter::AssignedToMe));
        assert!(matches("Active", CodeIssueFilter::AssignedToMe));
    }

    #[test]
    fn each_host_has_its_chips() {
        assert_eq!(
            code_issue_filters(CodeHostKind::GitHub)[0],
            CodeIssueFilter::Open
        );
        assert_eq!(
            code_issue_filters(CodeHostKind::AzureDevOps)[0],
            CodeIssueFilter::AssignedToMe
        );
    }
}
