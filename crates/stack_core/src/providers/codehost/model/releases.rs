//! Releases and what creating one takes.

/// A file attached to a release.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeReleaseAsset {
    pub id: String,
    pub name: String,
    pub size_bytes: Option<i64>,
    pub download_count: Option<i64>,
    pub download_url: Option<String>,
    /// An archive of the source, made by the host.
    pub is_source_archive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeRelease {
    /// GitHub's numeric id; the tag on GitLab.
    pub id: String,
    pub tag_name: String,
    /// `None` when empty: the tag stands for it.
    pub name: Option<String>,
    /// Markdown.
    pub body: Option<String>,
    pub author: Option<String>,
    pub published_at_ms: Option<i64>,
    pub is_prerelease: bool,
    pub is_draft: bool,
    /// The newest published one that is not a prerelease.
    pub is_latest: bool,
    pub commit_sha: Option<String>,
    pub assets: Vec<CodeReleaseAsset>,
    pub web_url: Option<String>,
}

/// Marks the newest published release that is not a prerelease (`releases`
/// come newest first).
pub(crate) fn mark_latest(releases: &mut [CodeRelease]) {
    let latest = releases
        .iter()
        .position(|release| !release.is_draft && !release.is_prerelease);
    for (index, release) in releases.iter_mut().enumerate() {
        release.is_latest = Some(index) == latest;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeReleasePage {
    pub items: Vec<CodeRelease>,
    /// Asks for the next page; `None` on the last one. Opaque.
    pub next_cursor: Option<String>,
}

/// A release to create. The options are per host.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeReleaseDraft {
    pub tag_name: String,
    /// The branch or SHA a new tag is created from; `None` uses the existing
    /// tag.
    pub new_tag_target: Option<String>,
    pub name: String,
    /// Markdown.
    pub notes: String,
    /// GitHub.
    #[uniffi(default = false)]
    pub is_draft: bool,
    /// GitHub.
    #[uniffi(default = false)]
    pub is_prerelease: bool,
    /// GitHub. A draft or a prerelease is never the latest.
    #[uniffi(default = true)]
    pub make_latest: bool,
    /// GitLab: the new tag's message; `None` for a lightweight tag.
    #[uniffi(default = None)]
    pub tag_message: Option<String>,
    /// GitLab.
    #[uniffi(default = [])]
    pub milestones: Vec<String>,
    /// GitLab: a future date makes it an upcoming release.
    #[uniffi(default = None)]
    pub released_at_ms: Option<i64>,
    /// GitLab.
    #[uniffi(default = [])]
    pub links: Vec<CodeReleaseLink>,
}

/// A file link of a GitLab release.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeReleaseLink {
    pub name: String,
    pub url: String,
    pub kind: CodeReleaseLinkKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CodeReleaseLinkKind {
    Other,
    Package,
    Image,
    Runbook,
}

/// What notes are generated for.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeReleaseNotesRequest {
    pub tag_name: String,
    /// The branch a new tag is created from; `None` for an existing tag.
    pub target: Option<String>,
    pub previous_tag: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_latest_is_the_first_stable_one() {
        let release = |id: &str, is_draft, is_prerelease| CodeRelease {
            id: id.into(),
            tag_name: id.into(),
            name: None,
            body: None,
            author: None,
            published_at_ms: None,
            is_prerelease,
            is_draft,
            is_latest: true,
            commit_sha: None,
            assets: vec![],
            web_url: None,
        };
        let mut releases = vec![
            release("draft", true, false),
            release("beta", false, true),
            release("2", false, false),
            release("1", false, false),
        ];
        mark_latest(&mut releases);
        let latest: Vec<_> = releases.iter().map(|r| r.is_latest).collect();
        assert_eq!(latest, [false, false, true, false]);
    }
}
