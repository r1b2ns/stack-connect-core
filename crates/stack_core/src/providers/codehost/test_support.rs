//! Test-only: a code host served by wiremock, answering from routes.
//!
//! The first route that matches answers; anything else is a 404 without a
//! body.

use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::providers::codehost::model::CodeHostUser;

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

    /// Answers with a web page. After [`Self::status`].
    pub(crate) async fn page(mut self, body: &str) {
        self.answer = self.answer.set_body_raw(body, "text/html; charset=utf-8");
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

pub(crate) fn user(login: &str) -> CodeHostUser {
    CodeHostUser {
        login: login.into(),
        display_name: None,
        id: None,
    }
}

pub(crate) fn ms(date: &str) -> Option<i64> {
    let ms = crate::providers::codehost::date::parse_ms(Some(date));
    assert!(ms.is_some(), "{date}");
    ms
}
