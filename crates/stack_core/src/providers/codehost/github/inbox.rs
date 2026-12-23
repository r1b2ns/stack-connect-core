//! Notifications. Only a classic token with `notifications` reads them: GitHub
//! answers 403 to a fine-grained one.

use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{lossy, page_url, GitHub};
use crate::providers::codehost::date;
use crate::providers::codehost::error::Result;
use crate::providers::codehost::http::{segment, Refusals};
use crate::providers::codehost::model::feed::{
    CodeFeedTarget, CodeInboxFilter, CodeInboxItem, CodeInboxReason, CodeInboxSubjectKind,
};
use crate::providers::codehost::model::web_url;

const NOTIFICATIONS_PER_PAGE: &str = "50";

impl GitHub {
    pub(super) async fn notifications(
        &self,
        filter: CodeInboxFilter,
    ) -> Result<Vec<CodeInboxItem>> {
        let mut query = vec![("per_page", NOTIFICATIONS_PER_PAGE)];
        match filter {
            CodeInboxFilter::Unread => query.push(("all", "false")),
            CodeInboxFilter::Participating => {
                query.extend([("all", "true"), ("participating", "true")]);
            }
            CodeInboxFilter::All => query.push(("all", "true")),
        }
        let threads: Vec<Value> = self
            .http
            .get_polled(self.http.url("/notifications", &query)?)
            .await?;
        let web = self.web_base();
        Ok(lossy::<ThreadWire>(threads)
            .into_iter()
            .filter_map(|thread| thread.into_item(&web))
            .collect())
    }

    /// A write on one notification. What was polled is forgotten: the next
    /// read must show it.
    pub(super) async fn write_thread(
        &self,
        method: Method,
        id: &str,
        action: &str,
        body: Option<&Value>,
    ) -> Result<()> {
        let path = format!("/notifications/threads/{}{action}", segment(id));
        let url = self.http.url(&path, &[])?;
        self.http
            .write(method, url, body, Refusals::default())
            .await?;
        self.http.forget_polled();
        Ok(())
    }

    pub(super) async fn mark_notifications_read(&self) -> Result<()> {
        let body = json!({
            "last_read_at": date::to_iso8601(self.http.now_ms()),
            "read": true,
        });
        let url = self.http.url("/notifications", &[])?;
        self.http
            .write(Method::PUT, url, Some(&body), Refusals::default())
            .await?;
        self.http.forget_polled();
        Ok(())
    }
}

fn reason(raw: Option<&str>) -> CodeInboxReason {
    match raw {
        Some("review_requested") => CodeInboxReason::ReviewRequested,
        Some("ci_activity") => CodeInboxReason::CiFailed,
        Some("mention" | "team_mention") => CodeInboxReason::Mention,
        Some("author") => CodeInboxReason::Author,
        Some("subscribed") => CodeInboxReason::Watching,
        Some("assign") => CodeInboxReason::Assigned,
        Some("comment") => CodeInboxReason::Comment,
        Some("state_change") => CodeInboxReason::StateChange,
        Some("approval_requested") => CodeInboxReason::ApprovalRequired,
        _ => CodeInboxReason::Other,
    }
}

/// The last segment of an API address: a number, a sha or an id.
fn last_segment(url: Option<&str>) -> Option<String> {
    Url::parse(url?)
        .ok()?
        .path_segments()?
        .next_back()
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
}

// MARK: - Wire types

#[derive(Deserialize)]
struct ThreadWire {
    id: String,
    unread: Option<bool>,
    reason: Option<String>,
    updated_at: Option<String>,
    subject: Option<SubjectWire>,
    repository: Option<ThreadRepositoryWire>,
}

#[derive(Deserialize)]
struct SubjectWire {
    title: Option<String>,
    url: Option<String>,
    latest_comment_url: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct ThreadRepositoryWire {
    full_name: Option<String>,
    html_url: Option<String>,
}

impl ThreadWire {
    fn into_item(self, web_base: &str) -> Option<CodeInboxItem> {
        let repository = self.repository?;
        let repository_path = repository.full_name?;
        let subject = self.subject?;
        let mut reason = reason(self.reason.as_deref());
        let repository_url = web_url(repository.html_url.as_deref())
            .unwrap_or_else(|| format!("{web_base}/{repository_path}"));
        let page = |path: &str| page_url(Some(&repository_url), path);

        let last = last_segment(subject.url.as_deref());
        let number = || last.as_deref()?.parse::<i64>().ok();
        let comment_id = || {
            matches!(reason, CodeInboxReason::Mention | CodeInboxReason::Comment)
                .then(|| last_segment(subject.latest_comment_url.as_deref()))
                .flatten()
        };
        let (subject_kind, target, web) = match subject.kind.as_deref() {
            Some("PullRequest") => {
                let number = number()?;
                (
                    CodeInboxSubjectKind::PullRequest,
                    CodeFeedTarget::PullRequest {
                        number,
                        comment_id: comment_id(),
                        opens_review: reason == CodeInboxReason::ReviewRequested,
                    },
                    page(&format!("pull/{number}")),
                )
            }
            Some("Issue") => {
                let number = number()?;
                (
                    CodeInboxSubjectKind::Issue,
                    CodeFeedTarget::Issue {
                        number,
                        comment_id: comment_id(),
                    },
                    page(&format!("issues/{number}")),
                )
            }
            Some("Release") => (
                CodeInboxSubjectKind::Release,
                CodeFeedTarget::Release {
                    tag: None,
                    release_id: last,
                },
                page("releases"),
            ),
            Some("CheckSuite" | "WorkflowRun") => (
                CodeInboxSubjectKind::Run,
                CodeFeedTarget::Run {
                    run_id: None,
                    job_id: None,
                },
                page("actions"),
            ),
            Some("Commit") => {
                let sha = last?;
                let web = page(&format!("commit/{sha}"));
                (
                    CodeInboxSubjectKind::Commit,
                    CodeFeedTarget::Commit { sha },
                    web,
                )
            }
            Some("Discussion") => {
                let url = page("discussions")?;
                (
                    CodeInboxSubjectKind::Discussion,
                    CodeFeedTarget::Web { url: url.clone() },
                    Some(url),
                )
            }
            _ => (
                CodeInboxSubjectKind::Other,
                CodeFeedTarget::Repository {
                    path: repository_path.clone(),
                },
                Some(repository_url),
            ),
        };
        let title = subject.title.unwrap_or_default();
        // GitHub gives CI that passed the same reason: only the title of a
        // failure says so ("CI workflow run failed").
        if reason == CodeInboxReason::CiFailed && !title.to_lowercase().contains("fail") {
            reason = CodeInboxReason::Watching;
        }
        Some(CodeInboxItem {
            id: self.id,
            repository_path,
            title,
            reason,
            is_participating: reason.is_participating(),
            subject_kind,
            is_unread: self.unread.unwrap_or(false),
            updated_at_ms: date::parse_ms(self.updated_at.as_deref()),
            target,
            web_url: web,
            can_mark_read: true,
        })
    }
}

#[cfg(test)]
#[path = "inbox_tests.rs"]
mod tests;
