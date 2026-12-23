//! Webhooks and which events each alert needs.

use std::collections::BTreeSet;
use std::fmt;

use crate::providers::codehost::kind::CodeHostKind;

/// A webhook of a repository. The host never gives its secret back.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeWebhook {
    pub id: String,
    /// Where it delivers; `None` when the host hides it.
    pub url: Option<String>,
    /// In the host's own words: see [`code_webhook_events`].
    pub events: Vec<String>,
    pub is_active: bool,
}

/// What a webhook to create or replace carries. `Debug` hides the secret.
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeWebhookConfig {
    pub url: String,
    /// Signs every delivery.
    pub secret: String,
    pub events: Vec<String>,
}

impl fmt::Debug for CodeWebhookConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeWebhookConfig")
            .field("events", &self.events)
            .finish_non_exhaustive()
    }
}

/// What a push relay needs to know of a repository and of the viewer to tell
/// which deliveries are of which repository, and by whom.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeWebhookTarget {
    /// The host's ids, as its deliveries name them.
    pub repository_id: String,
    pub project_id: String,
    pub default_branch: Option<String>,
    /// The viewer's identity ids, in lowercase; empty when unknown.
    pub actor_ids: Vec<String>,
    /// The names the viewer signs in with (an e-mail), in lowercase; empty when
    /// unknown.
    pub actor_logins: Vec<String>,
}

/// Which webhooks of a project are left over from a relay that forgot them.
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct CodeProjectWebhookCleanup {
    /// The relay: those the viewer made that deliver to it are left over too.
    /// `None` for only those at `previous_urls`.
    #[uniffi(default = None)]
    pub relay_url: Option<String>,
    /// The addresses the project's webhook is known to have had.
    #[uniffi(default = [])]
    pub previous_urls: Vec<String>,
    /// The addresses in use now: never deleted.
    #[uniffi(default = [])]
    pub keeping: Vec<String>,
}

/// Something an app can alert about from a webhook's deliveries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeWebhookAlert {
    ReviewRequested,
    PullRequestReview,
    PullRequestComment,
    PullRequestMerged,
    PullRequestCheckFailed,
    DefaultBranchCiFailed,
    Deployment,
    DeploymentApproval,
    Release,
    /// GitHub.
    SecurityAlert,
    /// GitHub.
    Star,
}

/// GitHub may refuse these on a repository without the security features: the
/// webhook is then set without them.
const SECURITY_EVENTS: [&str; 3] = [
    "dependabot_alert",
    "code_scanning_alert",
    "secret_scanning_alert",
];

/// The events a CI run's progress needs: always on.
fn base_events(host: CodeHostKind) -> &'static [&'static str] {
    match host {
        CodeHostKind::GitHub => &["workflow_run", "workflow_job"],
        CodeHostKind::GitLab => &["pipeline_events", "job_events"],
        CodeHostKind::AzureDevOps => &[
            "ms.vss-pipelines.run-state-changed-event",
            "ms.vss-pipelines.stage-state-changed-event",
            "ms.vss-pipelines.job-state-changed-event",
            "build.complete",
            "ms.vss-pipelinechecks-events.approval-pending",
            "ms.vss-pipelinechecks-events.approval-completed",
        ],
    }
}

/// The other events, in the order they are sent.
fn alert_event_order(host: CodeHostKind) -> &'static [&'static str] {
    match host {
        CodeHostKind::GitHub => &[
            "pull_request",
            "pull_request_review",
            "pull_request_review_comment",
            "issue_comment",
            "deployment_status",
            "release",
            "star",
            "dependabot_alert",
            "code_scanning_alert",
            "secret_scanning_alert",
        ],
        CodeHostKind::GitLab => &[
            "merge_requests_events",
            "note_events",
            "deployment_events",
            "releases_events",
            "tag_push_events",
        ],
        CodeHostKind::AzureDevOps => &[
            "git.pullrequest.created",
            "git.pullrequest.updated",
            "git.pullrequest.merged",
            "ms.vss-code.git-pullrequest-comment-event",
            "git.push",
        ],
    }
}

/// Every event `host`'s webhook can carry, in the order they are sent.
pub(crate) fn all_events(host: CodeHostKind) -> impl Iterator<Item = &'static str> {
    base_events(host)
        .iter()
        .chain(alert_event_order(host))
        .copied()
}

