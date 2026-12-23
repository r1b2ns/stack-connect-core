//! What the policies of a branch say of a pull request.

use serde::Deserialize;

use super::pull_requests::PullRequestWire;
use crate::providers::codehost::model::count;
use crate::providers::codehost::model::pull_requests::{
    CodeMergeBlock, CodeMergeMethod, CodeMergeability, CodePullRequestState, CodeReviewVerdict,
};

/// The ids of Azure DevOps' own policy types, the same in every organization.
pub(super) mod policy_type {
    pub(in super::super) const MINIMUM_REVIEWERS: &str = "fa4e907d-c16b-4a4c-9dfa-4906e5d171dd";
    pub(in super::super) const REQUIRED_REVIEWERS: &str = "fd2167ab-b0be-447a-8ec8-39368250530e";
    pub(in super::super) const LINKED_WORK_ITEMS: &str = "40e92b44-2fe1-4dd6-b3d8-74a9c21d0c6e";
    pub(in super::super) const COMMENT_RESOLUTION: &str = "c6a1889d-b943-4856-b76f-9e46bb6b0df2";
    pub(in super::super) const MERGE_STRATEGY: &str = "fa4e907d-c16b-4a4c-9dfa-4916e5d171ab";
    pub(in super::super) const BUILD: &str = "0609b952-1397-4640-95ec-e00a01b2c241";
    pub(in super::super) const REPOSITORY_SETTINGS: &str = "7ed39669-655c-494e-b4a0-a08b4da0fcce";
    pub(in super::super) const FILE_SIZE: &str = "2e26e725-8201-4edd-8bf5-978563c34a80";
}

