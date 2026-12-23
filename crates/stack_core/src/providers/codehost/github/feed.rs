//! The events the user received, and those of one repository.

use reqwest::Method;
use serde::de::IgnoredAny;
use serde::Deserialize;
use serde_json::Value;

use super::history::is_zero;
use super::pull_requests::excerpt;
use super::{login, lossy, page_url, Account, GitHub, FULL_PAGE};
use crate::providers::codehost::areas::feed::FeedApi;
use crate::providers::codehost::date;
use crate::providers::codehost::error::Result;
use crate::providers::codehost::http::segment;
use crate::providers::codehost::model::feed::{
    CodeActivityEvent, CodeActivityKind, CodeFeedEvent, CodeFeedEventKind, CodeFeedTarget,
    CodeInboxFilter, CodeInboxItem,
};
use crate::providers::codehost::model::history::CodePushReference;
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{count, first_line, web_url, CodeHostUser};

/// The start of a comment a row shows.
const MAX_EXCERPT_CHARS: usize = 200;

#[async_trait::async_trait]
impl FeedApi for GitHub {
    async fn activity(
        &self,
        viewer: &CodeHostUser,
        _repositories: &[CodeHostRepository],
    ) -> Result<Vec<CodeFeedEvent>> {
        let path = format!("/users/{}/received_events", segment(&viewer.login));
        let url = self.http.url(&path, &[("per_page", FULL_PAGE)])?;
        let events: Vec<Value> = self.http.get_polled(url).await?;
        let web = self.web_base();
        Ok(lossy::<EventWire>(events)
            .into_iter()
            .filter_map(|event| event.into_feed_event(&web))
            .collect())
    }

    async fn repository_activity(
        &self,
        repository: &CodeHostRepository,
        since_ms: i64,
    ) -> Result<Vec<CodeActivityEvent>> {
        let url = self.repository_url(repository, "/events", &[("per_page", FULL_PAGE)])?;
        let events: Vec<Value> = self.http.get_json(url).await?;
        let mut events: Vec<CodeActivityEvent> = lossy::<EventWire>(events)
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
        self.notifications(filter).await
    }

    async fn mark_read(&self, item: &CodeInboxItem) -> Result<()> {
        self.write_thread(Method::PATCH, &item.id, "", None).await
    }

    async fn mark_all_read(&self) -> Result<()> {
        self.mark_notifications_read().await
    }

    async fn mute(&self, item: &CodeInboxItem) -> Result<()> {
        let body = serde_json::json!({ "ignored": true });
        self.write_thread(Method::PUT, &item.id, "/subscription", Some(&body))
            .await
    }
}

// MARK: - Wire types

/// An event. GitHub trims payloads now and then: every field is optional.
#[derive(Deserialize)]
struct EventWire {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    actor: Option<ActorWire>,
    repo: Option<RepoWire>,
    #[serde(default)]
    payload: PayloadWire,
    created_at: Option<String>,
}

#[derive(Deserialize)]
struct ActorWire {
    login: Option<String>,
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct RepoWire {
    name: Option<String>,
}

#[derive(Default, Deserialize)]
struct PayloadWire {
    action: Option<String>,
    #[serde(rename = "ref")]
    reference: Option<String>,
    ref_type: Option<String>,
    head: Option<String>,
    before: Option<String>,
    size: Option<u32>,
    push_id: Option<i64>,
    number: Option<i64>,
    commits: Option<Vec<PushedCommitWire>>,
    pull_request: Option<EventPullWire>,
    issue: Option<EventIssueWire>,
    comment: Option<EventCommentWire>,
    release: Option<EventReleaseWire>,
    forkee: Option<ForkWire>,
}

#[derive(Deserialize)]
struct PushedCommitWire {
    message: Option<String>,
}

#[derive(Deserialize)]
struct EventPullWire {
    number: Option<i64>,
    title: Option<String>,
    html_url: Option<String>,
    merged: Option<bool>,
    merged_at: Option<String>,
    base: Option<EventRefWire>,
}

#[derive(Deserialize)]
struct EventRefWire {
    #[serde(rename = "ref")]
    name: Option<String>,
}

#[derive(Deserialize)]
struct EventIssueWire {
    number: Option<i64>,
    title: Option<String>,
    html_url: Option<String>,
    /// There when the issue is a pull request.
    pull_request: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct EventCommentWire {
    id: Option<i64>,
    body: Option<String>,
    html_url: Option<String>,
}

#[derive(Deserialize)]
struct EventReleaseWire {
    tag_name: Option<String>,
    name: Option<String>,
    html_url: Option<String>,
}

#[derive(Deserialize)]
struct ForkWire {
    full_name: Option<String>,
    html_url: Option<String>,
}

/// What a pull request event says happened.
enum PullChange {
    Opened,
    Merged,
    Closed,
}

impl PayloadWire {
    /// The branch of a push; `None` for a tag.
    fn pushed_branch(&self) -> Option<&str> {
        self.reference.as_deref()?.strip_prefix("refs/heads/")
    }

