//! The address of a self-managed GitLab, as people type or paste it.

use reqwest::Url;

/// gitlab.com, the server when no address is given.
pub(crate) const GITLAB_COM: &str = "https://gitlab.com";
/// What people paste along with the address.
const API_PATH: &str = "/api/v4";

/// What an address typed for a GitLab server is.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum CodeInstanceAddress {
    /// `url` is the address to store as `instanceUrl` and to show.
    Valid { url: String },
    /// It says `http`: the token would travel in the open.
    Insecure,
    /// It is not an address of a server.
    Invalid,
}

/// `input` as the address of a GitLab server: `https://` is added, a trailing
/// `/` or `/api/v4` is dropped, and a path is kept (GitLab may live under
/// one). Blank is gitlab.com. An address with a user, a password, a query or
/// a fragment is not valid. Nothing is asked of the server.
#[uniffi::export]
pub fn code_instance_address(input: String) -> CodeInstanceAddress {
    let input = input.trim();
    if input.is_empty() {
        return CodeInstanceAddress::Valid {
            url: GITLAB_COM.to_string(),
        };
    }
    // `git.example.com:8443` has a port, not a scheme.
    let address = if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{input}")
    };
    let Ok(mut url) = Url::parse(&address) else {
        return CodeInstanceAddress::Invalid;
    };
    let is_server = matches!(url.scheme(), "https" | "http")
        && url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    if !is_server {
        return CodeInstanceAddress::Invalid;
    }
    if url.scheme() == "http" {
        return CodeInstanceAddress::Insecure;
    }
    let path = url.path().trim_end_matches('/');
    let path = path.strip_suffix(API_PATH).unwrap_or(path);
    let path = path.trim_end_matches('/').to_string();
    url.set_path(&path);
    CodeInstanceAddress::Valid {
        url: url.as_str().trim_end_matches('/').to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_tidied_up() {
        for (input, expected) in [
            ("", "https://gitlab.com"),
            ("  \n", "https://gitlab.com"),
            ("gitlab.com", "https://gitlab.com"),
            (" https://git.example.com/ ", "https://git.example.com"),
            ("Git.Example.com", "https://git.example.com"),
            ("git.example.com:8443", "https://git.example.com:8443"),
            ("https://git.example.com:443", "https://git.example.com"),
            ("https://git.example.com/api/v4/", "https://git.example.com"),
            ("git.example.com/gitlab/", "https://git.example.com/gitlab"),
            (
                "https://git.example.com/gitlab/api/v4",
                "https://git.example.com/gitlab",
            ),
            ("HTTPS://10.0.0.5", "https://10.0.0.5"),
        ] {
            let expected = CodeInstanceAddress::Valid {
                url: expected.into(),
            };
            assert_eq!(code_instance_address(input.into()), expected, "{input:?}");
            // What it gives is what it takes.
            if let CodeInstanceAddress::Valid { url } = expected.clone() {
                assert_eq!(code_instance_address(url), expected);
            }
        }
    }

    #[test]
    fn a_token_never_goes_in_the_open() {
        for input in ["http://git.example.com", "HTTP://git.example.com/gitlab"] {
            assert_eq!(
                code_instance_address(input.into()),
                CodeInstanceAddress::Insecure
            );
        }
    }

    #[test]
    fn anything_else_is_no_server() {
        for input in [
            "ftp://git.example.com",
            "javascript:alert(1)",
            "https://",
            "https://user:pass@git.example.com",
            "ana@git.example.com",
            "https://git.example.com?x=1",
            "https://git.example.com#top",
            "git example com",
        ] {
            assert_eq!(
                code_instance_address(input.into()),
                CodeInstanceAddress::Invalid,
                "{input}"
            );
        }
    }
}
