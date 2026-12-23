//! What happened in a repository. There is no activity feed across them.

use super::history::PushWire;
use super::pull_requests::{pull_page, PullRequestWire};
use super::{is_zero, name_of, short_branch, version_page, AzureDevOps};
use crate::providers::codehost::areas::feed::FeedApi;
use crate::providers::codehost::date;
use crate::providers::codehost::error::Result;
use crate::providers::codehost::model::feed::{
    CodeActivityEvent, CodeActivityKind, CodeInboxFilter, CodeInboxItem,
};
use crate::providers::codehost::model::history::{CodeRef, CodeRefKind};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::CodeHostUser;

const PUSHES: &str = "100";
const COMPLETED_PULL_REQUESTS: &str = "50";

#[async_trait::async_trait]
impl FeedApi for AzureDevOps {
    /// The branches and tags pushed, and the pull requests completed. A push
    /// does not say how many commits it has.
    async fn repository_activity(
        &self,
        repository: &CodeHostRepository,
        since_ms: i64,
    ) -> Result<Vec<CodeActivityEvent>> {
        let since = date::to_iso8601(since_ms);
        let pushes_url = self.repository_url(
            repository,
            "/pushes",
            &[
                ("searchCriteria.fromDate", &since),
                ("searchCriteria.includeRefUpdates", "true"),
                ("$top", PUSHES),
            ],
        )?;
        let completed_url = self.repository_url(
            repository,
            "/pullrequests",
            &[
                ("searchCriteria.status", "completed"),
                ("searchCriteria.queryTimeRangeType", "closed"),
                ("searchCriteria.minTime", &since),
                ("$top", COMPLETED_PULL_REQUESTS),
            ],
        )?;
        let (pushes, completed) = tokio::join!(
            self.get_list::<PushWire>(pushes_url),
            self.get_list::<PullRequestWire>(completed_url),
        );
        let mut events: Vec<CodeActivityEvent> = pushes?
            .iter()
            .flat_map(|push| push_events(push, repository))
            .chain(
                completed?
                    .into_iter()
                    .filter_map(|pull| merge_event(pull, repository)),
            )
            .filter(|event| event.date_ms >= since_ms)
            .collect();
        events.sort_by(|a, b| (b.date_ms, &b.id).cmp(&(a.date_ms, &a.id)));
        Ok(events)
    }

    /// Azure DevOps has none: what waits for the viewer, see
    /// [`AzureDevOps::pending`].
    async fn inbox(
        &self,
        filter: CodeInboxFilter,
        viewer: Option<&CodeHostUser>,
        repositories: &[CodeHostRepository],
    ) -> Result<Vec<CodeInboxItem>> {
        self.pending(filter, viewer, repositories).await
    }
}

/// Each branch and tag of `push`, those it deleted left out.
fn push_events(push: &PushWire, repository: &CodeHostRepository) -> Vec<CodeActivityEvent> {
    let (Some(id), Some(date_ms)) = (push.push_id, date::parse_ms(push.date.as_deref())) else {
        return Vec::new();
    };
    push.ref_updates
        .iter()
        .flatten()
        .filter(|update| !is_zero(update.new_object_id.as_deref().unwrap_or_default()))
        .filter_map(|update| {
            let (name, kind, event) = match (update.branch(), update.tag()) {
                (Some(branch), _) => (branch, CodeRefKind::Branch, CodeActivityKind::Push),
                (None, Some(tag)) => (tag, CodeRefKind::Tag, CodeActivityKind::Tag),
                (None, None) => return None,
            };
            let reference = CodeRef {
                name: name.to_string(),
                kind,
            };
            Some(CodeActivityEvent {
                id: format!("push.{id}.{}", update.name.as_deref()?),
                kind: event,
                actor: name_of(push.pushed_by.clone()),
                web_url: version_page(repository, &reference),
                reference: Some(reference.name),
                title: None,
                number: None,
                date_ms,
                commit_count: None,
            })
        })
        .collect()
}

fn merge_event(
    pull: PullRequestWire,
    repository: &CodeHostRepository,
) -> Option<CodeActivityEvent> {
    let number = pull.pull_request_id;
    if pull
        .status
        .as_deref()
        .is_some_and(|status| status != "completed")
    {
        return None;
    }
    Some(CodeActivityEvent {
        id: format!("pr.{number}.completed"),
        kind: CodeActivityKind::Merge,
        date_ms: date::parse_ms(pull.closed_date.as_deref())?,
        actor: name_of(pull.closed_by).or_else(|| name_of(pull.created_by)),
        reference: pull
            .target_ref_name
            .map(|name| short_branch(&name).to_string()),
        title: Some(pull.title),
        number: Some(number),
        web_url: pull_page(repository.web_url.as_deref(), number),
        commit_count: None,
    })
}

#[cfg(test)]
#[path = "feed_tests.rs"]
mod tests;
