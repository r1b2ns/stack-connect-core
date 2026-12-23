//! What waits for the viewer, which stands for the inbox: reviews they were
//! asked for, their own pull requests, their work items and their builds that
//! failed. It has no read state: an item leaves once it is dealt with.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;

use super::builds::BuildWire;
use super::pull_requests::PullRequestWire;
use super::work_items::work_item_page;
use super::{is_same_id, page_url, project_page, project_path, web_link, AzureDevOps};
use crate::logging::{self, target};
use crate::providers::codehost::concurrency::join_all;
use crate::providers::codehost::date;
use crate::providers::codehost::error::Result;
use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::model::feed::{
    CodeFeedTarget, CodeInboxFilter, CodeInboxItem, CodeInboxReason, CodeInboxSubjectKind,
};
use crate::providers::codehost::model::issues::CodeIssueFilter;
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::CodeHostUser;

/// The projects looked at, each with up to five calls.
const PROJECTS: usize = 10;
const PULL_REQUESTS: &str = "50";
const WORK_ITEMS: usize = 50;
const FAILED_BUILDS: &str = "20";
/// A build that failed before this no longer waits.
const FAILED_BUILD_WINDOW_MS: i64 = 7 * 24 * 3_600 * 1_000;

type Lookup<'a> = Pin<Box<dyn Future<Output = Result<Vec<CodeInboxItem>>> + Send + 'a>>;

impl AzureDevOps {
    /// What waits in the projects of the first `repositories`, the newest
    /// first. Best effort: it only fails when nothing could be read.
    pub(super) async fn pending(
        &self,
        filter: CodeInboxFilter,
        viewer: Option<&CodeHostUser>,
        repositories: &[CodeHostRepository],
    ) -> Result<Vec<CodeInboxItem>> {
        let mut seen = HashSet::new();
        let projects: Vec<&CodeHostRepository> = repositories
            .iter()
            .filter(|repository| repository.host == CodeHostKind::AzureDevOps)
            .filter(|repository| seen.insert(project_path(repository).to_lowercase()))
            .take(PROJECTS)
            .collect();
        if projects.is_empty() {
            return Ok(Vec::new());
        }
        let viewer_id = self.viewer_id(viewer).await;

        let mut lookups: Vec<Lookup<'_>> = Vec::new();
        for project in projects {
            if let Some(viewer) = viewer_id.as_deref() {
                lookups.push(Box::pin(self.awaited_reviews(project, viewer)));
                lookups.push(Box::pin(self.own_pull_requests(project, viewer)));
                lookups.push(Box::pin(self.failed_builds(project, viewer)));
            }
            lookups.push(Box::pin(self.assigned_work_items(project)));
        }
        let mut items = Vec::new();
        let mut failure = None;
        let mut has_answer = false;
        for answer in join_all(lookups).await {
            match answer {
                Ok(found) => {
                    has_answer = true;
                    items.extend(found);
                }
                Err(error) => {
                    logging::debug(target::CODE_HOST, || {
                        format!("azureDevOps: a part of what is pending was not read: {error}")
                    });
                    failure.get_or_insert(error);
                }
            }
        }
        if let Some(failure) = failure.filter(|_| !has_answer) {
            return Err(failure);
        }
        // Everything is unread.
        if filter == CodeInboxFilter::Participating {
            items.retain(|item: &CodeInboxItem| item.is_participating);
        }
        items.sort_by_key(|item| std::cmp::Reverse(item.updated_at_ms));
        Ok(items)
    }

    async fn active_pull_requests(
        &self,
        project: &CodeHostRepository,
        role: &str,
        viewer: &str,
    ) -> Result<Vec<PullRequestWire>> {
        let query = [
            (role, viewer),
            ("searchCriteria.status", "active"),
            ("$top", PULL_REQUESTS),
        ];
        self.get_list(self.project_url(project, "/git/pullrequests", &query)?)
            .await
    }

    async fn awaited_reviews(
        &self,
        project: &CodeHostRepository,
        viewer: &str,
    ) -> Result<Vec<CodeInboxItem>> {
        let pulls = self
            .active_pull_requests(project, "searchCriteria.reviewerId", viewer)
            .await?;
        Ok(pulls
            .into_iter()
            .filter(|pull| {
                pull.is_draft != Some(true)
                    && pull.reviewers().any(|reviewer| {
                        is_same_id(reviewer.identity.id.as_deref(), Some(viewer))
                            && reviewer.vote.unwrap_or(0) == 0
                    })
            })
            .map(|pull| pull_item(pull, CodeInboxReason::ReviewRequested, project))
            .collect())
    }

