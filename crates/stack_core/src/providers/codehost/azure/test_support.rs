//! Test-only: an Azure DevOps organization served by [`Host`].

use std::time::Duration;

use super::AzureDevOps;
use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::model::history::{CodeRef, CodeRefKind};
use crate::providers::codehost::model::pull_requests::{
    CodeMergeMethod, CodeMergeability, CodePullRequestDetail, CodePullRequestState,
};
use crate::providers::codehost::model::repository::testing;
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::CodeHostUser;
pub(crate) use crate::providers::codehost::test_support::*;

pub(crate) const TOKEN: &str = "azure-test-token";
pub(crate) const PROJECT_ID: &str = "11111111-0000-4000-8000-000000000001";
/// The viewer's identity.
pub(crate) const ANA: &str = "aaaaaaaa-0000-4000-8000-00000000000a";

impl Host {
    /// The client of `northwind` on this server.
    pub(crate) fn azure(&self) -> AzureDevOps {
        let site = self.uri().parse().unwrap();
        let mut azure = AzureDevOps::new(TOKEN, "northwind".into(), &site, None).unwrap();
        azure.merge_delays = vec![Duration::ZERO; 2];
        azure
    }

    /// Says whose token it is.
    pub(crate) async fn signs_in_ana(&self) {
        self.get("/northwind/_apis/connectionData")
            .body(&format!(
                r#"{{"authenticatedUser":{{"id":"{ANA}","properties":{{
                    "Account":{{"$type":"System.String","$value":"Ana@Example.com"}}}}}}}}"#
            ))
            .await;
    }

    /// The token still reads the organization: only a scope is missing.
    pub(crate) async fn has_projects(&self) {
        self.get("/northwind/_apis/projects")
            .body(r#"{"count":0,"value":[]}"#)
            .await;
    }

    /// The repository, with the ids of its project.
    pub(crate) async fn has_repository(&self) {
        self.get(&at(""))
            .body(&format!(
                r#"{{"id":"repo-1","name":"app","defaultBranch":"refs/heads/main",
                    "project":{{"id":"{PROJECT_ID}","name":"Mobile App"}}}}"#
            ))
            .await;
    }
}

/// `northwind/Mobile App/app`, on `main`.
pub(crate) fn repository() -> CodeHostRepository {
    CodeHostRepository {
        host: CodeHostKind::AzureDevOps,
        external_id: "repo-1".into(),
        web_url: Some("https://dev.azure.com/northwind/Mobile%20App/_git/app".into()),
        ..testing::repository("northwind/Mobile App/app")
    }
}

/// `path` under the repository's address in the API.
pub(crate) fn at(path: &str) -> String {
    project(&format!("/git/repositories/repo-1{path}"))
}

/// `path` under the project's address in the API.
pub(crate) fn project(path: &str) -> String {
    format!("/northwind/Mobile%20App/_apis{path}")
}

/// A listing of `items`.
pub(crate) fn list(items: &str) -> String {
    format!(r#"{{"value":[{items}]}}"#)
}

pub(crate) fn branch(name: &str) -> CodeRef {
    CodeRef {
        name: name.into(),
        kind: CodeRefKind::Branch,
    }
}

pub(crate) fn tag(name: &str) -> CodeRef {
    CodeRef {
        name: name.into(),
        kind: CodeRefKind::Tag,
    }
}

pub(crate) fn ana() -> CodeHostUser {
    CodeHostUser {
        id: Some(ANA.to_uppercase()),
        ..user("northwind")
    }
}

/// Pull request 12, `feature/login` to `main`, on its third push.
pub(crate) fn pull_request() -> CodePullRequestDetail {
    CodePullRequestDetail {
        number: 12,
        title: "Fix login".into(),
        body: String::new(),
        author: None,
        author_display_name: None,
        state: CodePullRequestState::Open,
        source_branch: "feature/login".into(),
        target_branch: "main".into(),
        head_sha: Some("head".into()),
        base_sha: Some("base".into()),
        start_sha: None,
        latest_iteration_id: Some(3),
        created_at_ms: None,
        web_url: None,
        is_viewer_author: false,
        mergeability: CodeMergeability::mergeable(),
        allowed_merge_methods: vec![CodeMergeMethod::Squash],
        default_merge_method: None,
        deletes_source_branch_by_default: false,
        changed_files_count: None,
        additions: None,
        deletions: None,
        is_from_fork: false,
        viewer_can_bypass_rules: false,
    }
}
