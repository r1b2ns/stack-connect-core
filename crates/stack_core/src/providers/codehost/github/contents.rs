//! Directories, files and the README, through the contents API.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use reqwest::Url;
use serde::Deserialize;

use super::{segments, GitHub};
use crate::providers::codehost::areas::contents::ContentsApi;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::model::content::{
    sort_entries, CodeFileBody, CodeFileContent, CodeReadme, CodeTreeEntry, CodeTreeEntryKind,
    MAX_FILE_BYTES,
};
use crate::providers::codehost::model::history::CodeRef;
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::web_url;

#[async_trait::async_trait]
impl ContentsApi for GitHub {
    async fn directory(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &CodeRef,
    ) -> Result<Vec<CodeTreeEntry>> {
        let url = self.contents_url(repository, path, &reference.name)?;
        let items: Vec<ContentWire> = self.http.get_json(url).await?;
        let mut entries: Vec<CodeTreeEntry> =
            items.into_iter().filter_map(ContentWire::entry).collect();
        sort_entries(&mut entries);
        Ok(entries)
    }

    async fn file(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &CodeRef,
    ) -> Result<CodeFileContent> {
        let item = self.content(repository, path, &reference.name).await?;
        let is_too_large = item
            .size
            .is_some_and(|size| usize::try_from(size).unwrap_or(usize::MAX) > MAX_FILE_BYTES);
        let body = match item.bytes() {
            _ if is_too_large => CodeFileBody::TooLarge,
            Some(bytes) => CodeFileBody::of(bytes),
            // Over 1 MB GitHub sends no content (`"encoding": "none"`).
            None if item.size == Some(0) => CodeFileBody::Text {
                text: String::new(),
            },
            None => CodeFileBody::TooLarge,
        };
        Ok(CodeFileContent {
            path: normalized(item.path.as_deref().unwrap_or(path)),
            body,
            web_url: web_url(item.html_url.as_deref()),
        })
    }

    async fn file_bytes(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &CodeRef,
    ) -> Result<Vec<u8>> {
        self.content(repository, path, &reference.name)
            .await?
            .bytes()
            .ok_or_else(|| CodeHostError::invalid_response("the file came without its content"))
    }

    async fn readme(
        &self,
        repository: &CodeHostRepository,
        reference: Option<&CodeRef>,
    ) -> Result<Option<CodeReadme>> {
        let query: Vec<(&str, &str)> = reference
            .map(|reference| ("ref", reference.name.as_str()))
            .into_iter()
            .collect();
        let url = self.repository_url(repository, "/readme", &query)?;
        let item: ContentWire = match self.http.get_json(url).await {
            Ok(item) => item,
            Err(CodeHostError::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(item.text().map(|text| {
            CodeReadme::new(
                item.path.unwrap_or_else(|| "README.md".to_string()),
                text,
                web_url(item.html_url.as_deref()),
            )
        }))
    }
}

impl GitHub {
    /// The file at `path` at `reference` (a branch, a tag or a commit).
    pub(super) async fn content(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &str,
    ) -> Result<ContentWire> {
        self.http
            .get_json(self.contents_url(repository, path, reference)?)
            .await
    }

    fn contents_url(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &str,
    ) -> Result<Url> {
        let path = match segments(path) {
            path if path.is_empty() => "/contents".to_string(),
            path => format!("/contents/{path}"),
        };
        self.repository_url(repository, &path, &[("ref", reference)])
    }
}

fn normalized(path: &str) -> String {
    path.trim_matches('/').to_string()
}

/// An entry of a directory, or a file with its content.
#[derive(Deserialize)]
pub(super) struct ContentWire {
    name: Option<String>,
    path: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    size: Option<i64>,
    html_url: Option<String>,
    content: Option<String>,
    encoding: Option<String>,
}

impl ContentWire {
    /// The decoded content; `None` when GitHub left it out.
    fn bytes(&self) -> Option<Vec<u8>> {
        if self.encoding.as_deref() != Some("base64") {
            return None;
        }
        // In lines of 60 characters.
        let compact: String = self
            .content
            .as_ref()?
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        STANDARD.decode(compact).ok()
    }

    pub(super) fn text(&self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }

    fn entry(self) -> Option<CodeTreeEntry> {
        let path = normalized(self.path.as_deref()?);
        if path.is_empty() {
            return None;
        }
        let kind = match self.kind.as_deref() {
            Some("dir") => CodeTreeEntryKind::Directory,
            Some("symlink") => CodeTreeEntryKind::Symlink,
            Some("submodule") => CodeTreeEntryKind::Submodule,
            _ => CodeTreeEntryKind::File,
        };
        let name = self
            .name
            .unwrap_or_else(|| path.rsplit('/').next().unwrap_or_default().to_string());
        Some(CodeTreeEntry {
            name,
            path,
            size_bytes: self.size.filter(|_| kind == CodeTreeEntryKind::File),
            kind,
            web_url: web_url(self.html_url.as_deref()),
        })
    }
}

#[cfg(test)]
#[path = "contents_tests.rs"]
mod tests;