    fn pull_number(&self) -> Option<i64> {
        self.number.or_else(|| self.pull_request.as_ref()?.number)
    }

    fn pull_title(&self) -> Option<String> {
        self.pull_request.as_ref()?.title.clone()
    }

    fn pull_page(&self) -> Option<String> {
        web_url(self.pull_request.as_ref()?.html_url.as_deref())
    }

    fn pull_change(&self) -> Option<PullChange> {
        let is_merged = self
            .pull_request
            .as_ref()
            .is_some_and(|pull| pull.merged == Some(true) || pull.merged_at.is_some());
        match self.action.as_deref()? {
            "opened" | "reopened" => Some(PullChange::Opened),
            "merged" => Some(PullChange::Merged),
            "closed" if is_merged => Some(PullChange::Merged),
            "closed" => Some(PullChange::Closed),
            _ => None,
        }
    }

    fn comment_page(&self) -> Option<String> {
        web_url(self.comment.as_ref()?.html_url.as_deref())
    }

    fn comment_id(&self) -> Option<String> {
        self.comment.as_ref()?.id.map(|id| id.to_string())
    }

    /// The start of the comment, in one line.
    fn comment_excerpt(&self) -> Option<String> {
        let body = self.comment.as_ref()?.body.as_deref()?.replace('\n', " ");
        Some(excerpt(Some(&body), MAX_EXCERPT_CHARS)).filter(|text| !text.is_empty())
    }
}

/// The part of a feed row that depends on the kind of event.
struct Row {
    kind: CodeFeedEventKind,
    subject: Option<String>,
    excerpt: Option<String>,
    target: CodeFeedTarget,
    web_url: Option<String>,
}

impl EventWire {
    /// `None` for what the feed does not show (wiki, members…).
    fn into_feed_event(self, web_base: &str) -> Option<CodeFeedEvent> {
        let date_ms = date::parse_ms(self.created_at.as_deref())?;
        let repository_path = self.repo.as_ref()?.name.clone()?;
        let row = self.row(&repository_path, web_base, date_ms)?;
        let (actor, avatar_url) = self
            .actor
            .map_or((None, None), |actor| (actor.login, actor.avatar_url));
        Some(CodeFeedEvent {
            id: self.id,
            kind: row.kind,
            category: row.kind.category(),
            actor,
            actor_avatar_url: web_url(avatar_url.as_deref()),
            repository_path,
            subject: row.subject,
            excerpt: row.excerpt,
            date_ms,
            target: row.target,
            web_url: row.web_url,
        })
    }