    async fn own_pull_requests(
        &self,
        project: &CodeHostRepository,
        viewer: &str,
    ) -> Result<Vec<CodeInboxItem>> {
        let pulls = self
            .active_pull_requests(project, "searchCriteria.creatorId", viewer)
            .await?;
        Ok(pulls
            .into_iter()
            .map(|pull| pull_item(pull, CodeInboxReason::Author, project))
            .collect())
    }

    async fn assigned_work_items(
        &self,
        project: &CodeHostRepository,
    ) -> Result<Vec<CodeInboxItem>> {
        let mut numbers = self
            .work_item_numbers(project, CodeIssueFilter::AssignedToMe)
            .await?;
        numbers.truncate(WORK_ITEMS);
        let items = self.work_items(project, &numbers).await?;
        Ok(items
            .into_iter()
            .map(|item| CodeInboxItem {
                title: item.fields.title.unwrap_or_default(),
                updated_at_ms: date::parse_ms(item.fields.changed_date.as_deref()),
                web_url: work_item_page(project, item.id),
                ..waiting(
                    format!("workitem.{}", item.id),
                    project_path(project),
                    CodeInboxReason::Assigned,
                    CodeFeedTarget::Issue {
                        number: item.id,
                        comment_id: None,
                    },
                )
            })
            .collect())
    }

    async fn failed_builds(
        &self,
        project: &CodeHostRepository,
        viewer: &str,
    ) -> Result<Vec<CodeInboxItem>> {
        let since = self.http.now_ms().saturating_sub(FAILED_BUILD_WINDOW_MS);
        let query = [
            ("requestedFor", viewer),
            ("resultFilter", "failed"),
            ("minTime", &*date::to_iso8601(since)),
            ("queryOrder", "finishTimeDescending"),
            ("$top", FAILED_BUILDS),
        ];
        let url = self.project_url(project, "/build/builds", &query)?;
        let builds: Vec<BuildWire> = self.get_list(url).await?;
        Ok(builds
            .into_iter()
            .map(|build| build_item(build, project))
            .collect())
    }
}

/// An item that waits; what differs by subject is filled in by the caller.
fn waiting(
    id: String,
    repository_path: String,
    reason: CodeInboxReason,
    target: CodeFeedTarget,
) -> CodeInboxItem {
    CodeInboxItem {
        id,
        repository_path,
        title: String::new(),
        reason,
        is_participating: reason.is_participating(),
        subject_kind: match target {
            CodeFeedTarget::PullRequest { .. } => CodeInboxSubjectKind::PullRequest,
            CodeFeedTarget::Issue { .. } => CodeInboxSubjectKind::Issue,
            CodeFeedTarget::Run { .. } => CodeInboxSubjectKind::Run,
            _ => CodeInboxSubjectKind::Other,
        },
        is_unread: true,
        updated_at_ms: None,
        target,
        web_url: None,
        can_mark_read: false,
    }
}

/// A pull request of any repository of the project.
fn pull_item(
    pull: PullRequestWire,
    reason: CodeInboxReason,
    project: &CodeHostRepository,
) -> CodeInboxItem {
    let number = pull.pull_request_id;
    let name = pull.repository.and_then(|repository| repository.name);
    let is_review = reason == CodeInboxReason::ReviewRequested;
    let id = if is_review {
        format!("pr.{number}.reviewRequested")
    } else {
        format!("pr.{number}.author")
    };
    let page = match &name {
        Some(name) => page_url(
            project_page(project).as_deref(),
            &format!("_git/{name}/pullrequest/{number}"),
        ),
        None => super::pull_requests::pull_page(project.web_url.as_deref(), number),
    };
    CodeInboxItem {
        title: pull.title,
        updated_at_ms: date::parse_ms(pull.creation_date.as_deref()),
        web_url: page,
        ..waiting(
            id,
            match name {
                Some(name) => format!("{}/{name}", project_path(project)),
                None => project.full_path.clone(),
            },
            reason,
            CodeFeedTarget::PullRequest {
                number,
                comment_id: None,
                opens_review: is_review,
            },
        )
    }
}

fn build_item(build: BuildWire, project: &CodeHostRepository) -> CodeInboxItem {
    let title: Vec<String> = [
        build.definition.and_then(|definition| definition.name),
        build.build_number.map(|number| format!("#{number}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let path = project_path(project);
    CodeInboxItem {
        title: title.join(" "),
        updated_at_ms: date::parse_ms(build.finish_time.as_deref()),
        web_url: web_link(build.links),
        ..waiting(
            format!("build.{}", build.id),
            match build.repository.and_then(|repository| repository.name) {
                Some(name) => format!("{path}/{name}"),
                None => path,
            },
            CodeInboxReason::CiFailed,
            CodeFeedTarget::Run {
                run_id: Some(build.id.to_string()),
                job_id: None,
            },
        )
    }
}

#[cfg(test)]
#[path = "inbox_tests.rs"]
mod tests;
