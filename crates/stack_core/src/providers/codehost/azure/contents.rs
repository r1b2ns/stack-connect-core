//! Directories, files and the README.

use serde::Deserialize;

use super::history::relative_path;
use super::{query_value, version_type, web_version, AzureDevOps};
use crate::providers::codehost::areas::contents::ContentsApi;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::model::content::{
    sort_entries, CodeFileBody, CodeFileContent, CodeReadme, CodeTreeEntry, CodeTreeEntryKind,
};
use crate::providers::codehost::model::history::{CodeRef, CodeRefKind};
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::web_url;

/// Only this one is read: no call finds the README.
const README_PATH: &str = "README.md";

#[async_trait::async_trait]
impl ContentsApi for AzureDevOps {
    async fn directory(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &CodeRef,
    ) -> Result<Vec<CodeTreeEntry>> {
        let path = path.trim_matches('/');
        let query = [
            ("scopePath", &*format!("/{path}")),
            ("recursionLevel", "OneLevel"),
            ("versionDescriptor.version", &reference.name),
            ("versionDescriptor.versionType", version_type(reference)),
        ];
        let url = self.repository_url(repository, "/items", &query)?;
        let items: Vec<EntryWire> = self.get_list(url).await?;
        let mut entries: Vec<CodeTreeEntry> = items
            .into_iter()
            .filter_map(|item| item.into_entry(repository, reference))
            // The listing starts with the directory itself.
            .filter(|entry| entry.path != path)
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
        let bytes = self.file_bytes(repository, path, reference).await?;
        Ok(CodeFileContent {
            path: path.to_string(),
            body: CodeFileBody::of(bytes),
            web_url: file_page(repository, path, reference),
        })
    }

    async fn file_bytes(
        &self,
        repository: &CodeHostRepository,
        path: &str,
        reference: &CodeRef,
    ) -> Result<Vec<u8>> {
        let query = [
            ("path", &*format!("/{}", path.trim_matches('/'))),
            ("$format", "octetStream"),
            ("versionDescriptor.version", &reference.name),
            ("versionDescriptor.versionType", version_type(reference)),
        ];
        self.get_bytes(self.repository_url(repository, "/items", &query)?)
            .await
    }

    async fn readme(
        &self,
        repository: &CodeHostRepository,
        reference: Option<&CodeRef>,
    ) -> Result<Option<CodeReadme>> {
        let default = repository.default_branch.as_ref().map(|name| CodeRef {
            name: name.clone(),
            kind: CodeRefKind::Branch,
        });
        // An empty repository has neither.
        let Some(reference) = reference.or(default.as_ref()) else {
            return Ok(None);
        };
        let bytes = match self.file_bytes(repository, README_PATH, reference).await {
            Err(CodeHostError::NotFound) => return Ok(None),
            other => other?,
        };
        Ok(String::from_utf8(bytes).ok().map(|text| {
            let page = file_page(repository, README_PATH, reference);
            CodeReadme::new(README_PATH.to_string(), text, page)
        }))
    }
}

/// `…/_git/app?path=/docs/a.md&version=GBmain`.
fn file_page(repository: &CodeHostRepository, path: &str, reference: &CodeRef) -> Option<String> {
    let page = web_url(repository.web_url.as_deref())?;
    Some(format!(
        "{page}?path=/{}&version={}",
        query_value(path),
        web_version(reference)
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EntryWire {
    path: Option<String>,
    git_object_type: Option<String>,
    is_folder: Option<bool>,
    is_sym_link: Option<bool>,
}

impl EntryWire {
    fn into_entry(
        self,
        repository: &CodeHostRepository,
        reference: &CodeRef,
    ) -> Option<CodeTreeEntry> {
        let path = relative_path(self.path.as_deref())?;
        let kind = match self.git_object_type.as_deref() {
            Some("tree") => CodeTreeEntryKind::Directory,
            Some("commit") => CodeTreeEntryKind::Submodule,
            _ if self.is_folder == Some(true) => CodeTreeEntryKind::Directory,
            _ if self.is_sym_link == Some(true) => CodeTreeEntryKind::Symlink,
            _ => CodeTreeEntryKind::File,
        };
        Some(CodeTreeEntry {
            name: path.rsplit('/').next().unwrap_or_default().to_string(),
            web_url: file_page(repository, &path, reference),
            path,
            kind,
            size_bytes: None,
        })
    }
}

#[cfg(test)]
#[path = "contents_tests.rs"]
mod tests;
