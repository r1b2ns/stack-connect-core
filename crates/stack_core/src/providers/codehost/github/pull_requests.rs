//! Pull requests: lists, detail, files, reviews, comments and writing them.
//! Merging is in [`super::merge`].
//!
//! Writes take "Pull requests: Read and write" on a fine-grained token (and
//! "Contents: Read and write" to merge), `repo` on a classic one. REST does
//! not say whether a thread is resolved.

use std::collections::{HashMap, HashSet};

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};

use super::history::FileWire;
use super::{login, lossy, next_cursor, page_number, Account, GitHub, FULL_PAGE};
use crate::providers::codehost::areas::pull_requests::PullRequestsApi;
use crate::providers::codehost::concurrency::join_all;
use crate::providers::codehost::date;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::{segment, Refusals, MAX_PAGES};
use crate::providers::codehost::logic::diffs::code_file_diff;
use crate::providers::codehost::model::history::{CodeDiff, CodeFileChange, CodeFileChangePage};
use crate::providers::codehost::model::pipelines::{CodePipelineRun, CodePipelineStatus};
use crate::providers::codehost::model::pull_requests::{
    sort_threads, CodeComment, CodeMergeBlock, CodeMergeMethod, CodeMergeOptions, CodeMergeability,
    CodePullRequest, CodePullRequestClosure, CodePullRequestCount, CodePullRequestDetail,
    CodePullRequestState, CodeReviewComment, CodeReviewLinePosition, CodeReviewLineSide,
    CodeReviewSubmission, CodeReviewSubmissionVerdict, CodeReviewSummary, CodeReviewThread,
    CodeReviewThreadKind, CodeReviewVerdict, CodeReviewer,
};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::{count, non_blank, web_url, CodeHostUser};

/// Pages of 100 of reviews and comments.
const CONVERSATION_PAGES: usize = 5;
/// Pull requests of a list whose reviews are read, one call each.
const SUMMARY_LOOKUPS: usize = 10;
const CLOSED_PER_PAGE: &str = "30";
/// A comment in a list is cut to this many characters.
const MAX_COMMENT_CHARS: usize = 1_000;

#[async_trait::async_trait]
impl PullRequestsApi for GitHub {
    async fn open(&self, repository: &CodeHostRepository) -> Result<Vec<CodePullRequest>> {
        let query = [("state", "open"), ("per_page", FULL_PAGE)];
        let url = self.repository_url(repository, "/pulls", &query)?;
        let pulls: Vec<PullWire> = self.http.get_all(url, MAX_PAGES).await?;
        Ok(pulls.into_iter().map(Into::into).collect())
    }

    async fn open_count(&self, repository: &CodeHostRepository) -> Result<CodePullRequestCount> {
        let query = [("state", "open"), ("per_page", FULL_PAGE)];
        let url = self.repository_url(repository, "/pulls", &query)?;
        let answer = self.http.get(url).await?;
        let pulls: Vec<serde::de::IgnoredAny> = answer.json()?;
        Ok(CodePullRequestCount {
            count: count(pulls.len()),
            is_lower_bound: answer.has_next_page(),
        })
    }

    async fn recently_closed(
        &self,
        repository: &CodeHostRepository,
    ) -> Result<Vec<CodePullRequest>> {
        let url = self.repository_url(
            repository,
            "/pulls",
            &[
                ("state", "closed"),
                ("sort", "updated"),
                ("direction", "desc"),
                ("per_page", CLOSED_PER_PAGE),
            ],
        )?;
        let pulls: Vec<PullWire> = self.http.get_json(url).await?;
        Ok(pulls.into_iter().map(PullWire::into_closed).collect())
    }