/// One policy as it stands on a pull request.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct EvaluationWire {
    /// `queued`, `running`, `approved`, `rejected`, `notApplicable`, `broken`.
    status: Option<String>,
    configuration: Option<ConfigurationWire>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigurationWire {
    is_enabled: Option<bool>,
    is_blocking: Option<bool>,
    #[serde(rename = "type")]
    kind: Option<PolicyTypeWire>,
    #[serde(default)]
    settings: SettingsWire,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PolicyTypeWire {
    pub(super) id: Option<String>,
    pub(super) display_name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettingsWire {
    minimum_approver_count: Option<u32>,
    allow_no_fast_forward: Option<bool>,
    allow_squash: Option<bool>,
    allow_rebase: Option<bool>,
    allow_rebase_merge: Option<bool>,
}

impl ConfigurationWire {
    fn type_id(&self) -> String {
        self.kind
            .as_ref()
            .and_then(|kind| kind.id.as_deref())
            .unwrap_or_default()
            .to_lowercase()
    }
}

/// The ways to complete a pull request, as a policy limits them.
pub(super) fn allowed_methods(evaluations: &[EvaluationWire]) -> Vec<CodeMergeMethod> {
    let every = [
        CodeMergeMethod::Merge,
        CodeMergeMethod::Squash,
        CodeMergeMethod::Rebase,
        CodeMergeMethod::RebaseMerge,
    ];
    let limit = evaluations
        .iter()
        .filter_map(|evaluation| evaluation.configuration.as_ref())
        .find(|it| it.type_id() == policy_type::MERGE_STRATEGY && it.is_enabled != Some(false));
    let Some(settings) = limit.map(|limit| &limit.settings) else {
        return every.to_vec();
    };
    let allowed: Vec<CodeMergeMethod> = every
        .into_iter()
        .filter(|method| {
            let is_allowed = match method {
                CodeMergeMethod::Merge => settings.allow_no_fast_forward,
                CodeMergeMethod::Squash => settings.allow_squash,
                CodeMergeMethod::Rebase => settings.allow_rebase,
                CodeMergeMethod::RebaseMerge => settings.allow_rebase_merge,
                CodeMergeMethod::FastForward => None,
            };
            is_allowed == Some(true)
        })
        .collect();
    // A policy that says nothing readable limits nothing.
    if allowed.is_empty() {
        every.to_vec()
    } else {
        allowed
    }
}

/// Why `pull` cannot be completed: its state, conflicts, the blocking policies
/// that are not met and the reviewers it requires.
pub(super) fn mergeability(
    pull: &PullRequestWire,
    state: CodePullRequestState,
    evaluations: &[EvaluationWire],
) -> CodeMergeability {
    if !matches!(
        state,
        CodePullRequestState::Open | CodePullRequestState::Draft
    ) {
        return CodeMergeability::blocked(vec![CodeMergeBlock::NotOpen]);
    }
    let mut blocks = Vec::new();
    if state == CodePullRequestState::Draft {
        blocks.push(CodeMergeBlock::Draft);
    }
    if pull.has_conflicts() == Some(true) {
        blocks.push(CodeMergeBlock::Conflicts);
    }
    for block in evaluations
        .iter()
        .filter_map(|evaluation| evaluation.block(pull))
    {
        if !blocks.contains(&block) {
            blocks.push(block);
        }
    }

    let required: Vec<CodeReviewVerdict> = pull
        .reviewers()
        .filter(|reviewer| reviewer.is_required == Some(true) && !reviewer.is_team())
        .map(|reviewer| verdict(reviewer.vote))
        .collect();
    let misses_approvals = blocks
        .iter()
        .any(|block| matches!(block, CodeMergeBlock::ApprovalsMissing { .. }));
    if required.iter().any(|verdict| {
        matches!(
            verdict,
            CodeReviewVerdict::ChangesRequested | CodeReviewVerdict::WaitingForAuthor
        )
    }) {
        blocks.push(CodeMergeBlock::ChangesRequested);
    } else if !misses_approvals && !required.iter().all(|verdict| is_approval(*verdict)) {
        blocks.push(CodeMergeBlock::ApprovalsMissing { missing: None });
    }
    if !blocks.is_empty() {
        return CodeMergeability::blocked(blocks);
    }
    match pull.merge_status.as_deref() {
        Some("succeeded") => CodeMergeability::mergeable(),
        Some(code @ ("rejectedByPolicy" | "failure")) => {
            CodeMergeability::blocked(vec![CodeMergeBlock::Other {
                code: Some(code.to_string()),
            }])
        }
        // queued, notSet: still being worked out.
        _ => CodeMergeability::unknown(),
    }
}

impl EvaluationWire {
    /// What this policy holds `pull` back for; `None` when it does not.
    fn block(&self, pull: &PullRequestWire) -> Option<CodeMergeBlock> {
        let configuration = self
            .configuration
            .as_ref()
            .filter(|it| it.is_blocking == Some(true) && it.is_enabled != Some(false))?;
        let has_failed = match self.status.as_deref()? {
            "rejected" | "broken" => true,
            "queued" | "running" => false,
            _ => return None,
        };
        Some(match configuration.type_id().as_str() {
            policy_type::BUILD if has_failed => CodeMergeBlock::ChecksFailing,
            policy_type::BUILD => CodeMergeBlock::ChecksPending,
            policy_type::MINIMUM_REVIEWERS => {
                let approvals = pull
                    .reviewers()
                    .filter(|reviewer| is_approval(verdict(reviewer.vote)))
                    .count();
                let minimum = configuration.settings.minimum_approver_count;
                CodeMergeBlock::ApprovalsMissing {
                    // Not met: at least one is missing, whatever the votes say.
                    missing: minimum.map(|minimum| minimum.saturating_sub(count(approvals)).max(1)),
                }
            }
            policy_type::REQUIRED_REVIEWERS => CodeMergeBlock::ApprovalsMissing { missing: None },
            policy_type::COMMENT_RESOLUTION => CodeMergeBlock::UnresolvedThreads,
            // It only tells which methods are offered.
            policy_type::MERGE_STRATEGY => return None,
            _ => CodeMergeBlock::Policy {
                name: configuration
                    .kind
                    .as_ref()
                    .and_then(|kind| kind.display_name.clone())
                    .unwrap_or_default(),
            },
        })
    }
}

/// A vote: 10, 5, 0, -5 or -10.
pub(super) fn verdict(vote: Option<i64>) -> CodeReviewVerdict {
    match vote.unwrap_or(0) {
        10.. => CodeReviewVerdict::Approved,
        1..=9 => CodeReviewVerdict::ApprovedWithSuggestions,
        0 => CodeReviewVerdict::Pending,
        -9..=-1 => CodeReviewVerdict::WaitingForAuthor,
        ..=-10 => CodeReviewVerdict::ChangesRequested,
    }
}

fn is_approval(verdict: CodeReviewVerdict) -> bool {
    matches!(
        verdict,
        CodeReviewVerdict::Approved | CodeReviewVerdict::ApprovedWithSuggestions
    )
}

#[cfg(test)]
#[path = "policies_tests.rs"]
mod tests;
