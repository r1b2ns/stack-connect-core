//! Issues, their sub-issues and comments.
//!
//! Writes take "Issues: Read and write" on a fine-grained token, `repo` (or
//! `public_repo` on a public repository) on a classic one.

use reqwest::Method;
use serde::de::IgnoredAny;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{login, next_cursor, page_number, Account, GitHub, FULL_PAGE};
use crate::providers::codehost::areas::issues::IssuesApi;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::Refusals;
use crate::providers::codehost::logic::tasks;
use crate::providers::codehost::model::issues::{
    CodeIssue, CodeIssueCloseReason, CodeIssueComment, CodeIssueDraft, CodeIssueEdit,
    CodeIssueFilter, CodeIssuePage, CodeIssueReference, CodeIssueState, CodeLabel,
    CodeTaskProgress,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{web_url, CodeHostUser};

const ISSUES_PER_PAGE: &str = "30";
const MAX_SUB_ISSUES: &str = "50";
const COMMENT_PAGES: usize = 3;

#[async_trait::async_trait]
impl IssuesApi for GitHub {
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
            "open"
        };
        let mut query = vec![
            ("state", state),
            ("sort", "updated"),
            ("direction", "desc"),
            ("per_page", ISSUES_PER_PAGE),
            ("page", page_text.as_str()),
        ];
        let person = match filter {
            CodeIssueFilter::AssignedToMe => Some("assignee"),
            CodeIssueFilter::Mine => Some("creator"),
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
        let url = self.repository_url(repository, "/issues", &query)?;
        let answer = self.http.get(url).await?;
        let issues: Vec<IssueWire> = answer.json()?;
        Ok(CodeIssuePage {
            items: issues
                .into_iter()
                .filter(|issue| issue.pull_request.is_none())
                .map(Into::into)
                .collect(),
            next_cursor: next_cursor(&answer, page),
        })
    }

    async fn issue(&self, repository: &CodeHostRepository, number: i64) -> Result<CodeIssue> {
        let path = format!("/issues/{number}");
        let url = self.repository_url(repository, &path, &[])?;
        let wire: IssueWire = self.http.get_json(url).await?;
        if wire.pull_request.is_some() {
            return Err(CodeHostError::NotFound);
        }
        let mut issue = CodeIssue::from(wire);
        if issue.sub_issue_progress.is_some() {
            let url = self.repository_url(
                repository,
                &format!("{path}/sub_issues"),
                &[("per_page", MAX_SUB_ISSUES)],
            )?;
            // The issue is worth showing without them.
            let sub_issues: Vec<IssueWire> = self.http.get_json(url).await.unwrap_or_default();
            issue.sub_issues = sub_issues
                .into_iter()
                .map(|sub_issue| CodeIssueReference {
                    number: sub_issue.number,
                    state: state(&sub_issue.state),
                    title: sub_issue.title,
                    web_url: web_url(sub_issue.html_url.as_deref()),
                })
                .collect();
        }
        Ok(issue)
    }

    async fn issue_comments(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> Result<Vec<CodeIssueComment>> {
        let url = self.repository_url(
            repository,
            &format!("/issues/{number}/comments"),
            &[("per_page", FULL_PAGE)],
        )?;
        let comments: Vec<IssueCommentWire> = self.http.get_all(url, COMMENT_PAGES).await?;
        Ok(comments.into_iter().map(Into::into).collect())
    }

    async fn create_issue(
        &self,
        repository: &CodeHostRepository,
        draft: &CodeIssueDraft,
    ) -> Result<CodeIssue> {
        let mut body = json!({ "title": draft.title });
        if !draft.body.is_empty() {
            body["body"] = draft.body.as_str().into();
        }
        if !draft.labels.is_empty() {
            body["labels"] = json!(draft.labels);
        }
        if !draft.assignees.is_empty() {
            body["assignees"] = json!(draft.assignees);
        }
        let url = self.repository_url(repository, "/issues", &[])?;
        let created: IssueWire = self
            .http
            .write(Method::POST, url, Some(&body), Refusals::default())
            .await?
            .json()?;
        Ok(created.into())
    }

    /// GitHub reads a null as "clear": what is not edited stays out.
    async fn edit_issue(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        edit: &CodeIssueEdit,
    ) -> Result<CodeIssue> {
        let mut body = Map::new();
        let mut set = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                body.insert(key.to_string(), value);
            }
        };
        set("title", edit.title.as_deref().map(Into::into));
        set("body", edit.body.as_deref().map(Into::into));
        set("labels", edit.labels.as_ref().map(|labels| json!(labels)));
        set(
            "assignees",
            edit.assignees.as_ref().map(|people| json!(people)),
        );
        if let Some(state) = edit.state {
            let (state, reason) = match (state, edit.close_reason) {
                (CodeIssueState::Open, _) => ("open", "reopened"),
                (CodeIssueState::Closed, Some(CodeIssueCloseReason::NotPlanned)) => {
                    ("closed", "not_planned")
                }
                (CodeIssueState::Closed, Some(CodeIssueCloseReason::Duplicate)) => {
                    ("closed", "duplicate")
                }
                (CodeIssueState::Closed, Some(CodeIssueCloseReason::Completed) | None) => {
                    ("closed", "completed")
                }
            };
            set("state", Some(state.into()));
            set("state_reason", Some(reason.into()));
        }
        let url = self.repository_url(repository, &format!("/issues/{number}"), &[])?;
        let updated: IssueWire = self
            .http
            .write(
                Method::PATCH,
                url,
                Some(&Value::Object(body)),
                Refusals::default(),
            )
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
        let url = self.repository_url(repository, &format!("/issues/{number}/comments"), &[])?;
        let comment: IssueCommentWire = self
            .http
            .write(
                Method::POST,
                url,
                Some(&json!({ "body": body })),
                Refusals::default(),
            )
            .await?
            .json()?;
        Ok(comment.into())
    }

    async fn issue_labels(&self, repository: &CodeHostRepository) -> Result<Vec<CodeLabel>> {
        let url = self.repository_url(repository, "/labels", &[("per_page", FULL_PAGE)])?;
        let labels: Vec<LabelWire> = self.http.get_json(url).await?;
        Ok(labels.into_iter().filter_map(LabelWire::label).collect())
    }
}