    async fn detail(
        &self,
        repository: &CodeHostRepository,
        number: i64,
        viewer: Option<&CodeHostUser>,
    ) -> Result<CodePullRequestDetail> {
        let (pull, settings, reviews, viewer) = tokio::join!(
            self.pull(repository, number),
            self.merge_settings(repository),
            self.reviews(repository, number),
            self.viewer_or_current(viewer),
        );
        let pull = pull?;
        let reviewers = pull.reviewers(&reviews.unwrap_or_default(), viewer.as_ref());
        let mut runs = Vec::new();
        let mut can_bypass = false;
        // Why it is blocked, and whether the viewer may merge anyway: only
        // asked when it is, and never at the cost of the detail.
        if pull.mergeable_state.as_deref() == Some("blocked") {
            let head = pull.head.as_ref().and_then(|head| head.sha.clone());
            let head_runs = async {
                match head {
                    Some(head) => self
                        .runs_of_commit(repository, &head)
                        .await
                        .unwrap_or_default(),
                    None => Vec::new(),
                }
            };
            (runs, can_bypass) =
                tokio::join!(head_runs, self.viewer_can_bypass_rules(repository, number));
        }
        Ok(pull.into_detail(
            settings.unwrap_or_default(),
            &reviewers,
            runs,
            viewer.as_ref(),
            can_bypass,
        ))
    }

    async fn changed_files(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        cursor: Option<&str>,
    ) -> Result<CodeFileChangePage> {
        let page = page_number(cursor);
        let url = self.repository_url(
            repository,
            &format!("/pulls/{}/files", pull_request.number),
            &[("per_page", FULL_PAGE), ("page", &page.to_string())],
        )?;
        let answer = self.http.get(url).await?;
        let files: Vec<FileWire> = answer.json()?;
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
        let (pull, reviews, viewer) = tokio::join!(
            self.pull(repository, pull_request.number),
            self.reviews(repository, pull_request.number),
            self.viewer_or_current(viewer),
        );
        Ok(pull?.reviewers(&reviews?, viewer.as_ref()))
    }

    async fn conversation(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        viewer: Option<&CodeHostUser>,
    ) -> Result<Vec<CodeReviewThread>> {
        let number = pull_request.number;
        let issue_path = format!("/issues/{number}/comments");
        let line_path = format!("/pulls/{number}/comments");
        let (issue_comments, reviews, line_comments, viewer) = tokio::join!(
            self.comment_pages(repository, &issue_path),
            self.reviews(repository, number),
            self.comment_pages(repository, &line_path),
            self.viewer_or_current(viewer),
        );
        let issue_comments = match issue_comments {
            // A token that cannot read issues has no such comments.
            Err(CodeHostError::MissingScope) => Vec::new(),
            other => other?,
        };
        Ok(threads(
            lossy(issue_comments),
            &reviews?,
            lossy(line_comments?),
            viewer.as_ref(),
        ))
    }

    async fn checks(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
    ) -> Result<Vec<CodePipelineRun>> {
        let Some(head) = &pull_request.head_sha else {
            return Ok(Vec::new());
        };
        Ok(latest_per_workflow(
            self.runs_of_commit(repository, head).await?,
        ))
    }

    async fn review_summaries(
        &self,
        repository: &CodeHostRepository,
        pull_requests: &[CodePullRequest],
        viewer: Option<&CodeHostUser>,
    ) -> Result<Vec<CodeReviewSummary>> {
        if pull_requests.is_empty() {
            return Ok(Vec::new());
        }
        let viewer = self.viewer_or_current(viewer).await;
        let lookups = pull_requests.iter().take(SUMMARY_LOOKUPS).map(|pull| {
            let viewer = viewer.as_ref();
            async move {
                let reviews = self.reviews(repository, pull.number).await.ok()?;
                let reviewers = reviewers(
                    pull.author.as_deref(),
                    &pull.requested_reviewers,
                    &[],
                    &reviews,
                    viewer,
                );
                Some(CodeReviewSummary::of(pull.number, &reviewers, None))
            }
        });
        Ok(join_all(lookups).await.into_iter().flatten().collect())
    }

