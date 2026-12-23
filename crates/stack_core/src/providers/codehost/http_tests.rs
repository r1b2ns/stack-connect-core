use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;

use serde_json::json;
use wiremock::matchers::{header as has_header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::logging::testing::capture_logs;

const TOKEN: &str = "ghp_http_test_token";
const NOW_MS: i64 = 1_000_000;

fn client(base: &str, debug_logger: Option<Arc<dyn DebugLogger>>) -> CodeHostHttp {
    let mut headers = HeaderMap::new();
    let token = format!("Bearer {TOKEN}").parse().unwrap();
    headers.insert(reqwest::header::AUTHORIZATION, token);
    let base = base.parse().unwrap();
    let mut client = CodeHostHttp::new(CodeHostKind::GitHub, base, headers, debug_logger).unwrap();
    client.set_clock(Arc::new(|| NOW_MS));
    client
}

fn url(client: &CodeHostHttp, path: &str) -> Url {
    client.url(path, &[]).unwrap()
}

async fn answers(server: &MockServer, verb: &str, at: &str, answer: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(at))
        .respond_with(answer)
        .mount(server)
        .await;
}

async fn received(server: &MockServer) -> usize {
    server.received_requests().await.unwrap().len()
}

fn redirect(status: u16, to: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).insert_header("location", to)
}

