//! Issues and their comments. The tasks of an issue are only in GraphQL:
//! there are no sub-issues here.
//!
//! A write takes the Reporter role; a Guest may only open issues.

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{lossy, next_cursor, page_number, page_url, username, GitLab, Person, FULL_PAGE};
use crate::providers::codehost::areas::issues::IssuesApi;
use crate::providers::codehost::concurrency::join_all;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::logic::tasks;
use crate::providers::codehost::model::issues::{
    CodeIssue, CodeIssueComment, CodeIssueDraft, CodeIssueEdit, CodeIssueFilter, CodeIssuePage,
    CodeIssueState, CodeLabel, CodeTaskProgress,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{web_url, CodeHostUser};

const ISSUES_PER_PAGE: &str = "30";
const COMMENT_PAGES: usize = 3;

#[async_trait::async_trait]
impl IssuesApi for GitLab {
    async fn issues(
        &self,
        repository: &CodeHostRepository,
        filter: CodeIssueFilter,
        viewer: Option<&CodeHostUser>,
        cursor: Option<&str>,
    ) -> Result<CodeIssuePage> {
        let page = page_number(cursor);
        let page_text = page.to_string();
        let state = if filter == CodeIssueFilter::Closed {
            "closed"
        } else {
            "opened"
        };
        let mut query = vec![
            ("state", state),
            ("order_by", "updated_at"),
            ("sort", "desc"),
            ("with_labels_details", "true"),
            ("per_page", ISSUES_PER_PAGE),
            ("page", page_text.as_str()),
        ];
        let person = match filter {
            CodeIssueFilter::AssignedToMe => Some("assignee_username"),
            CodeIssueFilter::Mine => Some("author_username"),
            // The last three are Azure DevOps'.
            CodeIssueFilter::Open
            | CodeIssueFilter::Closed
            | CodeIssueFilter::Active
            | CodeIssueFilter::New
            | CodeIssueFilter::Resolved => None,
        };
        if let Some(person) = person {
            let Some(viewer) = viewer else {
                return Ok(CodeIssuePage {
                    items: Vec::new(),
                    next_cursor: None,
                });
            };
            query.push((person, viewer.login.as_str()));
        }
        let url = self.project_url(repository, "/issues", &query)?;
        let answer = self.http.get(url).await?;
        let issues: Vec<IssueWire> = answer.json()?;
        Ok(CodeIssuePage {
            items: issues.into_iter().map(Into::into).collect(),
            next_cursor: next_cursor(&answer, page),
        })
    }

    async fn issue(&self, repository: &CodeHostRepository, number: i64) -> Result<CodeIssue> {
        let url = self.project_url(repository, &format!("/issues/{number}"), &[])?;
        let issue: IssueWire = self.http.get_json(url).await?;
        Ok(issue.into())
    }

    /// Without the notes GitLab writes itself.
    async fn issue_comments(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> Result<Vec<CodeIssueComment>> {
        let url = self.project_url(
            repository,
            &format!("/issues/{number}/notes"),
            &[
                ("sort", "asc"),
                ("order_by", "created_at"),
                ("per_page", FULL_PAGE),
            ],
        )?;
        let notes: Vec<Value> = self.http.get_all(url, COMMENT_PAGES).await?;
        Ok(lossy::<IssueNoteWire>(notes)
            .into_iter()
            .filter(|note| note.system != Some(true))
            .map(|note| note.into_comment(repository, number))
            .collect())
    }

    async fn create_issue(
        &self,
        repository: &CodeHostRepository,
        draft: &CodeIssueDraft,
    ) -> Result<CodeIssue> {
        let mut body = json!({ "title": draft.title });
        if !draft.body.is_empty() {
            body["description"] = draft.body.as_str().into();
        }
        if !draft.labels.is_empty() {
            body["labels"] = draft.labels.join(",").into();
        }
        if !draft.assignees.is_empty() {
            body["assignee_ids"] = json!(self.user_ids(&draft.assignees).await?);
        }
        let created: IssueWire = self
            .write(Method::POST, repository, "/issues", Some(&body))
            .await?
            .json()?;
        Ok(created.into())
    }

    /// GitLab keeps no reason for closing.
    async fn edit_issue(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        edit: &CodeIssueEdit,
    ) -> Result<CodeIssue> {
        let mut fields = Map::new();
        if let Some(title) = &edit.title {
            fields.insert("title".into(), title.as_str().into());
        }
        if let Some(body) = &edit.body {
            fields.insert("description".into(), body.as_str().into());
        }
        if let Some(labels) = &edit.labels {
            fields.insert("labels".into(), labels.join(",").into());
        }
        if let Some(assignees) = &edit.assignees {
            let ids = self.user_ids(assignees).await?;
            fields.insert("assignee_ids".into(), json!(ids));
        }
        if let Some(state) = edit.state {
            let event = match state {
                CodeIssueState::Closed => "close",
                CodeIssueState::Open => "reopen",
            };
            fields.insert("state_event".into(), event.into());
        }
        let path = format!("/issues/{number}");
        let updated: IssueWire = self
            .write(Method::PUT, repository, &path, Some(&fields.into()))
            .await?
            .json()?;
        Ok(updated.into())
    }

    async fn add_issue_comment(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        body: &str,
    ) -> Result<CodeIssueComment> {
        let path = format!("/issues/{number}/notes");
        let note: IssueNoteWire = self
            .write(
                Method::POST,
                repository,
                &path,
                Some(&json!({ "body": body })),
            )
            .await?
            .json()?;
        Ok(note.into_comment(repository, number))
    }

    /// The first 100.
    async fn issue_labels(&self, repository: &CodeHostRepository) -> Result<Vec<CodeLabel>> {
        let url = self.project_url(repository, "/labels", &[("per_page", FULL_PAGE)])?;
        let labels: Vec<LabelWire> = self.http.get_json(url).await?;
        Ok(labels.into_iter().map(Into::into).collect())
    }
}

impl GitLab {
    /// The ids GitLab assigns by, one lookup per name. A name nobody has ends
    /// it: leaving it out would unassign everyone else's choice in silence.
    async fn user_ids(&self, usernames: &[String]) -> Result<Vec<i64>> {
        let lookups = usernames.iter().map(|username| async move {
            let url = self.http.url("/users", &[("username", username)])?;
            let users: Vec<UserIdWire> = self.http.get_json(url).await?;
            let user = users.first().ok_or_else(|| {
                CodeHostError::invalid_argument("an assignee is not a user of this GitLab")
            })?;
            Ok(user.id)
        });
        join_all(lookups).await.into_iter().collect()
    }
}

// MARK: - Wire types

#[derive(Deserialize)]
struct UserIdWire {
    id: i64,
}

/// An object with `with_labels_details`, else only its name.
#[derive(Deserialize)]
#[serde(untagged)]
enum LabelWire {
    Name(String),
    Detailed { name: String, color: Option<String> },
}

impl From<LabelWire> for CodeLabel {
    fn from(wire: LabelWire) -> Self {
        match wire {
            LabelWire::Name(name) => Self::new(name, None),
            LabelWire::Detailed { name, color } => Self::new(name, color.as_deref()),
        }
    }
}

#[derive(Deserialize)]
struct TaskCountWire {
    count: Option<u32>,
    completed_count: Option<u32>,
}

#[derive(Deserialize)]
struct IssueWire {
    iid: i64,
    title: String,
    state: String,
    author: Option<Person>,
    assignees: Option<Vec<Person>>,
    labels: Option<Vec<LabelWire>>,
    description: Option<String>,
    user_notes_count: Option<u32>,
    task_completion_status: Option<TaskCountWire>,
    web_url: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
    closed_at: Option<String>,
}

impl From<IssueWire> for CodeIssue {
    fn from(wire: IssueWire) -> Self {
        let counted = wire.task_completion_status.and_then(|status| {
            let total = status.count.filter(|count| *count > 0)?;
            Some(CodeTaskProgress {
                completed: status.completed_count.unwrap_or(0),
                total,
            })
        });
        Self {
            number: wire.iid,
            title: wire.title,
            state: if wire.state == "closed" {
                CodeIssueState::Closed
            } else {
                CodeIssueState::Open
            },
            close_reason: None,
            author: username(wire.author),
            labels: wire
                .labels
                .unwrap_or_default()
                .into_iter()
                .map(Into::into)
                .collect(),
            assignees: wire
                .assignees
                .unwrap_or_default()
                .into_iter()
                .filter_map(|person| username(Some(person)))
                .collect(),
            created_at_ms: date::parse_ms(wire.created_at.as_deref()),
            updated_at_ms: date::parse_ms(wire.updated_at.as_deref()),
            closed_at_ms: date::parse_ms(wire.closed_at.as_deref()),
            comment_count: wire.user_notes_count,
            task_progress: counted
                .or_else(|| wire.description.as_deref().and_then(tasks::progress)),
            body: wire.description,
            sub_issues: Vec::new(),
            sub_issue_progress: None,
            web_url: web_url(wire.web_url.as_deref()),
            work_item: None,
        }
    }
}

#[derive(Deserialize)]
struct IssueNoteWire {
    id: i64,
    body: Option<String>,
    author: Option<Person>,
    created_at: Option<String>,
    system: Option<bool>,
}

impl IssueNoteWire {
    fn into_comment(self, repository: &CodeHostRepository, number: i64) -> CodeIssueComment {
        CodeIssueComment {
            author: username(self.author),
            body: self.body.unwrap_or_default(),
            created_at_ms: date::parse_ms(self.created_at.as_deref()),
            web_url: page_url(repository.web_url.as_deref(), &format!("-/issues/{number}"))
                .map(|page| format!("{page}#note_{}", self.id)),
            id: self.id.to_string(),
        }
    }
}

#[cfg(test)]
#[path = "issues_tests.rs"]
mod tests;
