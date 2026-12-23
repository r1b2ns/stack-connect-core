//! Merging a pull request, and merging one without waiting for the branch
//! rules.
//!
//! GitHub's plain merge never bypasses a rule. A bypass is an asynchronous
//! merge (`merge-async`) that is followed until it ends; a server without it
//! refuses, and nothing falls back to the plain merge on its own.

use std::borrow::Cow;

use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{lossy, segments, GitHub, ENTERPRISE_API_PATH, FULL_PAGE};
use crate::logging::{self, target};
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{segment, Answer, Refusals};
use crate::providers::codehost::model::non_blank;
use crate::providers::codehost::model::pull_requests::{
    code_merge_method_takes_message, CodeMergeMethod, CodeMergeOptions, CodePullRequestDetail,
};
use crate::providers::codehost::model::repository::CodeHostRepository;

const ADMIN_QUERY: &str = "query($owner: String!, $name: String!, $number: Int!) { \
    repository(owner: $owner, name: $name) { \
    pullRequest(number: $number) { viewerCanMergeAsAdmin } } }";

impl GitHub {
    pub(super) async fn merge_pull_request(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        options: &CodeMergeOptions,
    ) -> Result<()> {
        if options.bypass_rules {
            self.merge_bypassing_rules(repository, pull_request, options)
                .await?;
        } else {
            let url = self.repository_url(
                repository,
                &format!("/pulls/{}/merge", pull_request.number),
                &[],
            )?;
            let body = merge_body(options, options.expected_head_sha.as_deref());
            let refusals = Refusals {
                conflict_is_head_change: true,
                ..Refusals::default()
            };
            self.http
                .write(Method::PUT, url, Some(&body), refusals)
                .await?;
        }

        let deletes_branch = options.delete_source_branch
            && !pull_request.deletes_source_branch_by_default
            && !pull_request.is_from_fork
            && !pull_request.source_branch.is_empty();
        if deletes_branch {
            // The merge stands either way.
            if let Err(error) = self
                .delete_branch(repository, &pull_request.source_branch)
                .await
            {
                logging::warn(target::CODE_HOST, || {
                    format!("github: the source branch was not deleted after the merge: {error}")
                });
            }
        }
        Ok(())
    }

    async fn delete_branch(&self, repository: &CodeHostRepository, branch: &str) -> Result<()> {
        let path = format!("/git/refs/heads/{}", segments(branch));
        let url = self.repository_url(repository, &path, &[])?;
        self.http
            .write(Method::DELETE, url, None, Refusals::default())
            .await?;
        Ok(())
    }

    // MARK: - May the viewer bypass

