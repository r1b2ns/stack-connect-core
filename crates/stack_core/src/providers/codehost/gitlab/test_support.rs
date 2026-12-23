//! Test-only: a GitLab served by [`Host`].

use super::GitLab;
use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::model::history::{CodeRef, CodeRefKind};
use crate::providers::codehost::model::repository::testing;
use crate::providers::codehost::model::repository::CodeHostRepository;
pub(crate) use crate::providers::codehost::test_support::*;

pub(crate) const TOKEN: &str = "glpat-test-token";

impl Host {
    /// The client of this server, a self-managed one.
    pub(crate) fn gitlab(&self) -> GitLab {
        GitLab::new(TOKEN, &self.uri().parse().unwrap(), None).unwrap()
    }
}

/// Project 42, `northwind/mobile/app`, on `main`, with its pages at
/// `https://example.com`.
pub(crate) fn repository() -> CodeHostRepository {
    CodeHostRepository {
        host: CodeHostKind::GitLab,
        external_id: "42".into(),
        ..testing::repository("northwind/mobile/app")
    }
}

/// `path` under project 42's address in the API.
pub(crate) fn at(path: &str) -> String {
    format!("/api/v4/projects/42{path}")
}

pub(crate) fn branch(name: &str) -> CodeRef {
    CodeRef {
        name: name.into(),
        kind: CodeRefKind::Branch,
    }
}