fn answer(status: u16, headers: &[(&'static str, &str)], body: &str) -> Answer {
    Answer {
        status: StatusCode::from_u16(status).unwrap(),
        headers: headers
            .iter()
            .map(|(name, value)| (HeaderName::from_static(name), value.parse().unwrap()))
            .collect(),
        body: body.into(),
    }
}

// MARK: - The token and its origin

#[tokio::test]
async fn a_redirect_on_the_same_origin_is_followed() {
    let server = MockServer::start().await;
    answers(&server, "GET", "/old", redirect(301, "/new")).await;
    Mock::given(path("/new"))
        .and(has_header("authorization", format!("Bearer {TOKEN}")))
        .respond_with(ResponseTemplate::new(200).set_body_string("[1]"))
        .mount(&server)
        .await;
    let client = client(&server.uri(), None);
    let items: Vec<i32> = client.get_json(url(&client, "/old")).await.unwrap();
    assert_eq!(items, [1]);
}

#[tokio::test]
async fn a_redirect_to_another_origin_is_never_followed() {
    let (server, other) = (MockServer::start().await, MockServer::start().await);
    for status in [301, 302, 303, 307, 308] {
        let at = format!("/{status}");
        let to = format!("{}/steal", other.uri());
        answers(&server, "GET", &at, redirect(status, &to)).await;
        answers(&server, "POST", &at, redirect(status, &to)).await;
        let client = client(&server.uri(), None);
        let expected = Err(CodeHostError::Server { status });
        let read = client.get(url(&client, &at)).await.map(|_| ());
        assert_eq!(read, expected);
        let write = client
            .write(
                Method::POST,
                url(&client, &at),
                Some(&json!({})),
                Refusals::default(),
            )
            .await
            .map(|_| ());
        assert_eq!(write, expected);
    }
    assert_eq!(received(&other).await, 0);
}

#[tokio::test]
async fn a_write_only_follows_a_redirect_that_keeps_it() {
    let server = MockServer::start().await;
    answers(&server, "PATCH", "/moved", redirect(307, "/here")).await;
    answers(&server, "PATCH", "/here", ResponseTemplate::new(200)).await;
    answers(&server, "PATCH", "/found", redirect(302, "/here")).await;
    let client = client(&server.uri(), None);
    let body = json!({ "name": "x" });
    let patch = |at| {
        let url = url(&client, at);
        client.write(Method::PATCH, url, Some(&body), Refusals::default())
    };
    patch("/moved").await.unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests[1].url.path(), "/here");
    assert_eq!(requests[1].body, requests[0].body);
    let found = patch("/found").await.map(|_| ());
    assert_eq!(found, Err(CodeHostError::Server { status: 302 }));
    assert_eq!(received(&server).await, 3);
}

#[tokio::test]
async fn a_body_goes_as_the_media_type_asked_for() {
    let server = MockServer::start().await;
    answers(&server, "PATCH", "/item", ResponseTemplate::new(200)).await;
    let http = client(&server.uri(), None);
    let body = json!([{ "op": "add" }]);
    http.send_unchecked(Method::PATCH, url(&http, "/item"), Some(&body))
        .await
        .unwrap();
    http.send_unchecked_as(
        Method::PATCH,
        url(&http, "/item"),
        Some(&body),
        "application/json-patch+json",
    )
    .await
    .unwrap();

    let requests = server.received_requests().await.unwrap();
    let types: Vec<Vec<_>> = requests
        .iter()
        .map(|request| request.headers.get_all("content-type").iter().collect())
        .collect();
    assert_eq!(
        types,
        [["application/json"], ["application/json-patch+json"]]
    );
}

#[tokio::test]
async fn a_loop_of_redirects_ends() {
    let server = MockServer::start().await;
    answers(&server, "GET", "/loop", redirect(302, "/loop")).await;
    let client = client(&server.uri(), None);
    let result = client.get(url(&client, "/loop")).await;
    assert!(matches!(result, Err(CodeHostError::InvalidResponse { .. })));
    assert_eq!(received(&server).await, MAX_REDIRECTS + 1);
}

#[tokio::test]
async fn a_request_to_another_origin_carries_no_token() {
    let client = client("https://api.example.com", None);
    let request = |address: &str| {
        client
            .request(Method::GET, address.parse().unwrap(), HeaderMap::new())
            .build()
            .unwrap()
    };
    let carries = |address| request(address).headers().contains_key("authorization");
    assert!(carries("https://api.example.com/x"));
    for other in [
        "https://example.com/x",
        "http://api.example.com/x",
        "https://api.example.com:8443/x",
        "https://api.example.com.evil.example/x",
    ] {
        assert!(!carries(other), "{other}");
    }
}

// MARK: - Pagination

#[tokio::test]
async fn a_listing_follows_the_next_page_of_its_origin_up_to_a_limit() {
    let server = MockServer::start().await;
    let next = format!("<{}/items?page=2>; rel=\"next\"", server.uri());
    let page = ResponseTemplate::new(200)
        .set_body_string("[1]")
        .insert_header("link", next.as_str());
    Mock::given(query_param("page", "2"))
        .respond_with(page.clone())
        .mount(&server)
        .await;
    answers(&server, "GET", "/items", page).await;
    let client = client(&server.uri(), None);
    let items: Vec<i32> = client.get_all(url(&client, "/items"), 3).await.unwrap();
    assert_eq!(items, [1, 1, 1], "the page never ends: three are read");
}

#[tokio::test]
async fn a_next_page_on_another_origin_ends_the_listing() {
    let (server, other) = (MockServer::start().await, MockServer::start().await);
    let next = format!("<{}/items?page=2>; rel=\"next\"", other.uri());
    let page = ResponseTemplate::new(200)
        .set_body_string("[1]")
        .insert_header("link", next.as_str());
    answers(&server, "GET", "/items", page).await;
    let client = client(&server.uri(), None);
    let items: Vec<i32> = client.get_all(url(&client, "/items"), 5).await.unwrap();
    assert_eq!(items, [1]);
    assert_eq!(received(&other).await, 0);
}

#[test]
fn a_next_page_is_on_the_same_scheme_host_and_port() {
    let client = client("https://git.example.com/api/v3", None);
    for (link, expected) in [
        ("<https://git.example.com/api/v3/x?page=2>; rel=\"next\"", true),
        ("</api/v3/x?page=2>; rel=next", true),
        (
            "<https://git.example.com/x?page=1>; rel=\"prev\", <https://git.example.com/x?page=3>; rel=\"next\"",
            true,
        ),
        ("<http://git.example.com/x?page=2>; rel=\"next\"", false),
        ("<https://git.example.com:8443/x?page=2>; rel=\"next\"", false),
        ("<https://evil.example/x?page=2>; rel=\"next\"", false),
        ("<https://git.example.com/x?page=9>; rel=\"last\"", false),
        ("not a link", false),
    ] {
        let headers = answer(200, &[("link", link)], "").headers;
        let current = url(&client, "/x");
        assert_eq!(client.next_page(&current, &headers).is_some(), expected, "{link}");
    }
}

#[test]
fn without_a_usable_link_the_page_number_tells_the_next_page() {
    let client = client("https://git.example.com/api/v4", None);
    let current = client
        .url(
            "/projects",
            &[("search", "a b"), ("page", "1"), ("per_page", "100")],
        )
        .unwrap();
    let next = |headers: &[(&'static str, &str)]| {
        client
            .next_page(&current, &answer(200, headers, "").headers)
            .map(|url| url.to_string())
    };
    let second = "https://git.example.com/api/v4/projects?search=a+b&per_page=100&page=2";
    assert_eq!(next(&[("x-next-page", "2")]).as_deref(), Some(second));
    // A server behind a proxy links to its internal name.
    let internal = (
        "link",
        "<http://gitlab.internal/api/v4/projects?page=2>; rel=\"next\"",
    );
    assert_eq!(
        next(&[internal, ("x-next-page", "2")]).as_deref(),
        Some(second)
    );
    // Its own link comes first.
    let own = (
        "link",
        "<https://git.example.com/api/v4/projects?page=7>; rel=\"next\"",
    );
    assert_eq!(
        next(&[own, ("x-next-page", "2")]).as_deref(),
        Some("https://git.example.com/api/v4/projects?page=7")
    );
    for last in ["", " ", "x"] {
        assert_eq!(next(&[("x-next-page", last)]), None, "{last:?}");
        assert!(!answer(200, &[("x-next-page", last)], "").has_next_page());
    }
    assert!(answer(200, &[("x-next-page", "2")], "").has_next_page());
}

// MARK: - What a status means

#[test]
fn every_status_has_its_error() {
    let limited = |retry_after_secs| CodeHostError::RateLimited { retry_after_secs };
    let sso = |url: Option<&str>| CodeHostError::SsoRequired {
        authorization_url: url.map(Into::into),
    };
    let cases: Vec<(Answer, Option<CodeHostError>)> = vec![
        (answer(204, &[], ""), None),
        (answer(401, &[], ""), Some(CodeHostError::InvalidToken)),
        (answer(403, &[], ""), Some(CodeHostError::MissingScope)),
        (
            answer(403, &[("x-ratelimit-remaining", "4999")], ""),
            Some(CodeHostError::MissingScope),
        ),
        (
            answer(
                403,
                &[
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-reset", "1060"),
                ],
                "",
            ),
            Some(limited(Some(60))),
        ),
        // The reset has passed already.
        (
            answer(
                403,
                &[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "900")],
                "",
            ),
            Some(limited(Some(0))),
        ),
        (
            answer(403, &[("retry-after", "30")], ""),
            Some(limited(Some(30))),
        ),
        (
            answer(429, &[("retry-after", "-5")], ""),
            Some(limited(Some(0))),
        ),
        (
            answer(429, &[("ratelimit-reset", "1010")], ""),
            Some(limited(Some(10))),
        ),
        (answer(429, &[], ""), Some(limited(None))),
        (
            answer(
                403,
                &[(
                    "x-github-sso",
                    "required; url=https://github.com/orgs/northwind/sso?x=1",
                )],
                "",
            ),
            Some(sso(Some("https://github.com/orgs/northwind/sso?x=1"))),
        ),
        (
            answer(403, &[("x-github-sso", "partial-results")], ""),
            Some(sso(None)),
        ),
        (answer(404, &[], ""), Some(CodeHostError::NotFound)),
        (
            answer(503, &[], ""),
            Some(CodeHostError::Server { status: 503 }),
        ),
    ];
    for (answer, expected) in cases {
        assert_eq!(
            status_error(&answer, NOW_MS),
            expected,
            "{} {:?}",
            answer.status,
            answer.headers
        );
    }
}

#[test]
fn a_refused_write_carries_the_hosts_words() {
    let client = client("https://api.example.com", None);
    let check = |status, refusals| {
        client
            .check_write(answer(status, &[], r#"{"message":"No"}"#), refusals)
            .map(|_| ())
    };
    let rejected = Err(CodeHostError::Rejected {
        host_message: Some("No".into()),
    });
    for status in [400, 405, 406, 409, 422] {
        assert_eq!(check(status, Refusals::default()), rejected, "{status}");
    }
    assert_eq!(check(201, Refusals::default()), Ok(()));
    let forbidden = Err(CodeHostError::MissingScope);
    assert_eq!(check(403, Refusals::default()), forbidden);
    // What some hosts mean by the same statuses.
    let refusals = Refusals {
        conflict_is_head_change: true,
        unauthorized_is_rejection: true,
        forbidden_is_rejection: true,
    };
    assert_eq!(check(409, refusals), Err(CodeHostError::HeadChanged));
    assert_eq!(check(401, refusals), rejected);
    assert_eq!(check(403, refusals), rejected);
}

#[test]
fn a_host_message_is_one_line_whatever_its_shape() {
    for (body, expected) in [
        (r#"{"message":"Bad\n  thing"}"#, Some("Bad thing")),
        (
            r#"{"message":"Validation Failed","errors":[{"message":"No tag"},{"code":"x"},"Other"]}"#,
            Some("Validation Failed No tag Other"),
        ),
        (r#"{"message":["One","Two"]}"#, Some("One Two")),
        (
            r#"{"message":{"title":["is too long"]}}"#,
            Some("title is too long"),
        ),
        (
            r#"{"error":"insufficient_scope"}"#,
            Some("insufficient_scope"),
        ),
        (r#"{"message":"  "}"#, None),
        ("<html>", None),
        ("", None),
    ] {
        assert_eq!(host_message(body.as_bytes()).as_deref(), expected, "{body}");
    }
    let long = json!({ "message": "é".repeat(MAX_HOST_MESSAGE_CHARS + 1) }).to_string();
    let message = host_message(long.as_bytes()).unwrap();
    assert_eq!(message.chars().count(), MAX_HOST_MESSAGE_CHARS);
}

#[test]
fn an_unreadable_answer_never_quotes_it() {
    let secret = r#"{"id":"northwind/secret-repo"}"#;
    let error = decode::<std::collections::HashMap<String, i64>>(secret.as_bytes()).unwrap_err();
    assert!(matches!(error, CodeHostError::InvalidResponse { .. }));
    assert!(!format!("{error:?} {error}").contains("northwind"));
}

// MARK: - Addresses

#[test]
fn names_are_encoded_and_never_reach_another_resource() {
    let client = client("https://git.example.com/api/v3/", None);
    let tag = format!("/tags/{}", segment("release/1 + 2#3"));
    let built = client.url(&tag, &[("q", "a+b c&d")]).unwrap();
    assert_eq!(
        built.as_str(),
        "https://git.example.com/api/v3/tags/release%2F1%20%2B%202%233?q=a%2Bb+c%26d"
    );
    assert_eq!(segments("/Sources/My App/"), "Sources/My%20App");
    for bad in ["..", ".", "", "%2e%2e"] {
        let encoded = segment(bad);
        let result = client.url(&format!("/repos/{encoded}/hooks"), &[]);
        // An encoded "%2e%2e" is a name like any other.
        assert_eq!(result.is_err(), bad != "%2e%2e", "{bad:?}");
    }
}

// MARK: - Polled reads

fn stepping(client: &mut CodeHostHttp) -> Arc<AtomicI64> {
    let now = Arc::new(AtomicI64::new(NOW_MS));
    let clock = now.clone();
    client.set_clock(Arc::new(move || clock.load(Ordering::Relaxed)));
    now
}

#[tokio::test]
async fn a_polled_read_waits_the_interval_and_revalidates() {
    let server = MockServer::start().await;
    Mock::given(has_header("if-none-match", "W/\"abc\""))
        .respond_with(ResponseTemplate::new(304).insert_header("x-poll-interval", "120"))
        .mount(&server)
        .await;
    let first = ResponseTemplate::new(200)
        .set_body_string("[1]")
        .insert_header("etag", "W/\"abc\"")
        .insert_header("x-poll-interval", "60");
    answers(&server, "GET", "/feed", first).await;
    let mut client = client(&server.uri(), None);
    let now = stepping(&mut client);
    // Seconds since the last read, and the calls made in all.
    for (seconds, calls) in [(0, 1), (59, 1), (1, 2), (119, 2), (1, 3)] {
        now.fetch_add(seconds * 1_000, Ordering::Relaxed);
        let items: Vec<i32> = client.get_polled(url(&client, "/feed")).await.unwrap();
        assert_eq!(items, [1]);
        assert_eq!(received(&server).await, calls, "after {seconds} s");
    }
}

#[tokio::test]
async fn a_failed_polled_read_is_not_kept() {
    let server = MockServer::start().await;
    answers(&server, "GET", "/feed", ResponseTemplate::new(500)).await;
    let client = client(&server.uri(), None);
    for _ in 0..2 {
        let result = client.get_polled::<Vec<i32>>(url(&client, "/feed")).await;
        assert_eq!(result, Err(CodeHostError::Server { status: 500 }));
    }
    assert_eq!(received(&server).await, 2);
}

// MARK: - Logs

#[tokio::test]
async fn a_signed_log_is_asked_without_the_token_and_only_its_end_is_kept() {
    let storage = MockServer::start().await;
    let log = format!("{}the end", "x".repeat(MAX_LOG_BYTES * 3));
    let body = ResponseTemplate::new(200).set_body_string(log);
    answers(&storage, "GET", "/log.txt", body).await;
    let client = client("https://api.example.com", None);
    let signed = format!("{}/log.txt?sig=abc", storage.uri());
    let bytes = client.download_log(signed.parse().unwrap()).await.unwrap();
    assert_eq!(bytes.len(), MAX_LOG_BYTES);
    assert!(bytes.ends_with(b"the end"));
    let request = &storage.received_requests().await.unwrap()[0];
    assert!(request.headers.get("authorization").is_none());
}

#[tokio::test]
async fn an_expired_signed_log_is_gone() {
    let storage = MockServer::start().await;
    let client = client("https://api.example.com", None);
    for (status, expected) in [
        (403, CodeHostError::NotFound),
        (404, CodeHostError::NotFound),
        (410, CodeHostError::NotFound),
        (500, CodeHostError::Server { status: 500 }),
    ] {
        let at = format!("/{status}");
        answers(&storage, "GET", &at, ResponseTemplate::new(status)).await;
        let signed = format!("{}{at}", storage.uri()).parse().unwrap();
        assert_eq!(client.download_log(signed).await, Err(expected));
    }
}

#[tokio::test]
async fn a_log_is_never_downloaded_in_the_clear() {
    let (server, storage) = (MockServer::start().await, MockServer::start().await);
    let to = format!("{}/log.txt", storage.uri());
    answers(&server, "GET", "/logs", redirect(302, &to)).await;
    answers(&server, "GET", "/nowhere", ResponseTemplate::new(302)).await;
    let client = client(&server.uri(), None);
    for at in ["/logs", "/nowhere"] {
        let result = client.get_log(url(&client, at)).await;
        assert!(matches!(result, Err(CodeHostError::InvalidResponse { .. })));
    }
    assert_eq!(received(&storage).await, 0);
}

// MARK: - No connection, and what is logged

#[tokio::test]
async fn an_address_that_does_not_resolve_is_offline() {
    // A label over 63 characters never leaves this machine.
    let client = client(&format!("http://{}.example", "a".repeat(64)), None);
    let result = client.get(url(&client, "/x")).await.map(|_| ());
    assert_eq!(result, Err(CodeHostError::Offline));
}

#[tokio::test]
async fn a_refused_connection_is_a_network_failure() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let client = client(&format!("http://127.0.0.1:{port}"), None);
    let result = client.get(url(&client, "/repos/northwind")).await;
    let Err(CodeHostError::Network { detail }) = result.map(|_| ()) else {
        panic!("not a network failure");
    };
    assert!(!detail.contains("northwind"), "{detail}");
}

#[derive(Default)]
struct Traces(Mutex<Vec<String>>);

impl DebugLogger for Traces {
    fn log(&self, message: String) {
        self.0.lock().unwrap().push(message);
    }
}

#[tokio::test]
async fn the_log_names_no_repository_and_the_trace_no_token() {
    let server = MockServer::start().await;
    let refusal =
        ResponseTemplate::new(422).set_body_string(r#"{"message":"northwind/secret is taken"}"#);
    answers(&server, "POST", "/repos/northwind/secret/hooks", refusal).await;
    let traces = Arc::new(Traces::default());
    let logs = capture_logs();
    let client = client(&server.uri(), Some(traces.clone()));
    let body = json!({ "config": { "secret": "whsec-private" } });
    let at = url(&client, "/repos/northwind/secret/hooks");
    let result = client
        .write(Method::POST, at, Some(&body), Refusals::default())
        .await;
    assert!(result.is_err());
    let text = logs.all_text();
    assert!(text.contains("422"), "{text}");
    assert!(
        !text.contains("northwind") && !text.contains(TOKEN),
        "{text}"
    );
    let trace = traces.0.lock().unwrap().join("\n");
    assert!(trace.contains("/repos/northwind/secret/hooks"), "{trace}");
    assert!(
        !trace.contains(TOKEN) && !trace.contains("whsec-private"),
        "{trace}"
    );
}
