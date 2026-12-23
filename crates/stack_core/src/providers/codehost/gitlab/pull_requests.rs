//! Merge requests: lists, one in detail, who reviews it and its conversation.
//! Reviewing and merging are in [`super::review_writes`].

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use super::history::DiffWire;
use super::{
    excerpt, lossy, next_cursor, page_number, username, GitLab, Person, FULL_PAGE,
    MAX_COMMENT_CHARS,
};
use crate::providers::codehost::areas::pipelines::PipelinesApi;
use crate::providers::codehost::areas::pull_requests::PullRequestsApi;
use crate::providers::codehost::concurrency::join_all;
use crate::providers::codehost::date;
use crate::providers::codehost::error::Result;
use crate::providers::codehost::http::MAX_PAGES;
use crate::providers::codehost::logic::diffs::code_file_diff;
use crate::providers::codehost::logic::runs::latest_per_workflow;
use crate::providers::codehost::model::history::{CodeDiff, CodeFileChange, CodeFileChangePage};
use crate::providers::codehost::model::pipelines::{CodePipelineRun, CodeRunFilter};
use crate::providers::codehost::model::pull_requests::{
    sort_threads, CodeComment, CodeMergeBlock, CodeMergeMethod, CodeMergeOptions, CodeMergeability,
    CodePullRequest, CodePullRequestClosure, CodePullRequestCount, CodePullRequestDetail,
    CodePullRequestState, CodeReviewComment, CodeReviewLinePosition, CodeReviewLineSide,
    CodeReviewSubmission, CodeReviewSummary, CodeReviewThread, CodeReviewThreadKind,
    CodeReviewVerdict, CodeReviewer,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{count, web_url, CodeHostUser};

const CLOSED_LIMIT: usize = 30;
const CLOSED_PER_PAGE: &str = "30";
const CONVERSATION_PAGES: usize = 5;
/// Merge requests of a list whose reviews are read.
const SUMMARY_LOOKUPS: usize = 10;
/// Merge requests whose notes a sync reads.
const NOTE_LOOKUPS: usize = 10;

#[async_trait::async_trait]
impl PullRequestsApi for GitLab {
    async fn open(&self, repository: &CodeHostRepository) -> Result<Vec<CodePullRequest>> {
        let query = [("state", "opened"), ("per_page", FULL_PAGE)];
        let url = self.project_url(repository, "/merge_requests", &query)?;
        let requests: Vec<MergeRequestWire> = self.http.get_all(url, MAX_PAGES).await?;
        Ok(requests.into_iter().map(Into::into).collect())
    }

    /// GitLab says how many there are, up to 10,000.
    async fn open_count(&self, repository: &CodeHostRepository) -> Result<CodePullRequestCount> {
        let query = [("state", "opened"), ("per_page", FULL_PAGE)];
        let url = self.project_url(repository, "/merge_requests", &query)?;
        let answer = self.http.get(url).await?;
        let listed: Vec<serde::de::IgnoredAny> = answer.json()?;
        let listed = count(listed.len());
        let total = answer
            .header("x-total")
            .and_then(|total| total.trim().parse::<u32>().ok())
            .filter(|total| *total >= listed);
        Ok(CodePullRequestCount {
            count: total.unwrap_or(listed),
            is_lower_bound: total.is_none() && answer.has_next_page(),
        })
    }

    /// GitLab takes one state per call: merged and closed are asked apart.
    async fn recently_closed(
        &self,
        repository: &CodeHostRepository,
    ) -> Result<Vec<CodePullRequest>> {
        let (merged, closed) = tokio::join!(
            self.closed_as(repository, "merged"),
            self.closed_as(repository, "closed"),
        );
        let mut requests: Vec<CodePullRequest> = merged?
            .into_iter()
            .map(|request| request.into_closed(CodePullRequestClosure::Merged))
            .chain(
                closed?
                    .into_iter()
                    .map(|request| request.into_closed(CodePullRequestClosure::Closed)),
            )
            .collect();
        requests.sort_by_key(|request| std::cmp::Reverse(request.closed_at_ms));
        requests.truncate(CLOSED_LIMIT);
        Ok(requests)
    }

    async fn detail(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        viewer: Option<&CodeHostUser>,
    ) -> Result<CodePullRequestDetail> {
        let (request, settings, approvals, viewer) = tokio::join!(
            self.merge_request(repository, number),
            self.merge_settings(repository),
            self.approvals(repository, number),
            self.viewer_or_current(viewer),
        );
        let approvals_left = approvals
            .ok()
            .and_then(|approvals| approvals.approvals_left);
        Ok(request?.into_detail(
            &settings.unwrap_or_default(),
            approvals_left,
            viewer.as_ref(),
        ))
    }

    async fn changed_files(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        cursor: Option<&str>,
    ) -> Result<CodeFileChangePage> {
        let page = page_number(cursor);
        let url = self.project_url(
            repository,
            &format!("/merge_requests/{}/diffs", pull_request.number),
            &[("per_page", FULL_PAGE), ("page", &page.to_string())],
        )?;
        let answer = self.http.get(url).await?;
        let files: Vec<DiffWire> = answer.json()?;
        Ok(CodeFileChangePage {
            items: files.into_iter().map(Into::into).collect(),
            next_cursor: next_cursor(&answer, page),
        })
    }

    async fn file_diff(
        &self,
        _repository: &CodeHostRepository,
        _pull_request: &CodePullRequestDetail,
        file: &CodeFileChange,
    ) -> Result<CodeDiff> {
        Ok(code_file_diff(file.clone()))
    }

    async fn reviewers(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        viewer: Option<&CodeHostUser>,
    ) -> Result<Vec<CodeReviewer>> {
        let number = pull_request.number;
        let (request, states, approvals, viewer) = tokio::join!(
            self.merge_request(repository, number),
            self.reviewer_states(repository, number),
            self.approvals(repository, number),
            self.viewer_or_current(viewer),
        );
        Ok(reviewers(
            request?.reviewers.unwrap_or_default(),
            states,
            approvals.ok(),
            viewer.as_ref(),
        ))
    }

    async fn conversation(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        viewer: Option<&CodeHostUser>,
    ) -> Result<Vec<CodeReviewThread>> {
        let url = self.project_url(
            repository,
            &format!("/merge_requests/{}/discussions", pull_request.number),
            &[("per_page", FULL_PAGE)],
        )?;
        let (discussions, viewer) = tokio::join!(
            self.http.get_all::<Value>(url, CONVERSATION_PAGES),
            self.viewer_or_current(viewer),
        );
        let mut threads: Vec<CodeReviewThread> = lossy::<DiscussionWire>(discussions?)
            .into_iter()
            .filter_map(|discussion| discussion.into_thread(viewer.as_ref()))
            .collect();
        sort_threads(&mut threads);
        Ok(threads)
    }

    async fn checks(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
    ) -> Result<Vec<CodePipelineRun>> {
        let Some(head) = &pull_request.head_sha else {
            return Ok(Vec::new());
        };
        let filter = CodeRunFilter {
            commit_sha: Some(head.clone()),
            ..CodeRunFilter::default()
        };
        let page = self.runs(repository, &filter, None).await?;
        Ok(latest_per_workflow(page.items))
    }

    /// One listing for the conflicts, then the approvals and the reviewers of
    /// each.
    async fn review_summaries(
        &self,
        repository: &CodeHostRepository,
        pull_requests: &[CodePullRequest],
        viewer: Option<&CodeHostUser>,
    ) -> Result<Vec<CodeReviewSummary>> {
        if pull_requests.is_empty() {
            return Ok(Vec::new());
        }
        let query = [("state", "opened"), ("per_page", FULL_PAGE)];
        let url = self.project_url(repository, "/merge_requests", &query)?;
        let (listed, viewer) = tokio::join!(
            self.http.get_json::<Vec<ConflictWire>>(url),
            self.viewer_or_current(viewer),
        );
        let conflicts: HashMap<i64, bool> = listed
            .unwrap_or_default()
            .into_iter()
            .filter_map(|request| Some((request.iid, request.has_conflicts?)))
            .collect();
        let lookups = pull_requests.iter().take(SUMMARY_LOOKUPS).map(|request| {
            let viewer = viewer.as_ref();
            let has_conflicts = conflicts.get(&request.number).copied();
            async move {
                let (states, approvals) = tokio::join!(
                    self.reviewer_states(repository, request.number),
                    self.approvals(repository, request.number),
                );
                let requested = request.requested_reviewers.iter().map(|login| Person {
                    username: Some(login.clone()),
                    name: None,
                });
                let reviewers =
                    reviewers(requested.collect(), states, Some(approvals.ok()?), viewer);
                Some(CodeReviewSummary::of(
                    request.number,
                    &reviewers,
                    has_conflicts,
                ))
            }
        });
        Ok(join_all(lookups).await.into_iter().flatten().collect())
    }

    /// There is no listing of notes: those of the merge requests updated
    /// since (a note updates it), the first 10 that have any. One whose notes
    /// cannot be read is left out.
    async fn comments_since(
        &self,
        repository: &CodeHostRepository,
        since_ms: i64,
        _pull_requests: &[CodePullRequest],
    ) -> Result<Vec<CodeComment>> {
        let url = self.project_url(
            repository,
            "/merge_requests",
            &[
                ("updated_after", &*date::to_iso8601(since_ms)),
                ("order_by", "updated_at"),
                ("sort", "desc"),
                ("state", "all"),
                ("per_page", "50"),
            ],
        )?;
        let requests: Vec<MergeRequestWire> = self.http.get_json(url).await?;
        let lookups = requests
            .iter()
            .filter(|request| request.user_notes_count != Some(0))
            .take(NOTE_LOOKUPS)
            .map(|request| self.notes_of(repository, request));
        let mut comments = Vec::new();
        for notes in join_all(lookups).await {
            match notes {
                Ok(notes) => comments.extend(notes),
                Err(error) if error.is_account_wide() => return Err(error),
                Err(_) => {}
            }
        }
        comments.retain(|comment| comment.created_at_ms >= since_ms);
        comments.sort_by(|a, b| (b.created_at_ms, &b.id).cmp(&(a.created_at_ms, &a.id)));
        Ok(comments)
    }

    async fn submit_review(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        submission: &CodeReviewSubmission,
    ) -> Result<()> {
        self.send_review(repository, pull_request, submission).await
    }

    async fn add_line_comment(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        position: &CodeReviewLinePosition,
        body: &str,
    ) -> Result<CodeReviewThread> {
        self.start_line_thread(repository, pull_request, position, body)
            .await
    }

    async fn reply(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        thread: &CodeReviewThread,
        body: &str,
    ) -> Result<CodeReviewComment> {
        if !thread.can_reply {
            return self.add_comment(repository, pull_request, body).await;
        }
        self.reply_to(repository, pull_request, &thread.id, body)
            .await
    }

    async fn add_comment(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        body: &str,
    ) -> Result<CodeReviewComment> {
        self.add_note(repository, pull_request, body).await
    }

    async fn merge(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        options: &CodeMergeOptions,
    ) -> Result<()> {
        self.merge_request_with(repository, pull_request, options)
            .await
    }
}

impl GitLab {
    async fn closed_as(
        &self,
        repository: &CodeHostRepository,
        state: &str,
    ) -> Result<Vec<MergeRequestWire>> {
        let query = [
            ("state", state),
            ("order_by", "updated_at"),
            ("sort", "desc"),
            ("per_page", CLOSED_PER_PAGE),
        ];
        let url = self.project_url(repository, "/merge_requests", &query)?;
        self.http.get_json(url).await
    }

    async fn merge_request(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> Result<MergeRequestDetailWire> {
        let url = self.project_url(repository, &format!("/merge_requests/{number}"), &[])?;
        self.http.get_json(url).await
    }

    async fn merge_settings(&self, repository: &CodeHostRepository) -> Result<MergeSettingsWire> {
        self.http
            .get_json(self.project_url(repository, "", &[])?)
            .await
    }

    pub(super) async fn approvals(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> Result<ApprovalsWire> {
        let path = format!("/merge_requests/{number}/approvals");
        self.http
            .get_json(self.project_url(repository, &path, &[])?)
            .await
    }

    /// Where each reviewer is; nothing when it cannot be read (an older
    /// server).
    async fn reviewer_states(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> Vec<ReviewerStateWire> {
        let path = format!("/merge_requests/{number}/reviewers");
        let Ok(url) = self.project_url(repository, &path, &[]) else {
            return Vec::new();
        };
        let states: Result<Vec<Value>> = self.http.get_json(url).await;
        lossy(states.unwrap_or_default())
    }

    async fn notes_of(
        &self,
        repository: &CodeHostRepository,
        request: &MergeRequestWire,
    ) -> Result<Vec<CodeComment>> {
        let url = self.project_url(
            repository,
            &format!("/merge_requests/{}/notes", request.iid),
            &[
                ("order_by", "updated_at"),
                ("sort", "desc"),
                ("per_page", FULL_PAGE),
            ],
        )?;
        let notes: Vec<Value> = self.http.get_json(url).await?;
        Ok(lossy::<NoteWire>(notes)
            .into_iter()
            .filter_map(|note| note.into_comment(request))
            .collect())
    }
}

/// Everyone asked, or who approved, with the latest verdict of each, the
/// viewer first.
fn reviewers(
    requested: Vec<Person>,
    states: Vec<ReviewerStateWire>,
    approvals: Option<ApprovalsWire>,
    viewer: Option<&CodeHostUser>,
) -> Vec<CodeReviewer> {
    let asked = requested
        .into_iter()
        .map(|person| (person, CodeReviewVerdict::Pending));
    let answered = states.into_iter().filter_map(|state| {
        let verdict = match state.state.as_deref() {
            Some("requested_changes") => CodeReviewVerdict::ChangesRequested,
            Some("reviewed") => CodeReviewVerdict::Commented,
            Some("approved") => CodeReviewVerdict::Approved,
            // unreviewed, unapproved, review_started.
            _ => CodeReviewVerdict::Pending,
        };
        Some((state.user?, verdict))
    });
    let approved = approvals
        .and_then(|approvals| approvals.approved_by)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|approver| Some((approver.user?, CodeReviewVerdict::Approved)));

    let mut reviewers: Vec<CodeReviewer> = Vec::new();
    // The last one that names a person is what counts.
    for (person, verdict) in asked.chain(answered).chain(approved) {
        let display_name = person.name.clone();
        let Some(login) = username(Some(person)) else {
            continue;
        };
        let known = reviewers
            .iter_mut()
            .find(|reviewer| reviewer.id.to_lowercase() == login.to_lowercase());
        if let Some(known) = known {
            known.verdict = verdict;
            known.display_name = display_name.or(known.display_name.take());
            continue;
        }
        reviewers.push(CodeReviewer {
            is_viewer: viewer.is_some_and(|viewer| viewer.is_named(&login)),
            id: login.clone(),
            login: Some(login),
            display_name,
            verdict,
            is_required: false,
            is_team: false,
        });
    }
    reviewers.sort_by_key(|reviewer| !reviewer.is_viewer);
    reviewers
}

// MARK: - Wire types

/// A merge request of a list.
#[derive(Deserialize)]
struct MergeRequestWire {
    iid: i64,
    title: String,
    author: Option<Person>,
    reviewers: Option<Vec<Person>>,
    created_at: Option<String>,
    merged_at: Option<String>,
    closed_at: Option<String>,
    web_url: Option<String>,
    draft: Option<bool>,
    /// What an older server calls a draft.
    work_in_progress: Option<bool>,
    source_branch: Option<String>,
    target_branch: Option<String>,
    sha: Option<String>,
    user_notes_count: Option<u32>,
}

impl MergeRequestWire {
    fn into_closed(self, closure: CodePullRequestClosure) -> CodePullRequest {
        let closed_at = match closure {
            CodePullRequestClosure::Merged => &self.merged_at,
            CodePullRequestClosure::Closed => &self.closed_at,
        };
        CodePullRequest {
            closed_at_ms: date::parse_ms(closed_at.as_deref()),
            closure: Some(closure),
            requested_reviewers: Vec::new(),
            ..self.into()
        }
    }
}

impl From<MergeRequestWire> for CodePullRequest {
    fn from(wire: MergeRequestWire) -> Self {
        Self {
            number: wire.iid,
            title: wire.title,
            author: username(wire.author),
            created_at_ms: date::parse_ms(wire.created_at.as_deref()),
            web_url: web_url(wire.web_url.as_deref()),
            is_draft: wire.draft.or(wire.work_in_progress).unwrap_or(false),
            source_branch: wire.source_branch,
            target_branch: wire.target_branch,
            // GitLab keeps those who reviewed already.
            requested_reviewers: wire
                .reviewers
                .unwrap_or_default()
                .into_iter()
                .filter_map(|person| username(Some(person)))
                .collect(),
            head_sha: wire.sha,
            closure: None,
            closed_at_ms: None,
        }
    }
}

#[derive(Deserialize)]
struct ConflictWire {
    iid: i64,
    has_conflicts: Option<bool>,
}

#[derive(Deserialize)]
struct DiffRefsWire {
    base_sha: Option<String>,
    head_sha: Option<String>,
    start_sha: Option<String>,
}

#[derive(Deserialize)]
struct HeadPipelineWire {
    status: Option<String>,
}

#[derive(Deserialize)]
struct MergeRequestDetailWire {
    iid: i64,
    title: String,
    description: Option<String>,
    author: Option<Person>,
    state: Option<String>,
    draft: Option<bool>,
    work_in_progress: Option<bool>,
    source_branch: Option<String>,
    target_branch: Option<String>,
    sha: Option<String>,
    /// `None` until GitLab has worked out the diff.
    diff_refs: Option<DiffRefsWire>,
    created_at: Option<String>,
    web_url: Option<String>,
    /// Since GitLab 15.6.
    detailed_merge_status: Option<String>,
    merge_status: Option<String>,
    has_conflicts: Option<bool>,
    force_remove_source_branch: Option<bool>,
    /// "4", or "1000+".
    changes_count: Option<String>,
    reviewers: Option<Vec<Person>>,
    head_pipeline: Option<HeadPipelineWire>,
}

impl MergeRequestDetailWire {
    fn state(&self) -> CodePullRequestState {
        match self.state.as_deref() {
            Some("merged") => CodePullRequestState::Merged,
            Some("closed" | "locked") => CodePullRequestState::Closed,
            _ if self.draft.or(self.work_in_progress) == Some(true) => CodePullRequestState::Draft,
            _ => CodePullRequestState::Open,
        }
    }

    fn is_pipeline_live(&self) -> bool {
        self.head_pipeline
            .as_ref()
            .and_then(|pipeline| pipeline.status.as_deref())
            .is_some_and(|status| super::pipelines::status(status).is_live())
    }

    fn mergeability(
        &self,
        state: CodePullRequestState,
        approvals_left: Option<u32>,
    ) -> CodeMergeability {
        if matches!(
            state,
            CodePullRequestState::Merged | CodePullRequestState::Closed
        ) {
            return CodeMergeability::blocked(vec![CodeMergeBlock::NotOpen]);
        }
        let Some(status) = self.detailed_merge_status.as_deref() else {
            return self.older_mergeability(state);
        };
        CodeMergeability::blocked(vec![match status {
            "mergeable" => return CodeMergeability::mergeable(),
            "checking" | "unchecked" | "preparing" => return CodeMergeability::unknown(),
            "not_approved" | "approvals_syncing" => CodeMergeBlock::ApprovalsMissing {
                missing: approvals_left,
            },
            "requested_changes" => CodeMergeBlock::ChangesRequested,
            "ci_must_pass" if !self.is_pipeline_live() => CodeMergeBlock::ChecksFailing,
            "ci_must_pass" | "ci_still_running" => CodeMergeBlock::ChecksPending,
            "draft_status" => CodeMergeBlock::Draft,
            "conflict" => CodeMergeBlock::Conflicts,
            "discussions_not_resolved" => CodeMergeBlock::UnresolvedThreads,
            "need_rebase" => CodeMergeBlock::BehindTarget,
            "not_open" => CodeMergeBlock::NotOpen,
            other => CodeMergeBlock::Other {
                code: Some(other.to_string()),
            },
        }])
    }

    /// Before GitLab 15.6 only conflicts were told.
    fn older_mergeability(&self, state: CodePullRequestState) -> CodeMergeability {
        if self.has_conflicts == Some(true) {
            CodeMergeability::blocked(vec![CodeMergeBlock::Conflicts])
        } else if state == CodePullRequestState::Draft {
            CodeMergeability::blocked(vec![CodeMergeBlock::Draft])
        } else {
            match self.merge_status.as_deref() {
                Some("can_be_merged") => CodeMergeability::mergeable(),
                Some("cannot_be_merged") => {
                    CodeMergeability::blocked(vec![CodeMergeBlock::Conflicts])
                }
                _ => CodeMergeability::unknown(),
            }
        }
    }

    fn into_detail(
        self,
        settings: &MergeSettingsWire,
        approvals_left: Option<u32>,
        viewer: Option<&CodeHostUser>,
    ) -> CodePullRequestDetail {
        let state = self.state();
        let mergeability = self.mergeability(state, approvals_left);
        let methods = settings.allowed_methods();
        let (base_sha, head_sha, start_sha) = self.diff_refs.map_or((None, None, None), |refs| {
            (refs.base_sha, refs.head_sha, refs.start_sha)
        });
        let author_display_name = self.author.as_ref().and_then(|author| author.name.clone());
        let author = username(self.author);
        CodePullRequestDetail {
            number: self.iid,
            title: self.title,
            body: self.description.unwrap_or_default(),
            is_viewer_author: author
                .as_deref()
                .is_some_and(|author| viewer.is_some_and(|viewer| viewer.is_named(author))),
            author,
            author_display_name,
            state,
            source_branch: self.source_branch.unwrap_or_default(),
            target_branch: self.target_branch.unwrap_or_default(),
            head_sha: head_sha.or(self.sha),
            base_sha,
            start_sha,
            latest_iteration_id: None,
            created_at_ms: date::parse_ms(self.created_at.as_deref()),
            web_url: web_url(self.web_url.as_deref()),
            mergeability,
            default_merge_method: methods.first().copied(),
            allowed_merge_methods: methods,
            deletes_source_branch_by_default: self
                .force_remove_source_branch
                .or(settings.remove_source_branch_after_merge)
                .unwrap_or(false),
            changed_files_count: self
                .changes_count
                .and_then(|changes| changes.trim_end_matches('+').parse().ok()),
            additions: None,
            deletions: None,
            is_from_fork: false,
            viewer_can_bypass_rules: false,
        }
    }
}

/// How the project merges.
#[derive(Default, Deserialize)]
struct MergeSettingsWire {
    merge_method: Option<String>,
    squash_option: Option<String>,
    remove_source_branch_after_merge: Option<bool>,
}

impl MergeSettingsWire {
    /// The project's method, and squashing unless it never does; the one a
    /// sheet starts with comes first.
    fn allowed_methods(&self) -> Vec<CodeMergeMethod> {
        let method = match self.merge_method.as_deref() {
            Some("rebase_merge") => CodeMergeMethod::RebaseMerge,
            Some("ff") => CodeMergeMethod::FastForward,
            _ => CodeMergeMethod::Merge,
        };
        match self.squash_option.as_deref() {
            Some("never") => vec![method],
            Some("always") => vec![CodeMergeMethod::Squash],
            Some("default_on") => vec![CodeMergeMethod::Squash, method],
            _ => vec![method, CodeMergeMethod::Squash],
        }
    }
}

#[derive(Deserialize)]
pub(super) struct ApprovalsWire {
    approved_by: Option<Vec<ApproverWire>>,
    approvals_left: Option<u32>,
    pub(super) user_has_approved: Option<bool>,
}

#[derive(Deserialize)]
struct ApproverWire {
    user: Option<Person>,
}

#[derive(Deserialize)]
struct ReviewerStateWire {
    user: Option<Person>,
    state: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct DiscussionWire {
    id: String,
    notes: Option<Vec<NoteWire>>,
}

impl DiscussionWire {
    /// `None` when GitLab wrote all of it itself.
    pub(super) fn into_thread(self, viewer: Option<&CodeHostUser>) -> Option<CodeReviewThread> {
        let notes: Vec<NoteWire> = self
            .notes
            .unwrap_or_default()
            .into_iter()
            .filter(|note| note.system != Some(true))
            .collect();
        let position = notes
            .first()?
            .position
            .as_ref()
            .and_then(NotePositionWire::line);
        let mut resolvable = notes
            .iter()
            .filter(|note| note.resolvable == Some(true))
            .peekable();
        let is_resolved = resolvable
            .peek()
            .is_some()
            .then(|| resolvable.all(|note| note.resolved == Some(true)));
        Some(CodeReviewThread {
            id: self.id,
            kind: if position.is_some() {
                CodeReviewThreadKind::Line
            } else {
                CodeReviewThreadKind::General
            },
            position,
            comments: notes
                .into_iter()
                .map(|note| note.into_review_comment(viewer))
                .collect(),
            is_resolved,
            is_outdated: false,
            can_reply: true,
        })
    }
}

/// A comment, of a discussion or of the list of notes.
#[derive(Deserialize)]
pub(super) struct NoteWire {
    id: i64,
    body: Option<String>,
    author: Option<Person>,
    created_at: Option<String>,
    /// Written by GitLab ("added 2 commits").
    system: Option<bool>,
    resolvable: Option<bool>,
    resolved: Option<bool>,
    /// Of one on the diff.
    position: Option<NotePositionWire>,
}

#[derive(Deserialize)]
struct NotePositionWire {
    old_path: Option<String>,
    new_path: Option<String>,
    old_line: Option<u32>,
    new_line: Option<u32>,
}

impl NotePositionWire {
    /// `None` for one on the whole file or on an image.
    fn line(&self) -> Option<CodeReviewLinePosition> {
        let path = self.new_path.as_ref().or(self.old_path.as_ref())?;
        let side = match (self.new_line, self.old_line) {
            (Some(_), _) => CodeReviewLineSide::New,
            (None, Some(_)) => CodeReviewLineSide::Old,
            (None, None) => return None,
        };
        Some(CodeReviewLinePosition {
            path: path.clone(),
            old_path: self.old_path.clone().filter(|old| old != path),
            old_line: self.old_line,
            new_line: self.new_line,
            side,
        })
    }
}

impl NoteWire {
    pub(super) fn into_review_comment(self, viewer: Option<&CodeHostUser>) -> CodeReviewComment {
        let author = username(self.author);
        CodeReviewComment {
            id: self.id.to_string(),
            is_viewer: author
                .as_deref()
                .is_some_and(|author| viewer.is_some_and(|viewer| viewer.is_named(author))),
            author,
            body: self.body.unwrap_or_default(),
            created_at_ms: date::parse_ms(self.created_at.as_deref()),
            verdict: None,
        }
    }

    /// `None` for GitLab's own, or without a date.
    fn into_comment(self, request: &MergeRequestWire) -> Option<CodeComment> {
        if self.system == Some(true) {
            return None;
        }
        let page = web_url(request.web_url.as_deref());
        let (file_path, line) = self.position.map_or((None, None), |position| {
            (
                position.new_path.or(position.old_path),
                position.new_line.or(position.old_line),
            )
        });
        Some(CodeComment {
            id: format!("note.{}", self.id),
            pull_request_number: request.iid,
            author: username(self.author),
            body: excerpt(self.body.as_deref(), MAX_COMMENT_CHARS),
            file_path,
            line,
            created_at_ms: date::parse_ms(self.created_at.as_deref())?,
            web_url: page.map(|page| format!("{page}#note_{}", self.id)),
        })
    }
}

#[cfg(test)]
#[path = "pull_requests_tests.rs"]
mod tests;
