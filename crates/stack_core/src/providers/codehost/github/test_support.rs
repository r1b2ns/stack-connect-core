//! Test-only: a GitHub served by [`Host`].

use std::time::Duration;

use super::GitHub;
use crate::providers::codehost::model::repository::testing;
use crate::providers::codehost::model::repository::CodeHostRepository;
pub(crate) use crate::providers::codehost::test_support::*;

pub(crate) const TOKEN: &str = "ghp_test_token";

impl Host {
    /// The client of this server, which never waits between two looks.
    pub(crate) fn github(&self) -> GitHub {
        self.github_at("")
    }

    /// [`Self::github`] with its API under `path`.
    pub(crate) fn github_at(&self, path: &str) -> GitHub {
        let base = format!("{}{path}", self.uri()).parse().unwrap();
        let mut github = GitHub::new(TOKEN, base, None).unwrap();
        github.delays.dispatch = vec![Duration::ZERO; 2];
        github.delays.merge = vec![Duration::ZERO; 3];
        github
    }
}

/// `octocat/hello`, on `main`, with its pages at `https://example.com`.
pub(crate) fn repository() -> CodeHostRepository {
    testing::repository("octocat/hello")
}

/// `text` as the contents API sends it: base64 in lines.
pub(crate) fn base64_lines(text: &str) -> String {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    encoded
        .as_bytes()
        .chunks(60)
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .collect::<Vec<_>>()
        .join("\\n")
}
