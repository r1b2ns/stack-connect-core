//! Work items, which stand for issues. They belong to the project, not to the
//! repository.
//!
//! A write takes Work Items with Read & write.

use std::collections::HashMap;

use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{json, Value};

use super::history::offset;
use super::{name_of, project_page, AzureDevOps, Identity, API_VERSION_KEY};
use crate::logging::{self, target};
use crate::providers::codehost::areas::issues::IssuesApi;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{segment, Answer, Refusals};
use crate::providers::codehost::logic::issues::{
    ACTIVE_WORK_ITEM_STATES, NEW_WORK_ITEM_STATES, RESOLVED_WORK_ITEM_STATES,
};
use crate::providers::codehost::logic::{html_text, tasks};
use crate::providers::codehost::model::issues::{
    CodeIssue, CodeIssueComment, CodeIssueDraft, CodeIssueEdit, CodeIssueFilter, CodeIssuePage,
    CodeIssueReference, CodeIssueState, CodeLabel, CodeTaskProgress, CodeWorkItemFields,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{count, non_blank, CodeHostUser};

const PAGE: usize = 30;
/// The most work items a query finds.
const QUERY_LIMIT: &str = "200";
/// The most the API reads at once.
const BATCH: usize = 200;
const COMMENT_LIMIT: &str = "200";
const COMMENTS_VERSION: &str = "7.1-preview.4";
const JSON_PATCH: &str = "application/json-patch+json";
const DEFAULT_TYPE: &str = "Bug";
/// A link from a work item to its child.
const CHILD_LINK: &str = "System.LinkTypes.Hierarchy-Forward";
/// Closed, whatever the process (Agile, Scrum, CMMI, Basic).
const CLOSED_STATES: [&str; 3] = ["Closed", "Done", "Removed"];
/// What a list reads of each: not the description.
const LIST_FIELDS: &str = "System.Id,System.Title,System.State,System.WorkItemType,\
    System.AssignedTo,System.CreatedBy,System.Tags,System.AreaPath,System.IterationPath,\
    System.CreatedDate,System.ChangedDate,Microsoft.VSTS.Common.ClosedDate,System.CommentCount";

const TITLE_FIELD: &str = "System.Title";
const DESCRIPTION_FIELD: &str = "System.Description";
const TAGS_FIELD: &str = "System.Tags";
const ASSIGNEE_FIELD: &str = "System.AssignedTo";
const STATE_FIELD: &str = "System.State";

#[async_trait::async_trait]
impl IssuesApi for AzureDevOps {
    /// Of the project, the last changed first. The host knows who "me" is.
    async fn issues(
        &self,
        repository: &CodeHostRepository,
        filter: CodeIssueFilter,
        _viewer: Option<&CodeHostUser>,
        cursor: Option<&str>,
    ) -> Result<CodeIssuePage> {
        // The query runs again for each page: it only finds numbers.
        let numbers = self.work_item_numbers(repository, filter).await?;
        let start = offset(cursor).min(numbers.len());
        let end = start.saturating_add(PAGE).min(numbers.len());
        let page = &numbers[start..end];
        let mut found: HashMap<i64, WorkItemWire> = self
            .work_items(repository, page)
            .await?
            .into_iter()
            .map(|item| (item.id, item))
            .collect();
        Ok(CodeIssuePage {
            items: page
                .iter()
                .filter_map(|number| found.remove(number))
                .map(|item| item.into_issue(repository))
                .collect(),
            next_cursor: (end < numbers.len()).then(|| end.to_string()),
        })
    }

    /// With its children, best effort.
    async fn issue(&self, repository: &CodeHostRepository, number: i64) -> Result<CodeIssue> {
        let path = format!("/wit/workitems/{number}");
        let url = self.project_url(repository, &path, &[("$expand", "relations")])?;
        let item: WorkItemWire = self.read_scoped(self.get_json(url)).await?;
        let children = item.children();
        let mut issue = item.into_issue(repository);
        if !children.is_empty() {
            let children = self.work_items(repository, &children).await;
            issue.sub_issues = children
                .unwrap_or_default()
                .into_iter()
                .map(|child| CodeIssueReference {
                    number: child.id,
                    state: child.fields.issue_state(),
                    title: child.fields.title.unwrap_or_default(),
                    web_url: work_item_page(repository, child.id),
                })
                .collect();
            issue.sub_issue_progress = progress(&issue.sub_issues);
        }
        Ok(issue)
    }

    /// The first 200, as plain text.
    async fn issue_comments(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> Result<Vec<CodeIssueComment>> {
        let query = [("order", "asc"), ("$top", COMMENT_LIMIT)];
        let url = self.comments_url(repository, number, &query)?;
        let list: CommentListWire = self.read_scoped(self.get_json(url)).await?;
        Ok(list
            .comments
            .unwrap_or_default()
            .into_iter()
            .map(|comment| comment.into_comment(repository, number))
            .collect())
    }

    /// Its tags are free text and it has one assignee: the first.
    async fn create_issue(
        &self,
        repository: &CodeHostRepository,
        draft: &CodeIssueDraft,
    ) -> Result<CodeIssue> {
        let mut changes = vec![set(TITLE_FIELD, &draft.title)];
        if !draft.body.is_empty() {
            let html = html_text::from_plain_text(&draft.body);
            changes.push(set(DESCRIPTION_FIELD, &html));
        }
        if !draft.labels.is_empty() {
            changes.push(set(TAGS_FIELD, &draft.labels.join("; ")));
        }
        if let Some(assignee) = draft.assignees.first() {
            changes.push(set(ASSIGNEE_FIELD, assignee));
        }
        let kind = non_blank(draft.work_item_type.as_deref());
        let kind = kind.as_deref().unwrap_or(DEFAULT_TYPE);
        let path = format!("/wit/workitems/${}", segment(kind));
        let url = self.project_url(repository, &path, &[])?;
        let created: WorkItemWire = self
            .patch_fields(Method::POST, url, changes)
            .await?
            .json()?;
        Ok(created.into_issue(repository))
    }

    /// Closing moves it to the state its process ends in, reopening to the one
    /// it starts in. No reason is kept.
    async fn edit_issue(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        edit: &CodeIssueEdit,
    ) -> Result<CodeIssue> {
        let mut changes = Vec::new();
        if let Some(title) = &edit.title {
            changes.push(set(TITLE_FIELD, title));
        }
        if let Some(body) = &edit.body {
            changes.push(set(DESCRIPTION_FIELD, &html_text::from_plain_text(body)));
        }
        if let Some(labels) = &edit.labels {
            changes.push(set(TAGS_FIELD, &labels.join("; ")));
        }
        if let Some(assignees) = &edit.assignees {
            let assignee = assignees.first().map(String::as_str).unwrap_or_default();
            changes.push(set(ASSIGNEE_FIELD, assignee));
        }
        if let Some(state) = edit.state {
            let state = self.process_state(repository, number, state).await?;
            changes.push(set(STATE_FIELD, &state));
        }
        let path = format!("/wit/workitems/{number}");
        let url = self.project_url(repository, &path, &[])?;
        let updated: WorkItemWire = self
            .patch_fields(Method::PATCH, url, changes)
            .await?
            .json()?;
        Ok(updated.into_issue(repository))
    }

    async fn add_issue_comment(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        body: &str,
    ) -> Result<CodeIssueComment> {
        let url = self.comments_url(repository, number, &[])?;
        let payload = json!({ "text": html_text::from_plain_text(body) });
        let comment: CommentWire = self
            .write(Method::POST, url, Some(&payload))
            .await?
            .json()?;
        Ok(comment.into_comment(repository, number))
    }

    /// Tags are free text: there is no list to choose from.
    async fn issue_labels(&self, _repository: &CodeHostRepository) -> Result<Vec<CodeLabel>> {
        Ok(Vec::new())
    }
}

impl AzureDevOps {
    /// The numbers of the project's work items under `filter`, the last
    /// changed first.
    pub(super) async fn work_item_numbers(
        &self,
        repository: &CodeHostRepository,
        filter: CodeIssueFilter,
    ) -> Result<Vec<i64>> {
        let url = self.project_url(repository, "/wit/wiql", &[("$top", QUERY_LIMIT)])?;
        let body = json!({ "query": query_for(filter) });
        // A read, though it is a POST: its refusals are those of a read.
        let found = self.read_scoped(async {
            let answer = self
                .http
                .send_unchecked(Method::POST, url, Some(&body))
                .await?;
            if super::is_sign_in_page(&answer) {
                return Err(CodeHostError::InvalidToken);
            }
            self.http.check(answer)?.json::<QueryResultWire>()
        });
        Ok(found
            .await?
            .work_items
            .unwrap_or_default()
            .into_iter()
            .map(|item| item.id)
            .collect())
    }

    /// What a list shows of the work items `numbers`; those that are gone are
    /// left out.
    pub(super) async fn work_items(
        &self,
        repository: &CodeHostRepository,
        numbers: &[i64],
    ) -> Result<Vec<WorkItemWire>> {
        let mut items = Vec::new();
        for batch in numbers.chunks(BATCH) {
            let ids: Vec<String> = batch.iter().map(ToString::to_string).collect();
            let query = [
                ("ids", &*ids.join(",")),
                ("fields", LIST_FIELDS),
                ("errorPolicy", "omit"),
            ];
            let url = self.project_url(repository, "/wit/workitems", &query)?;
            items.extend(self.read_scoped(self.get_list(url)).await?);
        }
        Ok(items)
    }

    fn comments_url(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        query: &[(&str, &str)],
    ) -> Result<Url> {
        let mut query = query.to_vec();
        query.push((API_VERSION_KEY, COMMENTS_VERSION));
        let path = format!("/wit/workItems/{number}/comments");
        self.project_url(repository, &path, &query)
    }

    async fn patch_fields(&self, method: Method, url: Url, changes: Vec<Value>) -> Result<Answer> {
        let body = Value::Array(changes);
        let answer = self
            .http
            .send_unchecked_as(method, url, Some(&body), JSON_PATCH)
            .await?;
        self.check_write(answer, Refusals::default())
    }

    /// The first state of the work item's type that means `state`; the usual
    /// name when its states cannot be read.
    async fn process_state(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        state: CodeIssueState,
    ) -> Result<String> {
        let (category, usual) = match state {
            CodeIssueState::Closed => ("Completed", "Closed"),
            CodeIssueState::Open => ("Proposed", "New"),
        };
        let path = format!("/wit/workitems/{number}");
        let url = self.project_url(repository, &path, &[("fields", "System.WorkItemType")])?;
        let item: WorkItemWire = self.read_scoped(self.get_json(url)).await?;
        let Some(kind) = item.fields.work_item_type else {
            return Ok(usual.to_string());
        };
        let path = format!("/wit/workitemtypes/{}/states", segment(&kind));
        let url = self.project_url(repository, &path, &[])?;
        let states: Vec<StateWire> = match self.get_list(url).await {
            Err(error) if error.is_account_wide() => return Err(error),
            Err(error) => {
                logging::debug(target::CODE_HOST, || {
                    format!("azureDevOps: the states of a work item type were not read: {error}")
                });
                Vec::new()
            }
            Ok(states) => states,
        };
        Ok(states
            .into_iter()
            .find(|state| {
                state
                    .category
                    .as_deref()
                    .is_some_and(|it| it.eq_ignore_ascii_case(category))
            })
            .map_or_else(|| usual.to_string(), |state| state.name))
    }
}

/// The query, in the project of the address, of the work items under
/// `filter`. "Assigned to me" leaves the resolved ones out: they wait for
/// someone else to close them.
fn query_for(filter: CodeIssueFilter) -> String {
    let list = |states: &[&str]| {
        let quoted: Vec<String> = states.iter().map(|state| format!("'{state}'")).collect();
        quoted.join(", ")
    };
    let closed = list(&CLOSED_STATES);
    let states = match filter {
        CodeIssueFilter::Open | CodeIssueFilter::Mine => format!("NOT IN ({closed})"),
        CodeIssueFilter::AssignedToMe => format!("NOT IN ({closed}, 'Resolved')"),
        CodeIssueFilter::Closed => format!("IN ({closed})"),
        CodeIssueFilter::Active => format!("IN ({})", list(&ACTIVE_WORK_ITEM_STATES)),
        CodeIssueFilter::New => format!("IN ({})", list(&NEW_WORK_ITEM_STATES)),
        CodeIssueFilter::Resolved => format!("IN ({})", list(&RESOLVED_WORK_ITEM_STATES)),
    };
    let person = match filter {
        CodeIssueFilter::AssignedToMe => " AND [System.AssignedTo] = @Me",
        CodeIssueFilter::Mine => " AND [System.CreatedBy] = @Me",
        CodeIssueFilter::Open
        | CodeIssueFilter::Closed
        | CodeIssueFilter::Active
        | CodeIssueFilter::New
        | CodeIssueFilter::Resolved => "",
    };
    format!(
        "SELECT [System.Id] FROM WorkItems WHERE [System.TeamProject] = @project \
         AND [System.State] {states}{person} ORDER BY [System.ChangedDate] DESC"
    )
}

/// One change of a JSON Patch: `field` set to `value`, or cleared by a blank
/// one.
fn set(field: &str, value: &str) -> Value {
    json!({ "op": "add", "path": format!("/fields/{field}"), "value": value })
}

/// `…/Mobile/_workitems/edit/12`.
pub(super) fn work_item_page(repository: &CodeHostRepository, number: i64) -> Option<String> {
    project_page(repository).map(|page| format!("{page}/_workitems/edit/{number}"))
}

fn progress(children: &[CodeIssueReference]) -> Option<CodeTaskProgress> {
    let is_closed = |child: &&CodeIssueReference| child.state == CodeIssueState::Closed;
    (!children.is_empty()).then(|| CodeTaskProgress {
        completed: count(children.iter().filter(is_closed).count()),
        total: count(children.len()),
    })
}

// MARK: - Wire types

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueryResultWire {
    work_items: Option<Vec<WorkItemRefWire>>,
}

#[derive(Deserialize)]
struct WorkItemRefWire {
    id: i64,
}

#[derive(Deserialize)]
pub(super) struct WorkItemWire {
    pub(super) id: i64,
    pub(super) fields: FieldsWire,
    relations: Option<Vec<RelationWire>>,
}

#[derive(Deserialize)]
pub(super) struct FieldsWire {
    #[serde(rename = "System.Title")]
    pub(super) title: Option<String>,
    #[serde(rename = "System.State")]
    state: Option<String>,
    #[serde(rename = "System.WorkItemType")]
    work_item_type: Option<String>,
    #[serde(rename = "System.AssignedTo")]
    assigned_to: Option<Identity>,
    #[serde(rename = "System.CreatedBy")]
    created_by: Option<Identity>,
    /// `mobile; login`.
    #[serde(rename = "System.Tags")]
    tags: Option<String>,
    #[serde(rename = "System.AreaPath")]
    area_path: Option<String>,
    #[serde(rename = "System.IterationPath")]
    iteration_path: Option<String>,
    #[serde(rename = "System.CreatedDate")]
    created_date: Option<String>,
    #[serde(rename = "System.ChangedDate")]
    pub(super) changed_date: Option<String>,
    #[serde(rename = "Microsoft.VSTS.Common.ClosedDate")]
    closed_date: Option<String>,
    #[serde(rename = "System.CommentCount")]
    comment_count: Option<u32>,
    #[serde(rename = "System.Description")]
    description: Option<String>,
}

#[derive(Deserialize)]
struct RelationWire {
    rel: Option<String>,
    /// `…/_apis/wit/workItems/12`.
    url: Option<String>,
}

impl FieldsWire {
    fn issue_state(&self) -> CodeIssueState {
        let is_closed = self.state.as_deref().is_some_and(|state| {
            CLOSED_STATES
                .iter()
                .any(|closed| closed.eq_ignore_ascii_case(state))
        });
        if is_closed {
            CodeIssueState::Closed
        } else {
            CodeIssueState::Open
        }
    }
}

impl WorkItemWire {
    /// The numbers of the work items under it.
    fn children(&self) -> Vec<i64> {
        self.relations
            .iter()
            .flatten()
            .filter(|relation| relation.rel.as_deref() == Some(CHILD_LINK))
            .filter_map(|relation| relation.url.as_deref()?.rsplit('/').next()?.parse().ok())
            .collect()
    }

    fn into_issue(self, repository: &CodeHostRepository) -> CodeIssue {
        let state = self.fields.issue_state();
        let fields = self.fields;
        let body = fields
            .description
            .as_deref()
            .and_then(html_text::plain_text);
        CodeIssue {
            number: self.id,
            title: fields.title.unwrap_or_default(),
            state,
            close_reason: None,
            author: name_of(fields.created_by),
            labels: fields
                .tags
                .unwrap_or_default()
                .split(';')
                .filter_map(|tag| non_blank(Some(tag)))
                .map(|tag| CodeLabel::new(tag, None))
                .collect(),
            assignees: name_of(fields.assigned_to).into_iter().collect(),
            created_at_ms: date::parse_ms(fields.created_date.as_deref()),
            updated_at_ms: date::parse_ms(fields.changed_date.as_deref()),
            // One opened again keeps the date.
            closed_at_ms: date::parse_ms(fields.closed_date.as_deref())
                .filter(|_| state == CodeIssueState::Closed),
            comment_count: fields.comment_count,
            task_progress: body.as_deref().and_then(tasks::progress),
            body,
            sub_issues: Vec::new(),
            sub_issue_progress: None,
            web_url: work_item_page(repository, self.id),
            work_item: Some(CodeWorkItemFields {
                item_type: fields.work_item_type.unwrap_or_default(),
                process_state: fields.state.unwrap_or_default(),
                area_path: fields.area_path,
                iteration_path: fields.iteration_path,
            }),
        }
    }
}

#[derive(Deserialize)]
struct CommentListWire {
    comments: Option<Vec<CommentWire>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommentWire {
    id: i64,
    text: Option<String>,
    created_by: Option<Identity>,
    created_date: Option<String>,
}

impl CommentWire {
    fn into_comment(self, repository: &CodeHostRepository, number: i64) -> CodeIssueComment {
        CodeIssueComment {
            id: self.id.to_string(),
            author: name_of(self.created_by),
            body: self
                .text
                .as_deref()
                .and_then(html_text::plain_text)
                .unwrap_or_default(),
            created_at_ms: date::parse_ms(self.created_date.as_deref()),
            web_url: work_item_page(repository, number),
        }
    }
}

/// A state of a type of work item. `category` is the same in every process:
/// `Proposed`, `InProgress`, `Resolved`, `Completed`, `Removed`.
#[derive(Deserialize)]
struct StateWire {
    name: String,
    category: Option<String>,
}

#[cfg(test)]
#[path = "work_items_tests.rs"]
mod tests;
