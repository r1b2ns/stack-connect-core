//! What the code hosts have in common, normalized: the same records for
//! GitHub, GitLab and Azure DevOps. A field only some hosts fill says which.
//!
//! Dates are Unix milliseconds (`*_at_ms`), URLs are text, and every web page
//! is `http` or `https`: a host's answer never gives the app another scheme
//! to open.

pub(crate) mod content;
pub(crate) mod feed;
pub(crate) mod history;
pub(crate) mod issues;
pub(crate) mod pipelines;
pub(crate) mod pull_requests;
pub(crate) mod releases;
pub(crate) mod repository;
pub(crate) mod settings;
pub(crate) mod webhooks;

/// Who the token belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct CodeHostUser {
    /// The login (GitHub, GitLab) or the organization (Azure DevOps).
    pub login: String,
    pub display_name: Option<String>,
    /// The identity id on Azure DevOps (what a pull request's reviewers are
    /// keyed by), the numeric user id on GitLab; `None` on GitHub.
    pub id: Option<String>,
}

impl CodeHostUser {
    /// Whether `name` is this user's login, display name or id, ignoring case.
    pub(crate) fn is_named(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        [
            Some(&self.login),
            self.display_name.as_ref(),
            self.id.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|key| !key.is_empty() && key.to_lowercase() == name)
    }
}

/// `raw` when it is an `http` or `https` URL with a host, else `None`: the
/// app must never open `tel:`, `javascript:` or another app's scheme because
/// a host's answer said so.
pub(crate) fn web_url(raw: Option<&str>) -> Option<String> {
    let url = reqwest::Url::parse(raw?.trim()).ok()?;
    let is_web = matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| !host.is_empty());
    is_web.then(|| raw.unwrap_or_default().trim().to_string())
}

/// `text` trimmed, `None` when nothing is left.
pub(crate) fn non_blank(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// The first line of `message`.
pub(crate) fn first_line(message: &str) -> String {
    message
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// `count` as the records carry it.
pub(crate) fn count(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_pages_with_a_host_are_kept() {
        for raw in [
            "tel:+15555550100",
            "javascript:alert(1)",
            "stackconnect://home",
            "file:///etc/hosts",
            "https://",
            "not a url",
        ] {
            assert_eq!(web_url(Some(raw)), None, "{raw}");
        }
        for raw in ["https://github.com/o/r", "http://git.example.com/o/r"] {
            assert_eq!(web_url(Some(raw)).as_deref(), Some(raw));
        }
        assert_eq!(web_url(None), None);
    }

    #[test]
    fn a_user_is_known_by_any_of_its_names() {
        let user = CodeHostUser {
            login: "Ana-Lima".into(),
            display_name: Some("Ana Lima".into()),
            id: None,
        };
        assert!(user.is_named("ana-lima") && user.is_named("ANA LIMA"));
        assert!(!user.is_named("ana") && !user.is_named(""));
    }
}
