//! Test-only: a GitHub served by wiremock, answering from routes.
//!
//! The first route that matches answers; anything else is a 404 without a
//! body.

use std::time::Duration;

use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::GitHub;
use crate::providers::codehost::model::repository::testing;
use crate::providers::codehost::model::repository::CodeHostRepository;
use crate::providers::codehost::model::CodeHostUser;

pub(crate) const TOKEN: &str = "ghp_test_token";

pub(crate) struct Host {
    server: MockServer,
}

impl Host {
    pub(crate) async fn start() -> Self {
        Self {
            server: MockServer::start().await,
        }
    }

    pub(crate) fn uri(&self) -> String {
        self.server.uri()
    }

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

    pub(crate) fn get(&self, path: &str) -> Route<'_> {
        self.route("GET", path)
    }

    pub(crate) fn post(&self, path: &str) -> Route<'_> {
        self.route("POST", path)
    }

    pub(crate) fn put(&self, path: &str) -> Route<'_> {
        self.route("PUT", path)
    }

    pub(crate) fn patch(&self, path: &str) -> Route<'_> {
        self.route("PATCH", path)
    }

    pub(crate) fn delete(&self, path: &str) -> Route<'_> {
        self.route("DELETE", path)
    }

    fn route(&self, method: &'static str, path: &str) -> Route<'_> {
        Route {
            server: &self.server,
            method,
            path: path.to_string(),
            query: Vec::new(),
            body_contains: None,
            answer: ResponseTemplate::new(200),
        }
    }

    /// Every request, in order.
    pub(crate) async fn all_requests(&self) -> Vec<Request> {
        self.server.received_requests().await.unwrap()
    }

    /// The requests to `path`, as sent (encoded), in order.
    pub(crate) async fn requests(&self, path: &str) -> Vec<Request> {
        let mut requests = self.all_requests().await;
        requests.retain(|request| request.url.path() == path);
        requests
    }

    /// `METHOD path` of every request, in order.
    pub(crate) async fn calls(&self) -> Vec<String> {
        self.all_requests()
            .await
            .iter()
            .map(|request| format!("{} {}", request.method, request.url.path()))
            .collect()
    }
}

#[must_use = "a route answers once `body` or `mount` is awaited"]
pub(crate) struct Route<'a> {
    server: &'a MockServer,
    method: &'static str,
    path: String,
    query: Vec<(String, String)>,
    body_contains: Option<&'static str>,
    answer: ResponseTemplate,
}

impl Route<'_> {
    /// Only for a request with this query parameter.
    pub(crate) fn query(mut self, name: &str, value: &str) -> Self {
        self.query.push((name.into(), value.into()));
        self
    }

    /// Only for a request whose body has `text`.
    pub(crate) fn body_contains(mut self, text: &'static str) -> Self {
        self.body_contains = Some(text);
        self
    }

    pub(crate) fn status(mut self, status: u16) -> Self {
        self.answer = ResponseTemplate::new(status);
        self
    }

    /// After [`Self::status`].
    pub(crate) fn header(mut self, name: &'static str, value: &str) -> Self {
        self.answer = self.answer.insert_header(name, value);
        self
    }

    /// There is a next page. After [`Self::status`].
    pub(crate) fn has_next(self) -> Self {
        let next = format!("<{}/next?page=9>; rel=\"next\"", self.server.uri());
        self.header("link", &next)
    }

    pub(crate) async fn body(mut self, body: &str) {
        self.answer = self.answer.set_body_string(body);
        self.mount().await;
    }

    /// Answers without a body.
    pub(crate) async fn mount(self) {
        let Self {
            method,
            path,
            query: wanted,
            body_contains,
            ..
        } = self;
        Mock::given(move |request: &Request| {
            request.method.as_str() == method
                && request.url.path() == path
                && wanted
                    .iter()
                    .all(|(name, value)| query(request, name).as_ref() == Some(value))
                && body_contains
                    .is_none_or(|text| String::from_utf8_lossy(&request.body).contains(text))
        })
        .respond_with(self.answer)
        .mount(self.server)
        .await;
    }
}

/// The query parameter `name` of `request`, decoded.
pub(crate) fn query(request: &Request, name: &str) -> Option<String> {
    request
        .url
        .query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// The JSON `request` carried.
pub(crate) fn body(request: &Request) -> serde_json::Value {
    serde_json::from_slice(&request.body).unwrap()
}

/// `octocat/hello`, on `main`, with its pages at `https://example.com`.
pub(crate) fn repository() -> CodeHostRepository {
    testing::repository("octocat/hello")
}

pub(crate) fn user(login: &str) -> CodeHostUser {
    CodeHostUser {
        login: login.into(),
        display_name: None,
        id: None,
    }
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

pub(crate) fn ms(date: &str) -> Option<i64> {
    let ms = crate::providers::codehost::date::parse_ms(Some(date));
    assert!(ms.is_some(), "{date}");
    ms
}
