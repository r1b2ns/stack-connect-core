//! The threads of a pull request: its comments, on a line of the diff or on
//! all of it.

use serde::Deserialize;
use serde_json::{Map, Value};

use super::history::relative_path;
use super::{excerpt, is_same_id, name_of, Identity, MAX_COMMENT_CHARS};
use crate::providers::codehost::date;
use crate::providers::codehost::model::pull_requests::{
    CodeComment, CodePullRequest, CodeReviewComment, CodeReviewLinePosition, CodeReviewLineSide,
    CodeReviewThread, CodeReviewThreadKind,
};

/// On the threads Azure DevOps writes itself (a vote, a push).
const SYSTEM_THREAD: &str = "CodeReviewThreadType";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ThreadWire {
    id: i64,
    thread_context: Option<ContextWire>,
    comments: Option<Vec<CommentWire>>,
    is_deleted: Option<bool>,
    status: Option<String>,
    properties: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextWire {
    file_path: Option<String>,
    right_file_start: Option<LineWire>,
    left_file_start: Option<LineWire>,
}

#[derive(Deserialize)]
struct LineWire {
    line: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CommentWire {
    id: i64,
    author: Option<Identity>,
    content: Option<String>,
    published_date: Option<String>,
    comment_type: Option<String>,
    is_deleted: Option<bool>,
}

impl CommentWire {
    /// Written by a person, and still there.
    fn is_shown(&self) -> bool {
        self.is_deleted != Some(true)
            && self
                .comment_type
                .as_deref()
                .is_none_or(|kind| kind == "text")
    }

    pub(super) fn into_comment(self, thread: &str, viewer_id: Option<&str>) -> CodeReviewComment {
        let author_id = self.author.as_ref().and_then(|author| author.id.as_deref());
        CodeReviewComment {
            id: format!("{thread}.{}", self.id),
            is_viewer: is_same_id(author_id, viewer_id),
            author: name_of(self.author),
            body: self.content.unwrap_or_default(),
            created_at_ms: date::parse_ms(self.published_date.as_deref()),
            verdict: None,
        }
    }
}

impl ThreadWire {
    fn is_shown(&self) -> bool {
        let is_system = self
            .properties
            .as_ref()
            .is_some_and(|properties| properties.contains_key(SYSTEM_THREAD));
        self.is_deleted != Some(true) && !is_system
    }

    /// What people wrote in it, in order.
    fn shown_comments(self) -> Vec<CommentWire> {
        let mut comments = self.comments.unwrap_or_default();
        comments.retain(CommentWire::is_shown);
        comments.sort_by_key(|comment| comment.id);
        comments
    }

    /// `None` for one nobody wrote in.
    pub(super) fn into_thread(self, viewer_id: Option<&str>) -> Option<CodeReviewThread> {
        if !self.is_shown() {
            return None;
        }
        let id = self.id.to_string();
        let position = self.thread_context.as_ref().and_then(ContextWire::position);
        let is_resolved = match self.status.as_deref() {
            Some("fixed" | "wontFix" | "closed" | "byDesign") => Some(true),
            Some("active" | "pending") => Some(false),
            _ => None,
        };
        let comments: Vec<CodeReviewComment> = self
            .shown_comments()
            .into_iter()
            .map(|comment| comment.into_comment(&id, viewer_id))
            .collect();
        (!comments.is_empty()).then(|| CodeReviewThread {
            id,
            kind: if position.is_some() {
                CodeReviewThreadKind::Line
            } else {
                CodeReviewThreadKind::General
            },
            position,
            comments,
            is_resolved,
            is_outdated: false,
            can_reply: true,
        })
    }

    /// Its comments since `since_ms`, for a sync.
    pub(super) fn into_comments(
        self,
        pull_request: &CodePullRequest,
        since_ms: i64,
    ) -> Vec<CodeComment> {
        if !self.is_shown() {
            return Vec::new();
        }
        let thread = self.id;
        let context = self.thread_context.as_ref();
        let file_path = context.and_then(|context| relative_path(context.file_path.as_deref()));
        let line = context.and_then(|context| {
            context
                .right_file_start
                .as_ref()
                .or(context.left_file_start.as_ref())?
                .line
        });
        let number = pull_request.number;
        let web_url = pull_request
            .web_url
            .as_ref()
            .map(|page| format!("{page}?discussionId={thread}"));
        self.shown_comments()
            .into_iter()
            .filter_map(|comment| {
                let created_at_ms = date::parse_ms(comment.published_date.as_deref())
                    .filter(|created| *created >= since_ms)?;
                Some(CodeComment {
                    id: format!("thread.{number}.{thread}.{}", comment.id),
                    pull_request_number: number,
                    author: name_of(comment.author),
                    body: excerpt(comment.content.as_deref(), MAX_COMMENT_CHARS),
                    file_path: file_path.clone(),
                    line,
                    created_at_ms,
                    web_url: web_url.clone(),
                })
            })
            .collect()
    }
}

impl ContextWire {
    fn position(&self) -> Option<CodeReviewLinePosition> {
        let path = relative_path(self.file_path.as_deref())?;
        let line = |start: &Option<LineWire>| start.as_ref()?.line;
        let (new_line, old_line) = (line(&self.right_file_start), line(&self.left_file_start));
        let side = match (new_line, old_line) {
            (Some(_), _) => CodeReviewLineSide::New,
            (None, Some(_)) => CodeReviewLineSide::Old,
            (None, None) => return None,
        };
        Some(CodeReviewLinePosition {
            path,
            old_path: None,
            old_line: old_line.filter(|_| side == CodeReviewLineSide::Old),
            new_line,
            side,
        })
    }
}
