//! Directories, files and the README.

use serde::Deserialize;

use super::{page_url, GitLab, FULL_PAGE};
use crate::providers::codehost::areas::contents::ContentsApi;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::http::segment;
use crate::providers::codehost::model::content::{
    sort_entries, CodeFileBody, CodeFileContent, CodeReadme, CodeTreeEntry, CodeTreeEntryKind,
};
use crate::providers::codehost::model::history::CodeRef;
use crate::providers::codehost::model::repository::CodeHostRepository;

/// Pages of 100 of one directory.
const TREE_PAGES: usize = 10;
/// The mode git gives a symbolic link.
const SYMLINK_MODE: &str = "120000";
/// Only this one is read: GitLab has no call that finds the README.
const README_PATH: &str = "README.md";

#[async_trait::async_trait]
impl ContentsApi for GitLab {
    async fn directory(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &CodeRef,
    ) -> Result<Vec<CodeTreeEntry>> {
        let path = path.trim_matches('/');
        let mut query = vec![("ref", reference.name.as_str()), ("per_page", FULL_PAGE)];
        if !path.is_empty() {
            query.push(("path", path));
        }
        let url = self.project_url(repository, "/repository/tree", &query)?;
        let items: Vec<TreeWire> = self.http.get_all(url, TREE_PAGES).await?;
        let web = repository.web_url.as_deref();
        let mut entries: Vec<CodeTreeEntry> = items
            .into_iter()
            .filter_map(|item| item.entry(web, &reference.name))
            .collect();
        sort_entries(&mut entries);
        Ok(entries)
    }

    async fn file(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &CodeRef,
    ) -> Result<CodeFileContent> {
        let path = path.trim_matches('/');
        let bytes = self.raw_file(repository, path, &reference.name).await?;
        Ok(CodeFileContent {
            path: path.to_string(),
            body: CodeFileBody::of(bytes),
            web_url: file_page(repository.web_url.as_deref(), "blob", &reference.name, path),
        })
    }

    async fn file_bytes(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &CodeRef,
    ) -> Result<Vec<u8>> {
        self.raw_file(repository, path.trim_matches('/'), &reference.name)
            .await
    }

    async fn readme(
        &self,
        repository: &CodeHostRepository,
        reference: Option<&CodeRef>,
    ) -> Result<Option<CodeReadme>> {
        let reference = reference
            .map(|reference| reference.name.as_str())
            .or(repository.default_branch.as_deref())
            .unwrap_or("HEAD");
        let bytes = match self.raw_file(repository, README_PATH, reference).await {
            Err(CodeHostError::NotFound) => return Ok(None),
            other => other?,
        };
        Ok(String::from_utf8(bytes).ok().map(|text| {
            let page = file_page(
                repository.web_url.as_deref(),
                "blob",
                reference,
                README_PATH,
            );
            CodeReadme::new(README_PATH.to_string(), text, page)
        }))
    }
}

impl GitLab {
    /// The file at `path` at `reference` (a branch, a tag or a commit).
    async fn raw_file(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &str,
    ) -> Result<Vec<u8>> {
        let path = format!("/repository/files/{}/raw", segment(path));
        let url = self.project_url(repository, &path, &[("ref", reference)])?;
        Ok(self.http.get(url).await?.body)
    }
}

/// `…/-/tree/main/docs` for a directory, `…/-/blob/main/docs/a.md` for a file.
fn file_page(web: Option<&str>, view: &str, reference: &str, path: &str) -> Option<String> {
    page_url(web, &format!("-/{view}/{reference}/{path}"))
}

#[derive(Deserialize)]
struct TreeWire {
    name: Option<String>,
    path: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    mode: Option<String>,
}

impl TreeWire {
    fn entry(self, web: Option<&str>, reference: &str) -> Option<CodeTreeEntry> {
        let path = self.path?.trim_matches('/').to_string();
        if path.is_empty() {
            return None;
        }
        let kind = match self.kind.as_deref() {
            Some("tree") => CodeTreeEntryKind::Directory,
            Some("commit") => CodeTreeEntryKind::Submodule,
            _ if self.mode.as_deref() == Some(SYMLINK_MODE) => CodeTreeEntryKind::Symlink,
            _ => CodeTreeEntryKind::File,
        };
        let view = if kind == CodeTreeEntryKind::Directory {
            "tree"
        } else {
            "blob"
        };
        Some(CodeTreeEntry {
            name: self
                .name
                .unwrap_or_else(|| path.rsplit('/').next().unwrap_or_default().to_string()),
            web_url: file_page(web, view, reference, &path),
            path,
            kind,
            size_bytes: None,
        })
    }
}

#[cfg(test)]
#[path = "contents_tests.rs"]
mod tests;
