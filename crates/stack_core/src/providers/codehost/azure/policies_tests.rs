use serde_json::{json, Value};

use super::policy_type::{
    BUILD, COMMENT_RESOLUTION, MERGE_STRATEGY, MINIMUM_REVIEWERS, REQUIRED_REVIEWERS,
};
use super::*;
use CodeMergeBlock::{ApprovalsMissing, ChecksFailing, ChecksPending};

fn evaluation(status: &str, kind: &str, settings: Value) -> Value {
    json!({ "status": status, "configuration": {
        "isEnabled": true, "isBlocking": true, "settings": settings,
        "type": { "id": kind.to_uppercase(), "displayName": "A policy" } } })
}

fn evaluations(values: Value) -> Vec<EvaluationWire> {
    serde_json::from_value(values).unwrap()
}

fn pull(merge_status: Option<&str>, reviewers: Value) -> PullRequestWire {
    serde_json::from_value(json!({
        "pullRequestId": 1, "title": "Fix", "mergeStatus": merge_status, "reviewers": reviewers,
    }))
    .unwrap()
}

fn blocks_of(pull: &PullRequestWire, values: Value) -> Vec<CodeMergeBlock> {
    mergeability(pull, CodePullRequestState::Open, &evaluations(values)).blocks
}

#[test]
fn a_vote_is_a_verdict() {
    use CodeReviewVerdict::*;
    for (vote, expected) in [
        (Some(10), Approved),
        (Some(5), ApprovedWithSuggestions),
        (Some(0), Pending),
        (None, Pending),
        (Some(-5), WaitingForAuthor),
        (Some(-10), ChangesRequested),
        (Some(i64::MIN), ChangesRequested),
    ] {
        assert_eq!(verdict(vote), expected, "{vote:?}");
    }
}

#[test]
fn the_merge_policy_limits_the_methods() {
    use CodeMergeMethod::{Merge, Rebase, RebaseMerge, Squash};
    let every = [Merge, Squash, Rebase, RebaseMerge];
    let limited =
        json!({ "allowSquash": true, "allowRebaseMerge": true, "allowNoFastForward": false });
    assert_eq!(allowed_methods(&[]), every);
    assert_eq!(
        allowed_methods(&evaluations(json!([evaluation(
            "approved",
            MERGE_STRATEGY,
            limited.clone()
        )]))),
        [Squash, RebaseMerge]
    );
    // One that says nothing, and one that is off.
    assert_eq!(
        allowed_methods(&evaluations(json!([evaluation(
            "approved",
            MERGE_STRATEGY,
            json!({})
        )]))),
        every
    );
    let mut disabled = evaluation("approved", MERGE_STRATEGY, limited);
    disabled["configuration"]["isEnabled"] = json!(false);
    assert_eq!(allowed_methods(&evaluations(json!([disabled]))), every);
}

#[test]
fn only_what_is_open_can_be_merged() {
    let pull = pull(Some("conflicts"), json!([]));
    let of = |state| mergeability(&pull, state, &[]).blocks;
    for state in [CodePullRequestState::Merged, CodePullRequestState::Closed] {
        assert_eq!(of(state), [CodeMergeBlock::NotOpen]);
    }
    assert_eq!(
        of(CodePullRequestState::Draft),
        [CodeMergeBlock::Draft, CodeMergeBlock::Conflicts]
    );
}

#[test]
fn each_policy_that_is_not_met_blocks() {
    let two = json!({ "minimumApproverCount": 2 });
    let approved_by_one = pull(Some("succeeded"), json!([{ "id": "a", "vote": 5 }]));
    let missing = |missing| ApprovalsMissing { missing };
    for (status, kind, settings, expected) in [
        ("rejected", BUILD, json!({}), Some(ChecksFailing)),
        ("broken", BUILD, json!({}), Some(ChecksFailing)),
        ("queued", BUILD, json!({}), Some(ChecksPending)),
        ("running", BUILD, json!({}), Some(ChecksPending)),
        ("rejected", MINIMUM_REVIEWERS, two, Some(missing(Some(1)))),
        // Enough votes, and still not met: a vote that does not count.
        (
            "queued",
            MINIMUM_REVIEWERS,
            json!({ "minimumApproverCount": 1 }),
            Some(missing(Some(1))),
        ),
        ("queued", MINIMUM_REVIEWERS, json!({}), Some(missing(None))),
        ("queued", REQUIRED_REVIEWERS, json!({}), Some(missing(None))),
        (
            "rejected",
            COMMENT_RESOLUTION,
            json!({}),
            Some(CodeMergeBlock::UnresolvedThreads),
        ),
        ("rejected", MERGE_STRATEGY, json!({}), None),
        (
            "rejected",
            "a new one",
            json!({}),
            Some(CodeMergeBlock::Policy {
                name: "A policy".into(),
            }),
        ),
        ("approved", BUILD, json!({}), None),
        ("notApplicable", BUILD, json!({}), None),
    ] {
        let blocks = blocks_of(
            &approved_by_one,
            json!([evaluation(status, kind, settings)]),
        );
        assert_eq!(blocks, Vec::from_iter(expected), "{status} {kind}");
    }
}

#[test]
fn an_optional_policy_blocks_nothing_and_a_block_is_said_once() {
    let pull = pull(Some("succeeded"), json!([]));
    let failing = evaluation("rejected", BUILD, json!({}));
    let mut optional = failing.clone();
    optional["configuration"]["isBlocking"] = json!(false);
    let mut off = failing.clone();
    off["configuration"]["isEnabled"] = json!(false);
    let bare = json!({ "status": "rejected" });
    assert!(blocks_of(&pull, json!([optional, off, bare])).is_empty());
    assert_eq!(
        blocks_of(&pull, json!([failing.clone(), failing])),
        [ChecksFailing]
    );
}

#[test]
fn required_reviewers_are_waited_for() {
    let missing = [ApprovalsMissing { missing: None }];
    let changes = [CodeMergeBlock::ChangesRequested];
    let none: [CodeMergeBlock; 0] = [];
    for (vote, is_required, is_team, expected) in [
        (0, true, false, &missing[..]),
        (-5, true, false, &changes),
        (-10, true, false, &changes),
        (5, true, false, &none),
        // Optional, and a team: its policy says it.
        (-10, false, false, &none),
        (0, true, true, &none),
    ] {
        let pull = pull(
            Some("succeeded"),
            json!([{ "id": "a", "vote": vote, "isRequired": is_required, "isContainer": is_team }]),
        );
        assert_eq!(blocks_of(&pull, json!([])), expected, "{vote}");
    }
}

#[test]
fn without_a_block_the_merge_status_decides() {
    for (status, expected) in [
        (Some("succeeded"), CodeMergeability::mergeable()),
        (Some("queued"), CodeMergeability::unknown()),
        (None, CodeMergeability::unknown()),
        (
            Some("rejectedByPolicy"),
            CodeMergeability::blocked(vec![CodeMergeBlock::Other {
                code: Some("rejectedByPolicy".into()),
            }]),
        ),
    ] {
        let pull = pull(status, json!(null));
        assert_eq!(
            mergeability(&pull, CodePullRequestState::Open, &[]),
            expected,
            "{status:?}"
        );
    }
}
