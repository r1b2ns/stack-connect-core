//! What a code host does, by area: an internal trait each host's adapter
//! implements, and the exported handle over it.
//!
//! A method only some hosts have answers [`CodeHostError::Unsupported`]
//! unless the adapter writes it; the hosts that have it are in
//! [`super::kind::CodeHostCapability`].

use super::error::{CodeHostError, Result};
use super::kind::CodeHostCapability;

pub(crate) mod contents;
pub(crate) mod deployments;
pub(crate) mod feed;
pub(crate) mod history;
pub(crate) mod issues;
pub(crate) mod pipelines;
pub(crate) mod pull_requests;
pub(crate) mod releases;
pub(crate) mod repositories;
pub(crate) mod settings;
pub(crate) mod webhooks;

/// A whole adapter: every area of one host.
pub(crate) trait CodeHostApi:
    repositories::RepositoriesApi
    + history::HistoryApi
    + contents::ContentsApi
    + pipelines::PipelinesApi
    + deployments::DeploymentsApi
    + pull_requests::PullRequestsApi
    + issues::IssuesApi
    + releases::ReleasesApi
    + feed::FeedApi
    + settings::SettingsApi
    + webhooks::WebhooksApi
{
}

impl<T> CodeHostApi for T where
    T: repositories::RepositoriesApi
        + history::HistoryApi
        + contents::ContentsApi
        + pipelines::PipelinesApi
        + deployments::DeploymentsApi
        + pull_requests::PullRequestsApi
        + issues::IssuesApi
        + releases::ReleasesApi
        + feed::FeedApi
        + settings::SettingsApi
        + webhooks::WebhooksApi
{
}

/// What a method answers on a host without it.
fn unsupported<T>(capability: CodeHostCapability) -> Result<T> {
    Err(CodeHostError::Unsupported { capability })
}