    /// Comments on the conversation (GitHub lists those of issues too) and on
    /// lines, one page of 100 of each.
    async fn comments_since(
        &self,
        repository: &CodeHostRepository,
        since_ms: i64,
        pull_requests: &[CodePullRequest],
    ) -> Result<Vec<CodeComment>> {
        let since = date::to_iso8601(since_ms);
        let query = [
            ("since", since.as_str()),
            ("sort", "updated"),
            ("direction", "desc"),
            ("per_page", FULL_PAGE),
        ];
        let issue_url = self.repository_url(repository, "/issues/comments", &query)?;
        let line_url = self.repository_url(repository, "/pulls/comments", &query)?;
        let (issue_comments, line_comments) = tokio::join!(
            self.http.get_json::<Vec<Value>>(issue_url),
            self.http.get_json::<Vec<Value>>(line_url),
        );
        let issue_comments = match issue_comments {
            Err(CodeHostError::MissingScope) => Vec::new(),
            other => other?,
        };
        let known: HashSet<i64> = pull_requests.iter().map(|pull| pull.number).collect();
        let mut comments: Vec<CodeComment> = lossy::<CommentWire>(issue_comments)
            .into_iter()
            .filter_map(|comment| {
                let number = comment.conversation_pull_request(&known)?;
                comment.into_comment("issue", number)
            })
            .chain(
                lossy::<CommentWire>(line_comments?)
                    .into_iter()
                    .filter_map(|comment| {
                        let number = comment.line_pull_request()?;
                        comment.into_comment("review", number)
                    }),
            )
            // GitHub filters by update.
            .filter(|comment| comment.created_at_ms >= since_ms)
            .collect();
        comments.sort_by(|a, b| (b.created_at_ms, &b.id).cmp(&(a.created_at_ms, &a.id)));
        Ok(comments)
    }