    fn row(&self, repository_path: &str, web_base: &str, date_ms: i64) -> Option<Row> {
        let payload = &self.payload;
        let repository_url = format!("{web_base}/{repository_path}");
        let page = |path: &str| page_url(Some(&repository_url), path);
        let repository = || CodeFeedTarget::Repository {
            path: repository_path.to_string(),
        };
        let pull_target = |number, comment_id| CodeFeedTarget::PullRequest {
            number,
            comment_id,
            opens_review: false,
        };
        let numbered = |number: i64| Some(format!("#{number}"));
        Some(match self.kind.as_str() {
            "PushEvent" => {
                let branch = payload.pushed_branch()?;
                let last_message = payload
                    .commits
                    .as_ref()
                    .and_then(|commits| commits.last()?.message.as_deref());
                Row {
                    kind: CodeFeedEventKind::Push,
                    subject: Some(branch.to_string()),
                    excerpt: last_message.map(first_line),
                    target: CodeFeedTarget::Push {
                        reference: CodePushReference {
                            branch: branch.to_string(),
                            before_sha: payload.before.clone(),
                            head_sha: payload.head.clone(),
                            push_id: payload.push_id.map(|id| id.to_string()),
                            actor: self.actor.as_ref().and_then(|actor| actor.login.clone()),
                            date_ms: Some(date_ms),
                            commit_count: payload.size.or_else(|| {
                                payload.commits.as_ref().map(|commits| count(commits.len()))
                            }),
                        },
                    },
                    web_url: page(&format!("commits/{branch}")),
                }
            }
            "CreateEvent" => {
                let name = payload.reference.clone()?;
                match payload.ref_type.as_deref()? {
                    "branch" => Row {
                        kind: CodeFeedEventKind::BranchCreated,
                        web_url: page(&format!("tree/{name}")),
                        subject: Some(name),
                        excerpt: None,
                        target: repository(),
                    },
                    "tag" => Row {
                        kind: CodeFeedEventKind::TagCreated,
                        web_url: page(&format!("releases/tag/{name}")),
                        subject: Some(name.clone()),
                        excerpt: None,
                        target: CodeFeedTarget::Release {
                            tag: Some(name),
                            release_id: None,
                        },
                    },
                    _ => return None,
                }
            }
            "PullRequestEvent" => {
                let number = payload.pull_number()?;
                Row {
                    kind: match payload.pull_change()? {
                        PullChange::Opened => CodeFeedEventKind::PullRequestOpened,
                        PullChange::Merged => CodeFeedEventKind::PullRequestMerged,
                        PullChange::Closed => CodeFeedEventKind::PullRequestClosed,
                    },
                    subject: numbered(number),
                    excerpt: payload.pull_title(),
                    target: pull_target(number, None),
                    web_url: payload
                        .pull_page()
                        .or_else(|| page(&format!("pull/{number}"))),
                }
            }
            "PullRequestReviewEvent" => {
                let number = payload.pull_request.as_ref()?.number?;
                Row {
                    kind: CodeFeedEventKind::PullRequestReview,
                    subject: numbered(number),
                    excerpt: payload.pull_title(),
                    target: pull_target(number, None),
                    web_url: payload.pull_page(),
                }
            }
            "PullRequestReviewCommentEvent" => {
                let number = payload.pull_request.as_ref()?.number?;
                Row {
                    kind: CodeFeedEventKind::PullRequestComment,
                    subject: numbered(number),
                    excerpt: payload.comment_excerpt(),
                    target: pull_target(number, payload.comment_id()),
                    web_url: payload.comment_page(),
                }
            }
            "IssueCommentEvent" => {
                let issue = payload.issue.as_ref()?;
                let number = issue.number?;
                let comment_id = payload.comment_id();
                let (kind, target) = if issue.pull_request.is_some() {
                    (
                        CodeFeedEventKind::PullRequestComment,
                        pull_target(number, comment_id),
                    )
                } else {
                    (
                        CodeFeedEventKind::IssueComment,
                        CodeFeedTarget::Issue { number, comment_id },
                    )
                };
                Row {
                    kind,
                    subject: numbered(number),
                    excerpt: payload.comment_excerpt(),
                    target,
                    web_url: payload.comment_page(),
                }
            }
            "IssuesEvent" => {
                let issue = payload.issue.as_ref()?;
                let number = issue.number?;
                Row {
                    kind: match payload.action.as_deref()? {
                        "opened" | "reopened" => CodeFeedEventKind::IssueOpened,
                        "closed" => CodeFeedEventKind::IssueClosed,
                        _ => return None,
                    },
                    subject: numbered(number),
                    excerpt: issue.title.clone(),
                    target: CodeFeedTarget::Issue {
                        number,
                        comment_id: None,
                    },
                    web_url: web_url(issue.html_url.as_deref()),
                }
            }
            "ReleaseEvent" if payload.action.as_deref() == Some("published") => {
                let release = payload.release.as_ref()?;
                let tag = release.tag_name.clone()?;
                Row {
                    kind: CodeFeedEventKind::ReleasePublished,
                    subject: Some(tag.clone()),
                    excerpt: release.name.clone().filter(|name| !name.is_empty()),
                    target: CodeFeedTarget::Release {
                        tag: Some(tag),
                        release_id: None,
                    },
                    web_url: web_url(release.html_url.as_deref()),
                }
            }
            "WatchEvent" => Row {
                kind: CodeFeedEventKind::Star,
                subject: None,
                excerpt: None,
                target: repository(),
                web_url: web_url(Some(&repository_url)),
            },
            "ForkEvent" => {
                let fork = payload.forkee.as_ref()?;
                let path = fork.full_name.clone()?;
                Row {
                    kind: CodeFeedEventKind::Fork,
                    subject: Some(path.clone()),
                    excerpt: None,
                    target: CodeFeedTarget::Repository { path },
                    web_url: web_url(fork.html_url.as_deref()),
                }
            }
            _ => return None,
        })
    }

