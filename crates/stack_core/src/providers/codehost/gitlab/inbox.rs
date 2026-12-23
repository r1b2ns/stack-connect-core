//! The To-Do list, which stands for the inbox. An item is done or pending;
//! marking one done takes the `api` scope.

use reqwest::Method;
use serde::Deserialize;
use serde_json::Value;

use super::{lossy, GitLab};
use crate::providers::codehost::date;
use crate::providers::codehost::error::Result;
use crate::providers::codehost::http::Refusals;
use crate::providers::codehost::model::feed::{
    CodeFeedTarget, CodeInboxFilter, CodeInboxItem, CodeInboxReason, CodeInboxSubjectKind,
};
use crate::providers::codehost::model::web_url;

const INBOX_LIMIT: usize = 50;
const TODOS_PER_PAGE: &str = "50";

impl GitLab {
    pub(super) async fn todos(&self, filter: CodeInboxFilter) -> Result<Vec<CodeInboxItem>> {
        let mut items = self.todos_as("pending").await?;
        match filter {
            CodeInboxFilter::Unread => {}
            CodeInboxFilter::Participating => items.retain(|item| item.is_participating),
            // Without a state GitLab only lists the pending ones.
            CodeInboxFilter::All => {
                items.extend(self.todos_as("done").await?);
                items.sort_by_key(|item| std::cmp::Reverse(item.updated_at_ms));
                items.truncate(INBOX_LIMIT);
            }
        }
        Ok(items)
    }

    async fn todos_as(&self, state: &str) -> Result<Vec<CodeInboxItem>> {
        let query = [("state", state), ("per_page", TODOS_PER_PAGE)];
        let todos: Vec<Value> = self.http.get_json(self.http.url("/todos", &query)?).await?;
        Ok(lossy::<TodoWire>(todos)
            .into_iter()
            .filter_map(TodoWire::into_item)
            .collect())
    }

    /// A write on the account, without a body.
    pub(super) async fn write_account(&self, method: Method, path: &str) -> Result<()> {
        let url = self.http.url(path, &[])?;
        self.http
            .write(method, url, None, Refusals::default())
            .await?;
        Ok(())
    }
}

fn reason(action: Option<&str>) -> CodeInboxReason {
    match action {
        Some("review_requested") => CodeInboxReason::ReviewRequested,
        Some("build_failed") => CodeInboxReason::CiFailed,
        Some("mentioned" | "directly_addressed") => CodeInboxReason::Mention,
        Some("assigned") => CodeInboxReason::Assigned,
        Some("approval_required") => CodeInboxReason::ApprovalRequired,
        Some("unmergeable") => CodeInboxReason::StateChange,
        Some("review_submitted") => CodeInboxReason::Comment,
        // marked, merge_train_removed, member_access_requested…
        _ => CodeInboxReason::Other,
    }
}

// MARK: - Wire types

#[derive(Deserialize)]
struct TodoWire {
    id: i64,
    action_name: Option<String>,
    target_type: Option<String>,
    target: Option<TargetWire>,
    target_url: Option<String>,
    body: Option<String>,
    /// "pending" or "done".
    state: Option<String>,
    project: Option<TodoProjectWire>,
    created_at: Option<String>,
    updated_at: Option<String>,
}

#[derive(Deserialize)]
struct TodoProjectWire {
    path_with_namespace: Option<String>,
}

#[derive(Deserialize)]
struct TargetWire {
    /// The SHA of a commit; a number for the others.
    id: Option<Value>,
    iid: Option<i64>,
    title: Option<String>,
}

impl TodoWire {
    /// What it is about and where it opens; `None` when it does not say.
    fn subject(
        &self,
        reason: CodeInboxReason,
        repository_path: &str,
    ) -> Option<(CodeInboxSubjectKind, CodeFeedTarget)> {
        // GitLab names the merge request or the commit, not the pipeline.
        let failed_run = CodeFeedTarget::Run {
            run_id: None,
            job_id: None,
        };
        let is_failed_run = reason == CodeInboxReason::CiFailed;
        let number = || self.target.as_ref()?.iid;
        Some(match self.target_type.as_deref() {
            Some("MergeRequest") => {
                let request = CodeFeedTarget::PullRequest {
                    number: number()?,
                    comment_id: None,
                    opens_review: reason == CodeInboxReason::ReviewRequested,
                };
                let target = if is_failed_run { failed_run } else { request };
                (CodeInboxSubjectKind::PullRequest, target)
            }
            Some("Issue") => (
                CodeInboxSubjectKind::Issue,
                CodeFeedTarget::Issue {
                    number: number()?,
                    comment_id: None,
                },
            ),
            Some("Commit") if is_failed_run => (CodeInboxSubjectKind::Run, failed_run),
            Some("Commit") => {
                let sha = self.target.as_ref()?.id.as_ref()?.as_str()?.to_string();
                (CodeInboxSubjectKind::Commit, CodeFeedTarget::Commit { sha })
            }
            _ => {
                let target = web_url(self.target_url.as_deref()).map_or_else(
                    || CodeFeedTarget::Repository {
                        path: repository_path.to_string(),
                    },
                    |url| CodeFeedTarget::Web { url },
                );
                (CodeInboxSubjectKind::Other, target)
            }
        })
    }

    /// `None` for one of a group (an epic), which no repository shows.
    fn into_item(self) -> Option<CodeInboxItem> {
        let repository_path = self.project.as_ref()?.path_with_namespace.clone()?;
        let reason = reason(self.action_name.as_deref());
        let (subject_kind, target) = self.subject(reason, &repository_path)?;
        let is_unread = self.state.as_deref() == Some("pending");
        Some(CodeInboxItem {
            id: self.id.to_string(),
            repository_path,
            title: self
                .target
                .and_then(|target| target.title)
                .or(self.body)
                .unwrap_or_default(),
            reason,
            is_participating: reason.is_participating(),
            subject_kind,
            is_unread,
            updated_at_ms: date::parse_ms(self.updated_at.as_deref())
                .or_else(|| date::parse_ms(self.created_at.as_deref())),
            target,
            web_url: web_url(self.target_url.as_deref()),
            can_mark_read: is_unread,
        })
    }
}

#[cfg(test)]
#[path = "inbox_tests.rs"]
mod tests;