    /// Whether the viewer may merge `number` without waiting for the rules:
    /// GraphQL answers for classic branch protection, the rulesets for the
    /// rest. Anything that cannot be read is a no.
    pub(super) async fn viewer_can_bypass_rules(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> bool {
        let (as_admin, by_ruleset) = tokio::join!(
            self.viewer_can_merge_as_admin(repository, number),
            self.viewer_can_bypass_a_ruleset(repository),
        );
        for error in [as_admin.as_ref().err(), by_ruleset.as_ref().err()]
            .into_iter()
            .flatten()
        {
            logging::debug(target::CODE_HOST, || {
                format!("github: whether the rules can be bypassed is unknown: {error}")
            });
        }
        as_admin.unwrap_or(false) || by_ruleset.unwrap_or(false)
    }

    async fn viewer_can_merge_as_admin(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> Result<bool> {
        let (owner, name) = repository
            .full_path
            .split_once('/')
            .ok_or(CodeHostError::NotFound)?;
        let body = json!({
            "query": ADMIN_QUERY,
            "variables": { "owner": owner, "name": name, "number": number },
        });
        let answer: Value = self
            .http
            .write(
                Method::POST,
                self.graphql_url()?,
                Some(&body),
                Refusals::default(),
            )
            .await?
            .json()?;
        Ok(answer
            .pointer("/data/repository/pullRequest/viewerCanMergeAsAdmin")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    /// `{base}/graphql`; on an Enterprise Server `/api/graphql`, next to
    /// `/api/v3`.
    fn graphql_url(&self) -> Result<Url> {
        let mut base = self.http.base().clone();
        let path = base.path().trim_end_matches('/');
        let root = path
            .strip_suffix(ENTERPRISE_API_PATH)
            .map_or(Cow::Borrowed(path), |prefix| {
                Cow::Owned(format!("{prefix}/api"))
            })
            .into_owned();
        base.set_path(&root);
        self.http.url_at(&base, "/graphql", &[])
    }

    async fn viewer_can_bypass_a_ruleset(&self, repository: &CodeHostRepository) -> Result<bool> {
        let url = self.repository_url(
            repository,
            "/rulesets",
            &[("includes_parents", "true"), ("per_page", FULL_PAGE)],
        )?;
        let rulesets: Vec<Value> = match self.http.get_json(url).await {
            Err(CodeHostError::NotFound) => return Ok(false),
            answer => answer?,
        };
        Ok(lossy::<RulesetWire>(rulesets)
            .iter()
            .any(RulesetWire::is_bypassable))
    }

    // MARK: - Asynchronous merge

    async fn merge_bypassing_rules(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        options: &CodeMergeOptions,
    ) -> Result<()> {
        let path = format!("/pulls/{}/merge-async", pull_request.number);
        let head = options
            .expected_head_sha
            .as_deref()
            .or(pull_request.head_sha.as_deref());
        let mut body = merge_body(options, head);
        body["merge_action"] = "direct_merge".into();
        body["bypass_rules"] = true.into();
        let url = self.repository_url(repository, &path, &[])?;
        let answer = self
            .http
            .send_unchecked(Method::PUT, url, Some(&body))
            .await?;
        let merge = AsyncMerge::read(&answer);
        let id = match answer.status.as_u16() {
            200..=299 => {
                if merge.is_merged()? {
                    return Ok(());
                }
                match merge.id {
                    Some(id) => id,
                    // Taken, with nothing to follow: the next read tells.
                    None => return Err(CodeHostError::MergeStillProcessing),
                }
            }
            404 => return Err(CodeHostError::BypassUnsupported),
            // One is already being merged, and the answer says which.
            409 if merge.id.is_some() => merge.id.unwrap_or_default(),
            _ => {
                self.http.check_write(answer, Refusals::default())?;
                return Err(CodeHostError::invalid_response(
                    "the merge was neither taken nor refused",
                ));
            }
        };
        self.follow_merge(repository, &format!("{path}/{}", segment(&id)))
            .await
    }

    async fn follow_merge(&self, repository: &CodeHostRepository, path: &str) -> Result<()> {
        let url = self.repository_url(repository, path, &[])?;
        for delay in &self.delays.merge {
            tokio::time::sleep(*delay).await;
            match self.http.get(url.clone()).await {
                Ok(answer) => {
                    if AsyncMerge::read(&answer).is_merged()? {
                        return Ok(());
                    }
                }
                Err(error @ (CodeHostError::MissingScope | CodeHostError::InvalidToken)) => {
                    return Err(error)
                }
                // A hiccup while GitHub merges: look again.
                Err(_) => {}
            }
        }
        Err(CodeHostError::MergeStillProcessing)
    }
}

fn merge_body(options: &CodeMergeOptions, head: Option<&str>) -> Value {
    let mut body = json!({
        "merge_method": match options.method {
            CodeMergeMethod::Squash => "squash",
            CodeMergeMethod::Rebase => "rebase",
            CodeMergeMethod::Merge
            | CodeMergeMethod::RebaseMerge
            | CodeMergeMethod::FastForward => "merge",
        },
    });
    if let Some(head) = head {
        body["sha"] = head.into();
    }
    if code_merge_method_takes_message(options.method) {
        if let Some(title) = non_blank(options.title.as_deref()) {
            body["commit_title"] = title.into();
        }
        if let Some(message) = non_blank(options.commit_message.as_deref()) {
            body["commit_message"] = message.into();
        }
    }
    body
}

/// What an asynchronous merge answers, read loosely: its shape is not
/// documented in full.
struct AsyncMerge {
    id: Option<String>,
    status: Option<String>,
    message: Option<String>,
}

impl AsyncMerge {
    fn read(answer: &Answer) -> Self {
        let body: Value = answer.json().unwrap_or_default();
        let text = |key: &str| match body.get(key)? {
            Value::String(text) => non_blank(Some(text)),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        };
        Self {
            id: text("uuid").or_else(|| text("id")),
            status: text("status").map(|status| status.to_ascii_lowercase()),
            message: crate::providers::codehost::http::host_message(&answer.body),
        }
    }

    /// `false` while it is pending.
    fn is_merged(&self) -> Result<bool> {
        match self.status.as_deref() {
            Some("merged") => Ok(true),
            Some("enqueued") => Err(CodeHostError::MergeQueued),
            Some("failed") => Err(CodeHostError::Rejected {
                host_message: self.message.clone(),
            }),
            _ => Ok(false),
        }
    }
}

#[derive(Deserialize)]
struct RulesetWire {
    enforcement: Option<String>,
    /// Missing on an older server: a branch ruleset.
    target: Option<String>,
    current_user_can_bypass: Option<String>,
}

impl RulesetWire {
    fn is_bypassable(&self) -> bool {
        self.enforcement.as_deref() == Some("active")
            && matches!(self.target.as_deref(), None | Some("branch"))
            && matches!(
                self.current_user_can_bypass.as_deref(),
                Some("always" | "pull_requests_only" | "exempt")
            )
    }
}

#[cfg(test)]
#[path = "merge_tests.rs"]
mod tests;