    /// `None` for what a repository's activity does not show (stars, forks,
    /// branches…).
    fn into_activity(self, repository_url: Option<&str>) -> Option<CodeActivityEvent> {
        let date_ms = date::parse_ms(self.created_at.as_deref())?;
        let payload = &self.payload;
        let page = |path: &str| page_url(repository_url, path);
        let pull_page = |number: Option<i64>| {
            payload
                .pull_page()
                .or_else(|| page(&format!("pull/{}", number?)))
        };
        let mut event = CodeActivityEvent {
            id: self.id,
            kind: CodeActivityKind::Push,
            actor: self
                .actor
                .and_then(|actor| login(Some(Account { login: actor.login }))),
            reference: None,
            title: None,
            number: None,
            date_ms,
            web_url: None,
            commit_count: None,
        };
        match self.kind.as_str() {
            "PushEvent" => {
                let branch = payload.pushed_branch()?;
                let before = payload.before.as_deref().filter(|sha| !is_zero(sha));
                event.web_url = match (before, &payload.head) {
                    (Some(before), Some(head)) => page(&format!("compare/{before}...{head}")),
                    _ => page(&format!("commits/{branch}")),
                };
                event.reference = Some(branch.to_string());
                event.commit_count = payload.size;
            }
            "PullRequestEvent" => {
                let number = payload.pull_number();
                event.kind = match payload.pull_change()? {
                    PullChange::Opened => CodeActivityKind::PullRequestOpened,
                    PullChange::Merged => CodeActivityKind::Merge,
                    PullChange::Closed => return None,
                };
                event.reference = payload
                    .pull_request
                    .as_ref()
                    .and_then(|pull| pull.base.as_ref()?.name.clone());
                event.title = payload.pull_title();
                event.web_url = pull_page(number);
                event.number = number;
            }
            "CreateEvent" if payload.ref_type.as_deref() == Some("tag") => {
                let tag = payload.reference.clone()?;
                event.kind = CodeActivityKind::Tag;
                event.web_url = page(&format!("releases/tag/{tag}"));
                event.reference = Some(tag);
            }
            "ReleaseEvent" if payload.action.as_deref() == Some("published") => {
                let release = payload.release.as_ref()?;
                event.kind = CodeActivityKind::Release;
                event.reference.clone_from(&release.tag_name);
                event.title = release.name.clone().filter(|name| !name.is_empty());
                event.web_url = web_url(release.html_url.as_deref());
            }
            "IssueCommentEvent" => {
                let issue = payload.issue.as_ref()?;
                issue.pull_request.as_ref()?;
                let number = issue.number?;
                event.kind = CodeActivityKind::Comment;
                event.title.clone_from(&issue.title);
                event.web_url = payload.comment_page().or_else(|| pull_page(Some(number)));
                event.number = Some(number);
            }
            "PullRequestReviewCommentEvent" => {
                let number = payload.pull_number();
                event.kind = CodeActivityKind::Comment;
                event.title = payload.pull_title();
                event.web_url = payload.comment_page().or_else(|| pull_page(number));
                event.number = number;
            }
            _ => return None,
        }
        Some(event)
    }
}

#[cfg(test)]
#[path = "feed_tests.rs"]
mod tests;