/// What `alert` needs besides the base; empty when the base carries it, or
/// the host has no such event.
fn alert_events(host: CodeHostKind, alert: CodeWebhookAlert) -> &'static [&'static str] {
    use CodeWebhookAlert as Alert;
    match (host, alert) {
        (_, Alert::PullRequestCheckFailed | Alert::DefaultBranchCiFailed) => &[],

        (CodeHostKind::GitHub, Alert::ReviewRequested | Alert::PullRequestMerged) => {
            &["pull_request"]
        }
        (CodeHostKind::GitHub, Alert::PullRequestReview) => &["pull_request_review"],
        (CodeHostKind::GitHub, Alert::PullRequestComment) => &[
            "pull_request_review",
            "issue_comment",
            "pull_request_review_comment",
        ],
        (CodeHostKind::GitHub, Alert::Deployment) => &["deployment_status"],
        (CodeHostKind::GitHub, Alert::DeploymentApproval) => &[],
        (CodeHostKind::GitHub, Alert::Release) => &["release"],
        (CodeHostKind::GitHub, Alert::SecurityAlert) => &SECURITY_EVENTS,
        (CodeHostKind::GitHub, Alert::Star) => &["star"],

        (
            CodeHostKind::GitLab,
            Alert::ReviewRequested | Alert::PullRequestReview | Alert::PullRequestMerged,
        ) => &["merge_requests_events"],
        (CodeHostKind::GitLab, Alert::PullRequestComment) => &["note_events"],
        (CodeHostKind::GitLab, Alert::Deployment | Alert::DeploymentApproval) => {
            &["deployment_events"]
        }
        (CodeHostKind::GitLab, Alert::Release) => &["releases_events", "tag_push_events"],
        (CodeHostKind::GitLab, Alert::SecurityAlert | Alert::Star) => &[],

        (CodeHostKind::AzureDevOps, Alert::ReviewRequested) => {
            &["git.pullrequest.created", "git.pullrequest.updated"]
        }
        (CodeHostKind::AzureDevOps, Alert::PullRequestReview) => &["git.pullrequest.updated"],
        (CodeHostKind::AzureDevOps, Alert::PullRequestMerged) => {
            &["git.pullrequest.updated", "git.pullrequest.merged"]
        }
        (CodeHostKind::AzureDevOps, Alert::PullRequestComment) => {
            &["ms.vss-code.git-pullrequest-comment-event"]
        }
        // New tags.
        (CodeHostKind::AzureDevOps, Alert::Release) => &["git.push"],
        (
            CodeHostKind::AzureDevOps,
            Alert::Deployment | Alert::DeploymentApproval | Alert::SecurityAlert | Alert::Star,
        ) => &[],
    }
}

/// The events of `host`'s webhook for `alerts`: those a CI run's progress
/// needs, always, and those of each alert. GitHub event names, GitLab project
/// hook flags or Azure DevOps service hook event types.
#[uniffi::export]
pub fn code_webhook_events(host: CodeHostKind, alerts: Vec<CodeWebhookAlert>) -> Vec<String> {
    let wanted: BTreeSet<&str> = alerts
        .into_iter()
        .flat_map(|alert| alert_events(host, alert).iter().copied())
        .collect();
    base_events(host)
        .iter()
        .chain(
            alert_event_order(host)
                .iter()
                .filter(|event| wanted.contains(*event)),
        )
        .map(|event| (*event).to_string())
        .collect()
}

/// Those of `events` that `host` only delivers for a whole project (the
/// pipeline events of Azure DevOps): put them on one webhook of the project
/// ([`crate::CodeHostWebhooks::ensure_for_project`]), or each repository of it
/// gets every delivery. Empty on the other hosts.
#[uniffi::export]
pub fn code_webhook_project_events(host: CodeHostKind, events: Vec<String>) -> Vec<String> {
    let mut events = events;
    events.retain(|event| is_of_project(host, event));
    events
}

/// The others of `events`: those of the repository's own webhook.
#[uniffi::export]
pub fn code_webhook_repository_events(host: CodeHostKind, events: Vec<String>) -> Vec<String> {
    let mut events = events;
    events.retain(|event| !is_of_project(host, event));
    events
}

fn is_of_project(host: CodeHostKind, event: &str) -> bool {
    host == CodeHostKind::AzureDevOps && base_events(host).contains(&event)
}