    async fn submit_review(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        submission: &CodeReviewSubmission,
    ) -> Result<()> {
        let comments = submission
            .comments
            .iter()
            .map(|comment| {
                Ok(json!({
                    "path": comment.position.path,
                    "body": comment.body,
                    "line": line_of(&comment.position)?,
                    "side": side(comment.position.side),
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        let event = match submission.verdict {
            CodeReviewSubmissionVerdict::Comment => "COMMENT",
            CodeReviewSubmissionVerdict::Approve
            | CodeReviewSubmissionVerdict::ApproveWithSuggestions => "APPROVE",
            CodeReviewSubmissionVerdict::RequestChanges
            | CodeReviewSubmissionVerdict::WaitForAuthor => "REQUEST_CHANGES",
        };
        let mut body = json!({ "event": event, "comments": comments });
        if let Some(head) = &pull_request.head_sha {
            body["commit_id"] = head.as_str().into();
        }
        if let Some(summary) = non_blank(Some(&submission.summary)) {
            body["body"] = summary.into();
        }
        let path = format!("/pulls/{}/reviews", pull_request.number);
        self.post(repository, &path, &body).await?;
        Ok(())
    }

    async fn add_line_comment(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        position: &CodeReviewLinePosition,
        body: &str,
    ) -> Result<CodeReviewThread> {
        let head = pull_request.head_sha.as_deref().ok_or_else(|| {
            CodeHostError::invalid_argument("the pull request has no head commit")
        })?;
        let payload = json!({
            "body": body,
            "commit_id": head,
            "path": position.path,
            "line": line_of(position)?,
            "side": side(position.side),
        });
        let path = format!("/pulls/{}/comments", pull_request.number);
        let comment: CommentWire = self.post(repository, &path, &payload).await?.json()?;
        Ok(CodeReviewThread {
            id: comment.id.to_string(),
            kind: CodeReviewThreadKind::Line,
            position: comment.position().or_else(|| Some(position.clone())),
            comments: vec![comment.into_review_comment("", true)],
            is_resolved: None,
            is_outdated: false,
            can_reply: true,
        })
    }

    async fn reply(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        thread: &CodeReviewThread,
        body: &str,
    ) -> Result<CodeReviewComment> {
        if thread.kind != CodeReviewThreadKind::Line || !thread.can_reply {
            return self.add_comment(repository, pull_request, body).await;
        }
        let path = format!(
            "/pulls/{}/comments/{}/replies",
            pull_request.number,
            segment(&thread.id)
        );
        let comment: CommentWire = self
            .post(repository, &path, &json!({ "body": body }))
            .await?
            .json()?;
        Ok(comment.into_review_comment("", true))
    }

    async fn add_comment(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        body: &str,
    ) -> Result<CodeReviewComment> {
        let path = format!("/issues/{}/comments", pull_request.number);
        let comment: CommentWire = self
            .post(repository, &path, &json!({ "body": body }))
            .await?
            .json()?;
        Ok(comment.into_review_comment("issue.", true))
    }

    async fn merge(
        &self,
        repository: &CodeHostRepository,
        pull_request: &CodePullRequestDetail,
        options: &CodeMergeOptions,
    ) -> Result<()> {
        self.merge_pull_request(repository, pull_request, options)
            .await
    }
}

impl GitHub {
    async fn pull(&self, repository: &CodeHostRepository, number: i64) -> Result<PullDetailWire> {
        let url = self.repository_url(repository, &format!("/pulls/{number}"), &[])?;
        self.http.get_json(url).await
    }

    /// Oldest first.
    async fn reviews(
        &self,
        repository: &CodeHostRepository,
        number: i64,
    ) -> Result<Vec<ReviewWire>> {
        let pages = self
            .comment_pages(repository, &format!("/pulls/{number}/reviews"))
            .await?;
        Ok(lossy(pages))
    }

    async fn comment_pages(
        &self,
        repository: &CodeHostRepository,
        path: &str,
    ) -> Result<Vec<Value>> {
        let url = self.repository_url(repository, path, &[("per_page", FULL_PAGE)])?;
        self.http.get_all(url, CONVERSATION_PAGES).await
    }

    /// `None` when it cannot be read: every method is then offered.
    async fn merge_settings(&self, repository: &CodeHostRepository) -> Option<MergeSettingsWire> {
        let url = self.repository_url(repository, "", &[]).ok()?;
        self.http.get_json(url).await.ok()
    }

    async fn post(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        body: &Value,
    ) -> Result<super::Answer> {
        let url = self.repository_url(repository, path, &[])?;
        self.http
            .write(Method::POST, url, Some(body), Refusals::default())
            .await
    }
}

fn line_of(position: &CodeReviewLinePosition) -> Result<u32> {
    position
        .line()
        .ok_or_else(|| CodeHostError::invalid_argument("a comment has no line on its side"))
}

fn side(side: CodeReviewLineSide) -> &'static str {
    match side {
        CodeReviewLineSide::Old => "LEFT",
        CodeReviewLineSide::New => "RIGHT",
    }
}

/// The latest run of each workflow, latest first.
fn latest_per_workflow(runs: Vec<CodePipelineRun>) -> Vec<CodePipelineRun> {
    let mut runs = runs;
    runs.sort_by_key(|run| std::cmp::Reverse(run.started_at_ms));
    let mut seen = HashSet::new();
    runs.retain(|run| {
        let workflow = run.workflow_id.as_ref().or(run.name.as_ref());
        seen.insert(workflow.unwrap_or(&run.id).clone())
    });
    runs
}

/// The number right after the last `marker` of `url` ("…/pull/42#…" is 42).
fn number_after(marker: &str, url: Option<&str>) -> Option<i64> {
    let (_, rest) = url?.rsplit_once(marker)?;
    let end = rest
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// `mergeable_state` as what blocks it. GitHub says "blocked" without why, and
/// the branch rules are not readable with these scopes: the runs of the head
/// and the reviews tell. Unknown (still being computed) lets the merge decide.
fn mergeability(
    pull: &PullDetailWire,
    state: CodePullRequestState,
    reviewers: &[CodeReviewer],
    runs: Vec<CodePipelineRun>,
) -> CodeMergeability {
    let blocked = |block| CodeMergeability::blocked(vec![block]);
    if matches!(
        state,
        CodePullRequestState::Merged | CodePullRequestState::Closed
    ) {
        return blocked(CodeMergeBlock::NotOpen);
    }
    let has_conflicts = pull.mergeable == Some(false);
    match pull.mergeable_state.as_deref() {
        Some("dirty") => blocked(CodeMergeBlock::Conflicts),
        Some("draft") => blocked(CodeMergeBlock::Draft),
        Some("behind") => blocked(CodeMergeBlock::BehindTarget),
        Some("blocked") => {
            let runs = latest_per_workflow(runs);
            let mut blocks = Vec::new();
            if runs
                .iter()
                .any(|run| run.status == CodePipelineStatus::Failed)
            {
                blocks.push(CodeMergeBlock::ChecksFailing);
            } else if runs.iter().any(|run| run.status.is_live()) {
                blocks.push(CodeMergeBlock::ChecksPending);
            }
            let has = |verdict| {
                reviewers
                    .iter()
                    .any(|reviewer| !reviewer.is_team && reviewer.verdict == verdict)
            };
            if has(CodeReviewVerdict::ChangesRequested) {
                blocks.push(CodeMergeBlock::ChangesRequested);
            } else if !has(CodeReviewVerdict::Approved) {
                blocks.push(CodeMergeBlock::ApprovalsMissing { missing: None });
            }
            if blocks.is_empty() {
                blocks.push(CodeMergeBlock::Other {
                    code: Some("blocked".to_string()),
                });
            }
            CodeMergeability::blocked(blocks)
        }
        _ if has_conflicts => blocked(CodeMergeBlock::Conflicts),
        Some("clean" | "unstable" | "has_hooks") => CodeMergeability::mergeable(),
        _ => CodeMergeability::unknown(),
    }
}

/// The latest verdict of each reviewer: an approval or a change request stands
/// until a later one or its dismissal, a comment only counts without one, and
/// someone asked again is pending. The author's own reviews do not count. The
/// viewer comes first, then by first review, then those only asked, then teams.
fn reviewers(
    author: Option<&str>,
    requested: &[String],
    teams: &[TeamWire],
    reviews: &[ReviewWire],
    viewer: Option<&CodeHostUser>,
) -> Vec<CodeReviewer> {
    let mut sorted: Vec<&ReviewWire> = reviews.iter().collect();
    sorted.sort_by_key(|review| date::parse_ms(review.submitted_at.as_deref()));

    let mut people: Vec<(String, CodeReviewVerdict)> = Vec::new();
    let is_same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
    for review in sorted {
        let Some(login) = review.login() else {
            continue;
        };
        if author.is_some_and(|author| is_same(author, login)) {
            continue;
        }
        let verdict = match review.state.as_deref() {
            Some("APPROVED") => CodeReviewVerdict::Approved,
            Some("CHANGES_REQUESTED") => CodeReviewVerdict::ChangesRequested,
            Some("DISMISSED" | "COMMENTED") => CodeReviewVerdict::Commented,
            _ => continue,
        };
        match people.iter_mut().find(|(known, _)| is_same(known, login)) {
            None => people.push((login.to_string(), verdict)),
            Some(_) if review.state.as_deref() == Some("COMMENTED") => {}
            Some((_, current)) => *current = verdict,
        }
    }
    for login in requested {
        match people.iter_mut().find(|(known, _)| is_same(known, login)) {
            None => people.push((login.clone(), CodeReviewVerdict::Pending)),
            Some((_, current)) => *current = CodeReviewVerdict::Pending,
        }
    }

    let mut reviewers: Vec<CodeReviewer> = people
        .into_iter()
        .map(|(login, verdict)| CodeReviewer {
            id: login.clone(),
            is_viewer: viewer.is_some_and(|viewer| viewer.is_named(&login)),
            login: Some(login),
            display_name: None,
            verdict,
            is_required: false,
            is_team: false,
        })
        .collect();
    reviewers.sort_by_key(|reviewer| !reviewer.is_viewer);
    reviewers.extend(teams.iter().map(|team| {
        let name = team.slug.as_ref().or(team.name.as_ref());
        CodeReviewer {
            id: format!("team:{}", name.map_or("", String::as_str)),
            login: team.slug.clone(),
            display_name: team.name.clone(),
            verdict: CodeReviewVerdict::Pending,
            is_required: false,
            is_viewer: false,
            is_team: true,
        }
    }));
    reviewers
}

/// The conversation as threads: each comment on the pull request, each review
/// with a summary, and the comments on lines grouped by the one they answer.
fn threads(
    issue_comments: Vec<CommentWire>,
    reviews: &[ReviewWire],
    line_comments: Vec<CommentWire>,
    viewer: Option<&CodeHostUser>,
) -> Vec<CodeReviewThread> {
    let is_viewer = |login: Option<&str>| {
        login.is_some_and(|login| viewer.is_some_and(|viewer| viewer.is_named(login)))
    };
    let single = |kind, comment: CodeReviewComment| CodeReviewThread {
        id: comment.id.clone(),
        kind,
        position: None,
        comments: vec![comment],
        is_resolved: None,
        is_outdated: false,
        can_reply: false,
    };

    let mut threads: Vec<CodeReviewThread> = issue_comments
        .into_iter()
        .map(|comment| {
            let is_viewer = is_viewer(comment.login());
            single(
                CodeReviewThreadKind::General,
                comment.into_review_comment("issue.", is_viewer),
            )
        })
        .collect();
    threads.extend(reviews.iter().filter_map(|review| {
        let body = non_blank(review.body.as_deref())
            .filter(|_| review.state.as_deref() != Some("PENDING"))?;
        Some(single(
            CodeReviewThreadKind::Review,
            CodeReviewComment {
                id: format!("review.{}", review.id),
                author: review.login().map(str::to_string),
                body,
                created_at_ms: date::parse_ms(review.submitted_at.as_deref()),
                verdict: match review.state.as_deref() {
                    Some("APPROVED") => Some(CodeReviewVerdict::Approved),
                    Some("CHANGES_REQUESTED") => Some(CodeReviewVerdict::ChangesRequested),
                    Some("COMMENTED") => Some(CodeReviewVerdict::Commented),
                    _ => None,
                },
                is_viewer: is_viewer(review.login()),
            },
        ))
    }));

    for mut group in group_by_root(line_comments) {
        group
            .comments
            .sort_by_key(|comment| (date::parse_ms(comment.created_at.as_deref()), comment.id));
        let root = group
            .comments
            .iter()
            .find(|comment| comment.id == group.root)
            .or(group.comments.first());
        let Some(root) = root else { continue };
        threads.push(CodeReviewThread {
            id: root.id.to_string(),
            kind: CodeReviewThreadKind::Line,
            position: root.position(),
            is_resolved: None,
            is_outdated: root.line.is_none(),
            can_reply: true,
            comments: group
                .comments
                .into_iter()
                .map(|comment| {
                    let is_viewer = is_viewer(comment.login());
                    comment.into_review_comment("", is_viewer)
                })
                .collect(),
        });
    }
    sort_threads(&mut threads);
    threads
}

struct LineThread {
    /// The id of the first comment, which may be gone.
    root: i64,
    comments: Vec<CommentWire>,
}

/// Comments by the one that started their thread, in order of appearance.
fn group_by_root(comments: Vec<CommentWire>) -> Vec<LineThread> {
    let parents: HashMap<i64, Option<i64>> = comments
        .iter()
        .map(|comment| (comment.id, comment.in_reply_to_id))
        .collect();
    let root_of = |id: i64| {
        let mut root = id;
        // Bounded: a loop in what the host sends must not hang.
        for _ in 0..parents.len() {
            match parents.get(&root) {
                Some(Some(parent)) => root = *parent,
                _ => break,
            }
        }
        root
    };
    let mut groups: Vec<LineThread> = Vec::new();
    let mut index: HashMap<i64, usize> = HashMap::new();
    for comment in comments {
        let root = root_of(comment.id);
        let at = *index.entry(root).or_insert_with(|| {
            groups.push(LineThread {
                root,
                comments: Vec::new(),
            });
            groups.len() - 1
        });
        if let Some(group) = groups.get_mut(at) {
            group.comments.push(comment);
        }
    }
    groups
}

// MARK: - Wire types

#[derive(Deserialize)]
struct RefWire {
    #[serde(rename = "ref")]
    name: Option<String>,
    sha: Option<String>,
    repo: Option<RefRepositoryWire>,
}

#[derive(Deserialize)]
struct RefRepositoryWire {
    full_name: Option<String>,
}

/// A pull request of a list.
#[derive(Deserialize)]
struct PullWire {
    number: i64,
    title: String,
    user: Option<Account>,
    created_at: Option<String>,
    html_url: Option<String>,
    draft: Option<bool>,
    head: Option<RefWire>,
    base: Option<RefWire>,
    requested_reviewers: Option<Vec<Account>>,
    merged_at: Option<String>,
    closed_at: Option<String>,
}

impl PullWire {
    fn into_closed(self) -> CodePullRequest {
        let closure = match self.merged_at {
            Some(_) => CodePullRequestClosure::Merged,
            None => CodePullRequestClosure::Closed,
        };
        let closed_at = self.merged_at.as_deref().or(self.closed_at.as_deref());
        CodePullRequest {
            closed_at_ms: date::parse_ms(closed_at),
            closure: Some(closure),
            requested_reviewers: Vec::new(),
            ..self.into()
        }
    }
}

impl From<PullWire> for CodePullRequest {
    fn from(wire: PullWire) -> Self {
        let (source_branch, head_sha) =
            wire.head.map_or((None, None), |head| (head.name, head.sha));
        Self {
            number: wire.number,
            title: wire.title,
            author: login(wire.user),
            created_at_ms: date::parse_ms(wire.created_at.as_deref()),
            web_url: web_url(wire.html_url.as_deref()),
            is_draft: wire.draft.unwrap_or(false),
            source_branch,
            target_branch: wire.base.and_then(|base| base.name),
            // The teams asked are left out.
            requested_reviewers: wire
                .requested_reviewers
                .unwrap_or_default()
                .into_iter()
                .filter_map(|account| account.login)
                .collect(),
            head_sha,
            closure: None,
            closed_at_ms: None,
        }
    }
}

#[derive(Deserialize)]
struct TeamWire {
    slug: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct PullDetailWire {
    number: i64,
    title: String,
    body: Option<String>,
    user: Option<Account>,
    state: Option<String>,
    draft: Option<bool>,
    merged: Option<bool>,
    merged_at: Option<String>,
    head: Option<RefWire>,
    base: Option<RefWire>,
    created_at: Option<String>,
    html_url: Option<String>,
    /// `None` while GitHub computes it.
    mergeable: Option<bool>,
    mergeable_state: Option<String>,
    additions: Option<u32>,
    deletions: Option<u32>,
    changed_files: Option<u32>,
    requested_reviewers: Option<Vec<Account>>,
    requested_teams: Option<Vec<TeamWire>>,
}

impl PullDetailWire {
    fn author(&self) -> Option<&str> {
        self.user.as_ref()?.login.as_deref()
    }

    fn reviewers(
        &self,
        reviews: &[ReviewWire],
        viewer: Option<&CodeHostUser>,
    ) -> Vec<CodeReviewer> {
        let requested: Vec<String> = self
            .requested_reviewers
            .iter()
            .flatten()
            .filter_map(|account| account.login.clone())
            .collect();
        reviewers(
            self.author(),
            &requested,
            self.requested_teams.as_deref().unwrap_or_default(),
            reviews,
            viewer,
        )
    }

    fn state(&self) -> CodePullRequestState {
        if self.merged == Some(true) || self.merged_at.is_some() {
            CodePullRequestState::Merged
        } else if self.state.as_deref() == Some("closed") {
            CodePullRequestState::Closed
        } else if self.draft == Some(true) {
            CodePullRequestState::Draft
        } else {
            CodePullRequestState::Open
        }
    }

    fn into_detail(
        self,
        settings: MergeSettingsWire,
        reviewers: &[CodeReviewer],
        runs: Vec<CodePipelineRun>,
        viewer: Option<&CodeHostUser>,
        viewer_can_bypass_rules: bool,
    ) -> CodePullRequestDetail {
        let state = self.state();
        let methods = settings.allowed_methods();
        let repository = |side: &Option<RefWire>| side.as_ref()?.repo.as_ref()?.full_name.clone();
        let is_from_fork = matches!(
            (repository(&self.head), repository(&self.base)),
            (Some(head), Some(base)) if head != base
        );
        let mergeability = mergeability(&self, state, reviewers, runs);
        let is_viewer_author = self
            .author()
            .is_some_and(|author| viewer.is_some_and(|viewer| viewer.is_named(author)));
        let (source_branch, head_sha) =
            self.head.map_or((None, None), |head| (head.name, head.sha));
        let (target_branch, base_sha) =
            self.base.map_or((None, None), |base| (base.name, base.sha));
        CodePullRequestDetail {
            number: self.number,
            title: self.title,
            body: self.body.unwrap_or_default(),
            author: login(self.user),
            author_display_name: None,
            state,
            source_branch: source_branch.unwrap_or_default(),
            target_branch: target_branch.unwrap_or_default(),
            head_sha,
            base_sha,
            start_sha: None,
            latest_iteration_id: None,
            created_at_ms: date::parse_ms(self.created_at.as_deref()),
            web_url: web_url(self.html_url.as_deref()),
            is_viewer_author,
            mergeability,
            default_merge_method: methods.first().copied(),
            allowed_merge_methods: methods,
            deletes_source_branch_by_default: settings.delete_branch_on_merge.unwrap_or(false),
            changed_files_count: self.changed_files,
            additions: self.additions,
            deletions: self.deletions,
            is_from_fork,
            viewer_can_bypass_rules,
        }
    }
}

/// How the repository merges.
#[derive(Default, Deserialize)]
struct MergeSettingsWire {
    allow_merge_commit: Option<bool>,
    allow_squash_merge: Option<bool>,
    allow_rebase_merge: Option<bool>,
    delete_branch_on_merge: Option<bool>,
}

impl MergeSettingsWire {
    /// What is not said is allowed (the token may not see it), and so is
    /// everything when nothing is: the merge decides.
    fn allowed_methods(&self) -> Vec<CodeMergeMethod> {
        let all = [
            (self.allow_merge_commit, CodeMergeMethod::Merge),
            (self.allow_squash_merge, CodeMergeMethod::Squash),
            (self.allow_rebase_merge, CodeMergeMethod::Rebase),
        ];
        let allowed: Vec<_> = all
            .into_iter()
            .filter(|(is_allowed, _)| *is_allowed != Some(false))
            .map(|(_, method)| method)
            .collect();
        if allowed.is_empty() {
            return all.into_iter().map(|(_, method)| method).collect();
        }
        allowed
    }
}

#[derive(Deserialize)]
struct ReviewWire {
    id: i64,
    user: Option<Account>,
    state: Option<String>,
    body: Option<String>,
    submitted_at: Option<String>,
}

impl ReviewWire {
    fn login(&self) -> Option<&str> {
        self.user.as_ref()?.login.as_deref()
    }
}

/// A comment, on the conversation or on a line.
#[derive(Deserialize)]
struct CommentWire {
    id: i64,
    user: Option<Account>,
    body: Option<String>,
    html_url: Option<String>,
    issue_url: Option<String>,
    pull_request_url: Option<String>,
    path: Option<String>,
    /// `None` once the line is gone from the diff.
    line: Option<u32>,
    original_line: Option<u32>,
    side: Option<String>,
    in_reply_to_id: Option<i64>,
    created_at: Option<String>,
}

impl CommentWire {
    fn login(&self) -> Option<&str> {
        self.user.as_ref()?.login.as_deref()
    }

    /// The pull request of a comment on a conversation: from its page, else
    /// its issue when that number is a known pull request. `None` for an
    /// issue's.
    fn conversation_pull_request(&self, known: &HashSet<i64>) -> Option<i64> {
        number_after("/pull/", self.html_url.as_deref()).or_else(|| {
            number_after("/issues/", self.issue_url.as_deref())
                .filter(|number| known.contains(number))
        })
    }

    fn line_pull_request(&self) -> Option<i64> {
        number_after("/pulls/", self.pull_request_url.as_deref())
            .or_else(|| number_after("/pull/", self.html_url.as_deref()))
    }

    /// `None` without a date.
    fn into_comment(self, kind: &str, pull_request_number: i64) -> Option<CodeComment> {
        Some(CodeComment {
            id: format!("{kind}.{}", self.id),
            pull_request_number,
            created_at_ms: date::parse_ms(self.created_at.as_deref())?,
            author: login(self.user),
            body: excerpt(self.body.as_deref(), MAX_COMMENT_CHARS),
            file_path: self.path,
            line: self.line.or(self.original_line),
            web_url: web_url(self.html_url.as_deref()),
        })
    }

    fn into_review_comment(self, id_prefix: &str, is_viewer: bool) -> CodeReviewComment {
        CodeReviewComment {
            id: format!("{id_prefix}{}", self.id),
            created_at_ms: date::parse_ms(self.created_at.as_deref()),
            author: login(self.user),
            body: self.body.unwrap_or_default(),
            verdict: None,
            is_viewer,
        }
    }

    /// Where it sits now, or sat before the line changed.
    fn position(&self) -> Option<CodeReviewLinePosition> {
        let line = self.line.or(self.original_line);
        let is_old = self.side.as_deref() == Some("LEFT");
        Some(CodeReviewLinePosition {
            path: self.path.clone()?,
            old_path: None,
            old_line: line.filter(|_| is_old),
            new_line: line.filter(|_| !is_old),
            side: if is_old {
                CodeReviewLineSide::Old
            } else {
                CodeReviewLineSide::New
            },
        })
    }
}

/// The start of a comment, trimmed: at most `max` characters, then "…".
pub(super) fn excerpt(body: Option<&str>, max: usize) -> String {
    let body = body.unwrap_or_default().trim();
    match body.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", body[..end].trim_end()),
        None => body.to_string(),
    }
}

#[cfg(test)]
#[path = "pull_requests_tests.rs"]
mod tests;
