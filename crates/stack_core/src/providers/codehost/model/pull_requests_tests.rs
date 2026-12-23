use super::*;

fn detail(blocks: Vec<CodeMergeBlock>, can_bypass: bool) -> CodePullRequestDetail {
    CodePullRequestDetail {
        number: 47,
        title: "Tags".into(),
        body: String::new(),
        author: None,
        author_display_name: None,
        state: CodePullRequestState::Open,
        source_branch: "feature/tags".into(),
        target_branch: "main".into(),
        head_sha: None,
        base_sha: None,
        start_sha: None,
        latest_iteration_id: None,
        created_at_ms: None,
        web_url: None,
        is_viewer_author: false,
        mergeability: CodeMergeability::blocked(blocks),
        allowed_merge_methods: vec![CodeMergeMethod::Merge],
        default_merge_method: None,
        deletes_source_branch_by_default: false,
        changed_files_count: None,
        additions: None,
        deletions: None,
        is_from_fork: false,
        viewer_can_bypass_rules: can_bypass,
    }
}

#[test]
fn a_bypass_skips_rules_and_nothing_else() {
    use CodeHostKind::{AzureDevOps, GitHub, GitLab};
    let other = |code: &str| CodeMergeBlock::Other {
        code: Some(code.into()),
    };
    let policy = CodeMergeBlock::Policy {
        name: "Build".into(),
    };
    for (block, github, azure) in [
        (CodeMergeBlock::ChecksFailing, true, true),
        (CodeMergeBlock::ChecksPending, true, true),
        (
            CodeMergeBlock::ApprovalsMissing { missing: Some(2) },
            true,
            true,
        ),
        (CodeMergeBlock::ChangesRequested, true, true),
        (CodeMergeBlock::Conflicts, false, false),
        (CodeMergeBlock::Draft, false, false),
        (CodeMergeBlock::NotOpen, false, false),
        (CodeMergeBlock::BehindTarget, true, false),
        (CodeMergeBlock::UnresolvedThreads, false, true),
        (policy, false, true),
        (other("blocked"), true, false),
        (other("rejectedByPolicy"), false, true),
        (other("jira"), false, false),
    ] {
        assert_eq!(block.is_bypassable(GitHub), github, "{block:?}");
        assert_eq!(block.is_bypassable(AzureDevOps), azure, "{block:?}");
        assert!(!block.is_bypassable(GitLab), "{block:?}");
    }
}

#[test]
fn the_bypass_is_offered_only_when_it_would_work() {
    let offered = |host, detail| code_merge_bypass_is_offered(host, detail);
    let checks = || vec![CodeMergeBlock::ChecksFailing];
    assert!(offered(CodeHostKind::GitHub, detail(checks(), true)));
    assert!(!offered(CodeHostKind::GitHub, detail(checks(), false)));
    assert!(offered(CodeHostKind::AzureDevOps, detail(checks(), false)));
    assert!(!offered(CodeHostKind::GitLab, detail(checks(), true)));
    assert!(!offered(CodeHostKind::GitHub, detail(vec![], true)));
    let with_conflicts = vec![CodeMergeBlock::ChecksFailing, CodeMergeBlock::Conflicts];
    assert!(!offered(CodeHostKind::GitHub, detail(with_conflicts, true)));
    let draft = CodePullRequestDetail {
        state: CodePullRequestState::Draft,
        ..detail(checks(), true)
    };
    assert!(!offered(CodeHostKind::GitHub, draft));
}

fn row(kind: CodeDiffLineKind, old: Option<u32>, new: Option<u32>) -> CodeDiffLine {
    CodeDiffLine {
        kind,
        old_number: old,
        new_number: new,
        text: String::new(),
    }
}

fn renamed_file() -> CodeFileChange {
    CodeFileChange {
        path: "Sources/New.swift".into(),
        previous_path: Some("Sources/Old.swift".into()),
        kind: crate::providers::codehost::model::history::CodeFileChangeKind::Renamed,
        additions: None,
        deletions: None,
        patch: None,
        is_binary: false,
        is_too_large: false,
        object_id: None,
        previous_object_id: None,
        change_tracking_id: None,
    }
}

#[test]
fn a_row_gives_its_position_and_matches_only_itself() {
    let added = row(CodeDiffLineKind::Added, None, Some(4));
    let removed = row(CodeDiffLineKind::Removed, Some(4), None);
    let context = row(CodeDiffLineKind::Context, Some(3), Some(4));
    let position = |line: &CodeDiffLine| code_review_line_position(line.clone(), renamed_file());

    let on_added = position(&added).unwrap();
    assert_eq!(on_added.side, CodeReviewLineSide::New);
    assert_eq!((on_added.old_line, on_added.new_line), (None, Some(4)));
    assert_eq!(on_added.old_path.as_deref(), Some("Sources/Old.swift"));
    let on_removed = position(&removed).unwrap();
    assert_eq!(on_removed.side, CodeReviewLineSide::Old);
    assert_eq!((on_removed.old_line, on_removed.new_line), (Some(4), None));
    let on_context = position(&context).unwrap();
    assert_eq!(
        (on_context.old_line, on_context.new_line),
        (Some(3), Some(4))
    );
    assert_eq!(position(&row(CodeDiffLineKind::Added, None, None)), None);

    let path = || "Sources/New.swift".to_string();
    assert!(code_review_position_matches(
        on_added.clone(),
        added,
        path()
    ));
    assert!(!code_review_position_matches(
        on_added.clone(),
        removed.clone(),
        path()
    ));
    assert!(code_review_position_matches(on_removed, removed, path()));
    assert!(!code_review_position_matches(
        on_added,
        context,
        "Other.swift".into()
    ));
}

#[test]
fn a_summary_counts_the_verdicts() {
    let reviewer = |verdict, is_viewer| CodeReviewer {
        id: "x".into(),
        login: None,
        display_name: None,
        verdict,
        is_required: false,
        is_viewer,
        is_team: false,
    };
    let summary = CodeReviewSummary::of(
        7,
        &[
            reviewer(CodeReviewVerdict::Approved, false),
            reviewer(CodeReviewVerdict::ApprovedWithSuggestions, false),
            reviewer(CodeReviewVerdict::WaitingForAuthor, false),
            reviewer(CodeReviewVerdict::Pending, true),
        ],
        None,
    );
    assert_eq!(summary.approvals, 2);
    assert!(summary.changes_requested && summary.awaits_viewer);
    let empty = CodeReviewSummary::of(7, &[reviewer(CodeReviewVerdict::Pending, false)], None);
    assert!(!empty.awaits_viewer && !empty.changes_requested);
}

#[test]
fn a_review_is_awaited_from_whoever_was_asked() {
    let pull_request = CodePullRequest {
        number: 1,
        title: String::new(),
        author: None,
        created_at_ms: None,
        web_url: None,
        is_draft: false,
        source_branch: None,
        target_branch: None,
        requested_reviewers: vec!["Ana-Lima".into()],
        head_sha: None,
        closure: None,
        closed_at_ms: None,
    };
    let user = |login: &str| CodeHostUser {
        login: login.into(),
        display_name: None,
        id: None,
    };
    assert!(code_pull_request_awaits_review_from(
        pull_request.clone(),
        user("ana-lima")
    ));
    assert!(!code_pull_request_awaits_review_from(
        pull_request,
        user("octocat")
    ));
}