fn state(state: &str) -> CodeIssueState {
    match state {
        "closed" => CodeIssueState::Closed,
        _ => CodeIssueState::Open,
    }
}

// MARK: - Wire types

#[derive(Deserialize)]
struct IssueWire {
    number: i64,
    title: String,
    state: String,
    state_reason: Option<String>,
    user: Option<Account>,
    labels: Option<Vec<LabelWire>>,
    assignees: Option<Vec<Account>>,
    comments: Option<u32>,
    body: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
    closed_at: Option<String>,
    html_url: Option<String>,
    /// There when the issue is a pull request.
    pull_request: Option<IgnoredAny>,
    sub_issues_summary: Option<SubIssuesWire>,
}

#[derive(Deserialize)]
struct LabelWire {
    name: Option<String>,
    color: Option<String>,
}

impl LabelWire {
    fn label(self) -> Option<CodeLabel> {
        Some(CodeLabel::new(self.name?, self.color.as_deref()))
    }
}

#[derive(Deserialize)]
struct SubIssuesWire {
    total: Option<u32>,
    completed: Option<u32>,
}

impl From<IssueWire> for CodeIssue {
    fn from(wire: IssueWire) -> Self {
        Self {
            number: wire.number,
            title: wire.title,
            state: state(&wire.state),
            close_reason: match wire.state_reason.as_deref() {
                Some("completed") => Some(CodeIssueCloseReason::Completed),
                Some("not_planned") => Some(CodeIssueCloseReason::NotPlanned),
                Some("duplicate") => Some(CodeIssueCloseReason::Duplicate),
                _ => None,
            },
            author: login(wire.user),
            labels: wire
                .labels
                .unwrap_or_default()
                .into_iter()
                .filter_map(LabelWire::label)
                .collect(),
            assignees: wire
                .assignees
                .unwrap_or_default()
                .into_iter()
                .filter_map(|account| account.login)
                .collect(),
            created_at_ms: date::parse_ms(wire.created_at.as_deref()),
            updated_at_ms: date::parse_ms(wire.updated_at.as_deref()),
            closed_at_ms: date::parse_ms(wire.closed_at.as_deref()),
            comment_count: wire.comments,
            task_progress: wire.body.as_deref().and_then(tasks::progress),
            body: wire.body,
            sub_issues: Vec::new(),
            sub_issue_progress: wire.sub_issues_summary.and_then(|summary| {
                Some(CodeTaskProgress {
                    total: summary.total.filter(|total| *total > 0)?,
                    completed: summary.completed.unwrap_or(0),
                })
            }),
            web_url: web_url(wire.html_url.as_deref()),
            work_item: None,
        }
    }
}

#[derive(Deserialize)]
struct IssueCommentWire {
    id: i64,
    user: Option<Account>,
    body: Option<String>,
    created_at: Option<String>,
    html_url: Option<String>,
}

impl From<IssueCommentWire> for CodeIssueComment {
    fn from(wire: IssueCommentWire) -> Self {
        Self {
            id: wire.id.to_string(),
            author: login(wire.user),
            body: wire.body.unwrap_or_default(),
            created_at_ms: date::parse_ms(wire.created_at.as_deref()),
            web_url: web_url(wire.html_url.as_deref()),
        }
    }
}

#[cfg(test)]
#[path = "issues_tests.rs"]
mod tests;
