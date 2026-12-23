//! What happened in the projects. GitLab has no feed of what a person
//! follows: the events of each project are read.

use reqwest::Method;
use serde::Deserialize;
use serde_json::Value;

use super::{excerpt, lossy, page_url, GitLab, FULL_PAGE};
use crate::providers::codehost::areas::feed::FeedApi;
use crate::providers::codehost::concurrency::join_all;
use crate::providers::codehost::date;
use crate::providers::codehost::error::Result;
use crate::providers::codehost::http::segment;
use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::model::feed::{
    CodeActivityEvent, CodeActivityKind, CodeFeedEvent, CodeFeedEventKind, CodeFeedTarget,
    CodeInboxFilter, CodeInboxItem,
};
use crate::providers::codehost::model::history::CodePushReference;
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{web_url, CodeHostUser};

/// Projects whose events the feed reads.
const FEED_PROJECTS: usize = 10;
const EVENTS_PER_PROJECT: &str = "30";
/// The start of a comment a row shows.
const MAX_EXCERPT_CHARS: usize = 200;
const MAX_EVENTS: usize = 100;
const MS_PER_DAY: i64 = 86_400_000;

#[async_trait::async_trait]
impl FeedApi for GitLab {
    /// One call per project, the first 10. One that fails is left out, unless
    /// all do.
    async fn activity(
        &self,
        _viewer: &CodeHostUser,
        repositories: &[CodeHostRepository],
    ) -> Result<Vec<CodeFeedEvent>> {
        let lookups = repositories
            .iter()
            .filter(|repository| repository.host == CodeHostKind::GitLab)
            .take(FEED_PROJECTS)
            .map(|repository| async move {
                let query = [("per_page", EVENTS_PER_PROJECT)];
                let events = self.events(repository, &query).await?;
                Ok(events
                    .into_iter()
                    .filter_map(|event| event.into_feed_event(repository))
                    .collect::<Vec<_>>())
            });
        let mut events = Vec::new();
        let mut first_error = None;
        let mut is_any_read = false;
        for answer in join_all(lookups).await {
            match answer {
                Ok(read) => {
                    is_any_read = true;
                    events.extend(read);
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        match first_error {
            Some(error) if !is_any_read => return Err(error),
            _ => {}
        }
        events.sort_by_key(|event| std::cmp::Reverse(event.date_ms));
        events.truncate(MAX_EVENTS);
        Ok(events)
    }

    /// GitLab filters by day, and leaves the day itself out: the one before is
    /// asked for.
    async fn repository_activity(
        &self,
        repository: &CodeHostRepository,
        since_ms: i64,
    ) -> Result<Vec<CodeActivityEvent>> {
        let day_before = date::to_iso8601(since_ms.saturating_sub(MS_PER_DAY));
        let day_before = day_before.split('T').next().unwrap_or_default();
        let query = [
            ("after", day_before),
            ("sort", "desc"),
            ("per_page", FULL_PAGE),
        ];
        let mut events: Vec<CodeActivityEvent> = self
            .events(repository, &query)
            .await?
            .into_iter()
            .filter_map(|event| event.into_activity(repository.web_url.as_deref()))
            .filter(|event| event.date_ms >= since_ms)
            .collect();
        events.sort_by(|a, b| (b.date_ms, &b.id).cmp(&(a.date_ms, &a.id)));
        Ok(events)
    }

    async fn inbox(
        &self,
        filter: CodeInboxFilter,
        _viewer: Option<&CodeHostUser>,
        _repositories: &[CodeHostRepository],
    ) -> Result<Vec<CodeInboxItem>> {
        self.todos(filter).await
    }

    async fn mark_read(&self, item: &CodeInboxItem) -> Result<()> {
        let path = format!("/todos/{}/mark_as_done", segment(&item.id));
        self.write_account(Method::POST, &path).await
    }

    async fn mark_all_read(&self) -> Result<()> {
        self.write_account(Method::POST, "/todos/mark_as_done")
            .await
    }
}

impl GitLab {
    async fn events(
        &self,
        repository: &CodeHostRepository,
        query: &[(&str, &str)],
    ) -> Result<Vec<EventWire>> {
        let url = self.project_url(repository, "/events", query)?;
        let events: Vec<Value> = self.http.get_json(url).await?;
        Ok(lossy(events))
    }
}

// MARK: - Wire types

#[derive(Deserialize)]
struct EventWire {
    id: i64,
    /// "pushed to", "opened", "commented on"…
    action_name: Option<String>,
    target_type: Option<String>,
    target_iid: Option<i64>,
    target_title: Option<String>,
    author: Option<ActorWire>,
    author_username: Option<String>,
    created_at: Option<String>,
    push_data: Option<PushWire>,
    note: Option<EventNoteWire>,
}

#[derive(Deserialize)]
struct ActorWire {
    username: Option<String>,
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct PushWire {
    commit_count: Option<u32>,
    /// "pushed", "created" or "removed".
    action: Option<String>,
    /// "branch" or "tag".
    ref_type: Option<String>,
    #[serde(rename = "ref")]
    reference: Option<String>,
    commit_title: Option<String>,
    commit_from: Option<String>,
    commit_to: Option<String>,
}

#[derive(Deserialize)]
struct EventNoteWire {
    id: Option<i64>,
    body: Option<String>,
    noteable_type: Option<String>,
    noteable_iid: Option<i64>,
    system: Option<bool>,
}

/// What an event did, as far as the app shows it.
enum Happened<'a> {
    TagPushed {
        tag: &'a str,
    },
    BranchPushed {
        branch: &'a str,
        push: &'a PushWire,
    },
    /// Opened, merged, closed or approved.
    MergeRequest {
        number: i64,
        kind: CodeFeedEventKind,
    },
    /// Opened or closed.
    Issue {
        number: i64,
        kind: CodeFeedEventKind,
    },
    Commented {
        number: i64,
        note: &'a EventNoteWire,
        is_on_issue: bool,
    },
}

/// What a row shows besides who and when.
struct Row {
    kind: CodeFeedEventKind,
    subject: String,
    excerpt: Option<String>,
    target: CodeFeedTarget,
    /// Its page, under the project's.
    page: String,
}

impl EventWire {
    fn actor(&self) -> Option<String> {
        self.author
            .as_ref()
            .and_then(|author| author.username.clone())
            .or_else(|| self.author_username.clone())
    }

    fn happened(&self) -> Option<Happened<'_>> {
        let action = self.action_name.as_deref()?;
        if let Some(push) = self
            .push_data
            .as_ref()
            .filter(|_| action.starts_with("pushed"))
        {
            let name = push.reference.as_deref()?;
            return match (push.action.as_deref(), push.ref_type.as_deref()) {
                (Some("removed"), _) => None,
                (_, Some("tag")) => Some(Happened::TagPushed { tag: name }),
                _ => Some(Happened::BranchPushed { branch: name, push }),
            };
        }
        if action == "commented on" {
            let note = self
                .note
                .as_ref()
                .filter(|note| note.system != Some(true))?;
            return Some(Happened::Commented {
                number: note.noteable_iid?,
                is_on_issue: match note.noteable_type.as_deref() {
                    Some("MergeRequest") => false,
                    Some("Issue") => true,
                    _ => return None,
                },
                note,
            });
        }
        let number = self.target_iid?;
        match self.target_type.as_deref() {
            Some("MergeRequest") => {
                let kind = match action {
                    "opened" => CodeFeedEventKind::PullRequestOpened,
                    "accepted" => CodeFeedEventKind::PullRequestMerged,
                    "closed" => CodeFeedEventKind::PullRequestClosed,
                    "approved" => CodeFeedEventKind::PullRequestReview,
                    _ => return None,
                };
                Some(Happened::MergeRequest { number, kind })
            }
            Some("Issue") => {
                let kind = match action {
                    "opened" => CodeFeedEventKind::IssueOpened,
                    "closed" => CodeFeedEventKind::IssueClosed,
                    _ => return None,
                };
                Some(Happened::Issue { number, kind })
            }
            _ => None,
        }
    }

    fn row(&self, date_ms: i64) -> Option<Row> {
        Some(match self.happened()? {
            Happened::TagPushed { tag } => Row {
                kind: CodeFeedEventKind::TagCreated,
                subject: tag.to_string(),
                excerpt: None,
                target: CodeFeedTarget::Release {
                    tag: Some(tag.to_string()),
                    release_id: None,
                },
                page: format!("-/tags/{tag}"),
            },
            Happened::BranchPushed { branch, push } => {
                let is_new =
                    push.action.as_deref() == Some("created") && push.commit_from.is_none();
                Row {
                    kind: if is_new {
                        CodeFeedEventKind::BranchCreated
                    } else {
                        CodeFeedEventKind::Push
                    },
                    subject: branch.to_string(),
                    excerpt: push.commit_title.clone(),
                    target: CodeFeedTarget::Push {
                        reference: CodePushReference {
                            branch: branch.to_string(),
                            before_sha: push.commit_from.clone(),
                            head_sha: push.commit_to.clone(),
                            push_id: None,
                            actor: self.actor(),
                            date_ms: Some(date_ms),
                            commit_count: push.commit_count,
                        },
                    },
                    page: format!("-/commits/{branch}"),
                }
            }
            Happened::MergeRequest { number, kind } => Row {
                kind,
                subject: format!("!{number}"),
                excerpt: self.target_title.clone(),
                target: CodeFeedTarget::PullRequest {
                    number,
                    comment_id: None,
                    opens_review: false,
                },
                page: merge_request_page(number),
            },
            Happened::Issue { number, kind } => Row {
                kind,
                subject: format!("#{number}"),
                excerpt: self.target_title.clone(),
                target: CodeFeedTarget::Issue {
                    number,
                    comment_id: None,
                },
                page: format!("-/issues/{number}"),
            },
            Happened::Commented {
                number,
                note,
                is_on_issue,
            } => {
                let comment_id = note.id.map(|id| id.to_string());
                let excerpt = note.excerpt();
                if is_on_issue {
                    Row {
                        kind: CodeFeedEventKind::IssueComment,
                        subject: format!("#{number}"),
                        excerpt,
                        target: CodeFeedTarget::Issue { number, comment_id },
                        page: format!("-/issues/{number}"),
                    }
                } else {
                    Row {
                        kind: CodeFeedEventKind::PullRequestComment,
                        subject: format!("!{number}"),
                        excerpt,
                        target: CodeFeedTarget::PullRequest {
                            number,
                            comment_id,
                            opens_review: false,
                        },
                        page: merge_request_page(number),
                    }
                }
            }
        })
    }

    fn into_feed_event(self, repository: &CodeHostRepository) -> Option<CodeFeedEvent> {
        let date_ms = date::parse_ms(self.created_at.as_deref())?;
        let row = self.row(date_ms)?;
        let avatar = self
            .author
            .as_ref()
            .and_then(|author| author.avatar_url.as_deref());
        Some(CodeFeedEvent {
            // An event's id is the server's: the project keeps it apart from
            // another account's.
            id: format!("{}.{}", repository.external_id, self.id),
            kind: row.kind,
            category: row.kind.category(),
            actor: self.actor(),
            actor_avatar_url: web_url(avatar),
            repository_path: repository.full_path.clone(),
            subject: Some(row.subject),
            excerpt: row.excerpt,
            date_ms,
            target: row.target,
            web_url: page_url(repository.web_url.as_deref(), &row.page),
        })
    }

    /// `None` for what a sync does not show: issues, approvals, a branch that
    /// was deleted.
    fn into_activity(self, project_page: Option<&str>) -> Option<CodeActivityEvent> {
        let date_ms = date::parse_ms(self.created_at.as_deref())?;
        let title = self.target_title.clone();
        let (kind, reference, title, number, page, commit_count) = match self.happened()? {
            Happened::TagPushed { tag } => {
                let page = format!("-/tags/{tag}");
                (CodeActivityKind::Tag, Some(tag), None, None, page, None)
            }
            Happened::BranchPushed { branch, push } => (
                CodeActivityKind::Push,
                Some(branch),
                push.commit_title.clone(),
                None,
                format!("-/commits/{branch}"),
                push.commit_count,
            ),
            Happened::MergeRequest { number, kind } => {
                let kind = match kind {
                    CodeFeedEventKind::PullRequestOpened => CodeActivityKind::PullRequestOpened,
                    CodeFeedEventKind::PullRequestMerged => CodeActivityKind::Merge,
                    _ => return None,
                };
                let page = merge_request_page(number);
                (kind, None, title, Some(number), page, None)
            }
            Happened::Commented {
                number,
                is_on_issue: false,
                ..
            } => {
                let page = merge_request_page(number);
                (
                    CodeActivityKind::Comment,
                    None,
                    title,
                    Some(number),
                    page,
                    None,
                )
            }
            Happened::Commented { .. } | Happened::Issue { .. } => return None,
        };
        Some(CodeActivityEvent {
            id: self.id.to_string(),
            kind,
            actor: self.actor(),
            reference: reference.map(str::to_string),
            title,
            number,
            date_ms,
            web_url: page_url(project_page, &page),
            commit_count,
        })
    }
}

impl EventNoteWire {
    /// The start of the comment, on one line.
    fn excerpt(&self) -> Option<String> {
        let words: Vec<&str> = self.body.as_deref()?.split_whitespace().collect();
        Some(excerpt(Some(&words.join(" ")), MAX_EXCERPT_CHARS)).filter(|text| !text.is_empty())
    }
}

fn merge_request_page(number: i64) -> String {
    format!("-/merge_requests/{number}")
}

#[cfg(test)]
#[path = "feed_tests.rs"]
mod tests;