/// Whether a webhook that carries `current` needs no change to carry `wanted`.
/// One without the security events counts: that is what a repository that
/// refused them keeps, and asking again would only be refused again.
#[uniffi::export]
pub fn code_webhook_is_up_to_date(current: Vec<String>, wanted: Vec<String>) -> bool {
    let set = |events: &[String]| events.iter().cloned().collect::<BTreeSet<_>>();
    let current = set(&current);
    current == set(&wanted) || current == set(&without_security_events(&wanted))
}

pub(crate) fn without_security_events(events: &[String]) -> Vec<String> {
    events
        .iter()
        .filter(|event| !SECURITY_EVENTS.contains(&event.as_str()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY_ALERT: [CodeWebhookAlert; 11] = [
        CodeWebhookAlert::ReviewRequested,
        CodeWebhookAlert::PullRequestReview,
        CodeWebhookAlert::PullRequestComment,
        CodeWebhookAlert::PullRequestMerged,
        CodeWebhookAlert::PullRequestCheckFailed,
        CodeWebhookAlert::DefaultBranchCiFailed,
        CodeWebhookAlert::Deployment,
        CodeWebhookAlert::DeploymentApproval,
        CodeWebhookAlert::Release,
        CodeWebhookAlert::SecurityAlert,
        CodeWebhookAlert::Star,
    ];
    const HOSTS: [CodeHostKind; 3] = [
        CodeHostKind::GitHub,
        CodeHostKind::GitLab,
        CodeHostKind::AzureDevOps,
    ];

    #[test]
    fn no_alert_still_follows_the_runs() {
        assert_eq!(
            code_webhook_events(CodeHostKind::GitHub, vec![]),
            ["workflow_run", "workflow_job"]
        );
        assert_eq!(
            code_webhook_events(CodeHostKind::GitLab, vec![]),
            ["pipeline_events", "job_events"]
        );
        assert_eq!(
            code_webhook_events(CodeHostKind::AzureDevOps, vec![]).len(),
            6
        );
    }

    #[test]
    fn every_alert_is_every_event_of_the_host() {
        for host in HOSTS {
            let expected: Vec<&str> = all_events(host).collect();
            assert_eq!(code_webhook_events(host, EVERY_ALERT.to_vec()), expected);
        }
    }

    #[test]
    fn each_alert_adds_what_it_needs_in_a_fixed_order() {
        assert_eq!(
            code_webhook_events(
                CodeHostKind::GitHub,
                vec![CodeWebhookAlert::Star, CodeWebhookAlert::PullRequestComment]
            )[2..],
            [
                "pull_request_review",
                "pull_request_review_comment",
                "issue_comment",
                "star"
            ]
        );
        assert_eq!(
            code_webhook_events(
                CodeHostKind::GitLab,
                vec![CodeWebhookAlert::DeploymentApproval]
            )[2..],
            ["deployment_events"]
        );
    }

    #[test]
    fn a_webhook_without_the_security_events_is_up_to_date() {
        let wanted = code_webhook_events(CodeHostKind::GitHub, EVERY_ALERT.to_vec());
        let mut reversed = wanted.clone();
        reversed.reverse();
        assert!(code_webhook_is_up_to_date(reversed, wanted.clone()));
        let refused = without_security_events(&wanted);
        assert!(code_webhook_is_up_to_date(refused.clone(), wanted.clone()));
        assert!(!code_webhook_is_up_to_date(refused[1..].to_vec(), wanted));
    }

    #[test]
    fn only_azure_devops_delivers_some_events_for_a_whole_project() {
        for host in HOSTS {
            let every = code_webhook_events(host, EVERY_ALERT.to_vec());
            let of_project = code_webhook_project_events(host, every.clone());
            let of_repository = code_webhook_repository_events(host, every.clone());
            let expected = if host == CodeHostKind::AzureDevOps {
                6
            } else {
                0
            };
            assert_eq!(of_project.len(), expected);
            assert_eq!([of_project, of_repository].concat(), every);
        }
    }

    #[test]
    fn debug_hides_the_secret() {
        let config = CodeWebhookConfig {
            url: "https://hooks.example.com/ci".into(),
            secret: "hush".into(),
            events: vec!["star".into()],
        };
        let text = format!("{config:?}");
        assert!(!text.contains("hush") && !text.contains("hooks.example.com"));
    }
}
