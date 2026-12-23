//! The HTTP layer the code host adapters share: authentication headers that
//! never leave their origin, status mapping, rate limits, pagination, polled
//! reads and CI logs.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_ENCODING, CONTENT_TYPE, ETAG, IF_NONE_MATCH, LINK,
    LOCATION, RETRY_AFTER,
};
use reqwest::{Method, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::error::{CodeHostError, Result};
use super::kind::CodeHostKind;
use super::polling::{PolledAnswer, PollingCache};
use crate::audit;
use crate::audit::types::NetworkAuditCredentialKind;
use crate::error::StackError;
use crate::http_debug::{send_private, BodyLimit, CodeHostRedactingLogger, PrivateReply};
use crate::logging::{self, target};
use crate::ports::DebugLogger;

/// Bound on establishing a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Bound on a whole API request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Bound on downloading a CI log, which can be large.
const LOG_TIMEOUT: Duration = Duration::from_secs(120);
/// Largest body accepted. A file of a repository is the largest one read; the
/// hosts stop at 100 MB, the app shows 512 KB.
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
/// The most of a log kept (its end).
pub(crate) const MAX_LOG_BYTES: usize = 1_048_576;
/// Pages read at most per listing, so a huge account cannot loop forever.
pub(crate) const MAX_PAGES: usize = 20;
/// Redirects followed on the account's own origin.
const MAX_REDIRECTS: usize = 5;
/// A host's message is cut to this many characters.
const MAX_HOST_MESSAGE_CHARS: usize = 300;
/// GitHub refuses a request without one.
const USER_AGENT: &str = concat!("stack-core/", env!("CARGO_PKG_VERSION"));

/// What a body is sent as.
const JSON: &str = "application/json";

/// What stays as is in one path segment. `/` is encoded, so a branch or a tag
/// with a slash is one segment.
const SEGMENT: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}')
    .add(b'\'')
    .add(b'+');

/// `value` as one path segment.
pub(crate) fn segment(value: &str) -> String {
    utf8_percent_encode(value, SEGMENT).to_string()
}

/// `path` (`Sources/App`) with each of its segments encoded, without a slash
/// at either end.
pub(crate) fn segments(path: &str) -> String {
    path.trim_matches('/')
        .split('/')
        .map(segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// What a write does with a refusal that a host words differently.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Refusals {
    /// A 409 means the head moved (a merge with an expected commit).
    pub(crate) conflict_is_head_change: bool,
    /// A 401 means the person may not do it (GitLab: approve or merge
    /// without the right), not a bad token.
    pub(crate) unauthorized_is_rejection: bool,
    /// A 403 means the person may not do this one write (Azure DevOps:
    /// completing while bypassing policies), not a read-only token.
    pub(crate) forbidden_is_rejection: bool,
}

/// A successful answer.
#[derive(Debug)]
pub(crate) struct Answer {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Vec<u8>,
}

impl Answer {
    pub(crate) fn json<T: DeserializeOwned>(&self) -> Result<T> {
        decode(&self.body)
    }

    /// Whether a page follows: the `rel="next"` of the `Link` header, or
    /// GitLab's `X-Next-Page`.
    pub(crate) fn has_next_page(&self) -> bool {
        next_link(&self.headers).is_some() || next_page_number(&self.headers).is_some()
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        header(&self.headers, name)
    }
}

impl From<PrivateReply> for Answer {
    fn from(reply: PrivateReply) -> Self {
        Self {
            status: reply.status,
            headers: reply.headers,
            body: reply.body,
        }
    }
}

/// Now, in Unix milliseconds. Injected, so the rate limit and the polling
/// interval are testable.
pub(crate) type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

fn system_clock() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or_default()
}

/// Sends the requests of one account. Its headers carry the token: they go
/// with a request to the origin of `base` and nowhere else.
pub(crate) struct CodeHostHttp {
    kind: CodeHostKind,
    http: reqwest::Client,
    base: Url,
    headers: HeaderMap,
    debug_logger: Option<Arc<dyn DebugLogger>>,
    polling: PollingCache,
    clock: Clock,
}

impl CodeHostHttp {
    /// A client for the API at `base`, which sends `headers` (the token, the
    /// API version) with every request to that origin.
    ///
    /// # Errors
    /// [`StackError::Network`] when the HTTP client cannot be built.
    pub(crate) fn new(
        kind: CodeHostKind,
        base: Url,
        headers: HeaderMap,
        debug_logger: Option<Arc<dyn DebugLogger>>,
    ) -> std::result::Result<Self, StackError> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(USER_AGENT)
            .build()
            .map_err(|err| StackError::network(err.to_string()))?;
        Ok(Self {
            kind,
            http,
            base,
            headers,
            debug_logger: debug_logger
                .map(|inner| Arc::new(CodeHostRedactingLogger::new(inner)) as Arc<dyn DebugLogger>),
            polling: PollingCache::default(),
            clock: Arc::new(system_clock),
        })
    }

    #[cfg(test)]
    pub(crate) fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    pub(crate) fn base(&self) -> &Url {
        &self.base
    }

    pub(crate) fn now_ms(&self) -> i64 {
        (self.clock)()
    }

    /// The API's own address + `path` (its segments already encoded, see
    /// [`segment`]) + `query`.
    ///
    /// # Errors
    /// [`CodeHostError::InvalidArgument`] when an argument in `path` is blank,
    /// `.` or `..`: the request would go to another resource.
    pub(crate) fn url(&self, path: &str, query: &[(&str, &str)]) -> Result<Url> {
        self.url_at(&self.base, path, query)
    }

    /// [`Self::url`] under another address of the same origin (GraphQL on a
    /// GitHub Enterprise Server).
    pub(crate) fn url_at(&self, base: &Url, path: &str, query: &[(&str, &str)]) -> Result<Url> {
        let root = base.path().trim_end_matches('/');
        let full = format!("{root}{path}");
        let mut url = base.clone();
        url.set_query(None);
        url.set_path(&full);
        // The parser resolves `.` and `..`, encoded or not.
        if url.path() != full || path.contains("//") || path.ends_with('/') {
            return Err(CodeHostError::invalid_argument(
                "a name or a path is blank or contains a relative segment",
            ));
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    // MARK: - Reads

    /// `GET url`, a 2xx answer.
    pub(crate) async fn get(&self, url: Url) -> Result<Answer> {
        self.get_with(url, &[]).await
    }

    /// [`Self::get`] with `extra` headers, which replace the account's.
    pub(crate) async fn get_with(
        &self,
        url: Url,
        extra: &[(HeaderName, &'static str)],
    ) -> Result<Answer> {
        let reply = self.exchange(Method::GET, url, None, extra).await?;
        self.check(reply)
    }

    /// `GET url` decoded as `T`.
    pub(crate) async fn get_json<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        self.get(url).await?.json()
    }

    /// Every item of a paginated listing, up to `max_pages` pages; see
    /// [`Self::next_page`].
    pub(crate) async fn get_all<T: DeserializeOwned>(
        &self,
        url: Url,
        max_pages: usize,
    ) -> Result<Vec<T>> {
        let mut items = Vec::new();
        let mut next = Some(url);
        for _ in 0..max_pages {
            let Some(url) = next.take() else { break };
            let answer = self.get(url.clone()).await?;
            let page: Vec<T> = answer.json()?;
            items.extend(page);
            next = self.next_page(&url, &answer.headers);
        }
        Ok(items)
    }

    /// The page after the one at `current`: the `rel="next"` of the `Link`
    /// header when it is on the account's origin, else the page GitLab's
    /// `X-Next-Page` names, at the same address. A server behind a proxy may
    /// link to its internal name: the token never goes there, and the number
    /// still tells the page.
    pub(crate) fn next_page(&self, current: &Url, headers: &HeaderMap) -> Option<Url> {
        let link = next_link(headers).and_then(|link| self.base.join(link).ok());
        let is_elsewhere = match link {
            Some(link) if self.is_own_origin(&link) => return Some(link),
            other => other.is_some(),
        };
        if let Some(page) = next_page_number(headers) {
            return Some(with_page(current, page));
        }
        if is_elsewhere {
            logging::error(target::CODE_HOST, || {
                format!(
                    "{}: a listing stopped at a next page on another server",
                    self.kind.slug()
                )
            });
        }
        None
    }

    /// `GET url` for a feed the host asks to poll politely: before the last
    /// answer's `X-Poll-Interval` has passed, that answer again without a
    /// call; after it, a conditional request (a 304 costs no rate limit).
    pub(crate) async fn get_polled<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        let now = self.now_ms();
        let key = url.to_string();
        let cached = self.polling.get(&key);
        if let Some(cached) = cached.as_ref().filter(|cached| cached.is_fresh(now)) {
            return decode(&cached.body);
        }
        let mut headers = HeaderMap::new();
        if let Some(etag) = cached.as_ref().and_then(|cached| cached.etag.clone()) {
            headers.insert(IF_NONE_MATCH, etag);
        }
        let reply = self.exchange_with(Method::GET, url, None, headers).await?;
        let interval = header(&reply.headers, "x-poll-interval")
            .and_then(|value| value.trim().parse::<i64>().ok())
            .filter(|seconds| *seconds > 0);
        if let (StatusCode::NOT_MODIFIED, Some(mut cached)) = (reply.status, cached) {
            cached.fetched_at_ms = now;
            cached.interval_secs = interval.or(cached.interval_secs);
            let answer = decode(&cached.body);
            self.polling.put(key, cached);
            return answer;
        }
        let answer = self.check(reply)?;
        let decoded = answer.json()?;
        self.polling.put(
            key,
            PolledAnswer {
                etag: answer.headers.get(ETAG).cloned(),
                body: answer.body,
                interval_secs: interval,
                fetched_at_ms: now,
            },
        );
        Ok(decoded)
    }

    /// Forgets every polled answer: a write changed what the next read
    /// returns.
    pub(crate) fn forget_polled(&self) {
        self.polling.clear();
    }

    // MARK: - Writes

    /// `method url` with `body` as JSON, a 2xx answer.
    ///
    /// A 400, 405, 406, 409 or 422 is [`CodeHostError::Rejected`] with the
    /// host's message; see [`Refusals`] for the rest.
    pub(crate) async fn write(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        refusals: Refusals,
    ) -> Result<Answer> {
        let reply = self.exchange(method, url, body, &[]).await?;
        self.check_write(reply, refusals)
    }

    /// The answer of `method url` whatever its status, for a call whose
    /// refusals carry a meaning of their own.
    pub(crate) async fn send_unchecked(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
    ) -> Result<Answer> {
        self.send_unchecked_as(method, url, body, JSON).await
    }

    /// [`Self::send_unchecked`] with `body` sent as `media_type`, another kind
    /// of JSON (`application/json-patch+json`).
    pub(crate) async fn send_unchecked_as(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        media_type: &'static str,
    ) -> Result<Answer> {
        let media_type = body.map(|_| (CONTENT_TYPE, media_type));
        self.exchange(method, url, body, media_type.as_slice())
            .await
    }

    /// `answer` when it is a 2xx, else what a write's refusal means.
    pub(crate) fn check_write(&self, answer: Answer, refusals: Refusals) -> Result<Answer> {
        let rejected = match answer.status.as_u16() {
            409 if refusals.conflict_is_head_change => return Err(CodeHostError::HeadChanged),
            401 => refusals.unauthorized_is_rejection,
            403 => refusals.forbidden_is_rejection,
            400 | 405 | 406 | 409 | 422 => true,
            _ => false,
        };
        if rejected {
            return Err(CodeHostError::Rejected {
                host_message: host_message(&answer.body),
            });
        }
        self.check(answer)
    }

    // MARK: - Logs

    /// The end of the plain-text log at `url` (at most [`MAX_LOG_BYTES`]),
    /// which the host may serve through a redirect to a signed URL. That URL
    /// is fetched without any of the account's headers, and only over https;
    /// an expired one is [`CodeHostError::NotFound`].
    pub(crate) async fn get_log(&self, url: Url) -> Result<Vec<u8>> {
        let limit = BodyLimit::Tail(MAX_LOG_BYTES);
        let request = self
            .request(Method::GET, url.clone(), HeaderMap::new())
            .timeout(LOG_TIMEOUT);
        let reply = self.send(request, limit).await?;
        if !reply.status.is_redirection() {
            return Ok(self.check(reply)?.body);
        }
        let signed = header(&reply.headers, LOCATION.as_str())
            .and_then(|location| url.join(location.trim()).ok())
            .filter(is_https)
            .ok_or_else(|| {
                CodeHostError::invalid_response("the log's download link is not https")
            })?;
        self.download_log(signed).await
    }

    /// The end of the log at `signed`, asked without any of the account's
    /// headers: the URL is the credential.
    async fn download_log(&self, signed: Url) -> Result<Vec<u8>> {
        let request = self.http.get(signed).timeout(LOG_TIMEOUT);
        let reply = audit::scope::credential(
            NetworkAuditCredentialKind::Unauthenticated,
            self.send(request, BodyLimit::Tail(MAX_LOG_BYTES)),
        )
        .await?;
        match reply.status.as_u16() {
            200..=299 => Ok(reply.body),
            403 | 404 | 410 => Err(CodeHostError::NotFound),
            status => Err(CodeHostError::Server { status }),
        }
    }

    // MARK: - Exchange

    async fn exchange(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        extra: &[(HeaderName, &'static str)],
    ) -> Result<Answer> {
        let headers = extra
            .iter()
            .map(|(name, value)| (name.clone(), HeaderValue::from_static(value)))
            .collect();
        self.exchange_with(method, url, body, headers).await
    }

    /// Sends one request and follows the redirects that stay on the account's
    /// origin: every one for a read, only those that keep the method (307,
    /// 308) for a write. Any other redirect is the answer.
    async fn exchange_with(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        extra: HeaderMap,
    ) -> Result<Answer> {
        let mut url = url;
        for _ in 0..=MAX_REDIRECTS {
            let mut request = self
                .request(method.clone(), url.clone(), extra.clone())
                .header(ACCEPT_ENCODING, "gzip");
            if let Some(body) = body {
                if !extra.contains_key(CONTENT_TYPE) {
                    request = request.header(CONTENT_TYPE, JSON);
                }
                request = request.body(body.to_string());
            }
            let answer = self.send(request, BodyLimit::Whole(MAX_BODY_BYTES)).await?;
            let follows = match answer.status.as_u16() {
                307 | 308 => true,
                301..=303 => method == Method::GET,
                _ => false,
            };
            let target = header(&answer.headers, LOCATION.as_str())
                .filter(|_| follows)
                .and_then(|location| url.join(location.trim()).ok());
            match target {
                Some(target) if self.is_own_origin(&target) => url = target,
                Some(_) => {
                    logging::error(target::CODE_HOST, || {
                        format!("{}: refused a redirect to another server", self.kind.slug())
                    });
                    return Ok(answer);
                }
                None => return Ok(answer),
            }
        }
        Err(CodeHostError::invalid_response("too many redirects"))
    }

    /// A request carrying the account's headers, `extra` replacing them. Only
    /// for a URL on the account's origin.
    fn request(&self, method: Method, url: Url, extra: HeaderMap) -> reqwest::RequestBuilder {
        let mut headers = HeaderMap::new();
        // Every URL is built from `base` or checked against it; a mistake
        // must cost a 401, not the token.
        if self.is_own_origin(&url) {
            headers = self.headers.clone();
        }
        headers.extend(extra);
        self.http.request(method, url).headers(headers)
    }

    async fn send(&self, request: reqwest::RequestBuilder, limit: BodyLimit) -> Result<Answer> {
        send_private(
            request,
            self.debug_logger.as_deref(),
            self.kind.slug(),
            limit,
        )
        .await
        .map(Answer::from)
        .map_err(|failure| {
            if failure.offline {
                CodeHostError::Offline
            } else {
                CodeHostError::Network {
                    detail: failure.detail,
                }
            }
        })
    }

    fn is_own_origin(&self, url: &Url) -> bool {
        url.origin() == self.base.origin()
    }

    /// `answer` when it is a 2xx, else what its status means.
    pub(crate) fn check(&self, answer: Answer) -> Result<Answer> {
        match status_error(&answer, self.now_ms()) {
            Some(error) => Err(error),
            None => Ok(answer),
        }
    }
}

fn is_https(url: &Url) -> bool {
    url.scheme() == "https" && url.host_str().is_some_and(|host| !host.is_empty())
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

pub(crate) fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|err| {
        // serde_json quotes the offending value in a few of its messages: the
        // kind and the place are enough, and name nothing.
        let kind = if err.is_data() {
            "a field is missing or has another type"
        } else {
            "not JSON"
        };
        CodeHostError::invalid_response(format!(
            "{kind} (line {}, column {})",
            err.line(),
            err.column()
        ))
    })
}

/// `None` for a 2xx, else what the status means.
fn status_error(answer: &Answer, now_ms: i64) -> Option<CodeHostError> {
    let rate_limited = || CodeHostError::RateLimited {
        retry_after_secs: retry_after_secs(&answer.headers, now_ms),
    };
    Some(match answer.status.as_u16() {
        200..=299 => return None,
        401 => CodeHostError::InvalidToken,
        403 => {
            if let Some(sso) = answer.header("x-github-sso") {
                return Some(CodeHostError::SsoRequired {
                    authorization_url: sso
                        .split(';')
                        .find_map(|part| part.trim().strip_prefix("url="))
                        .and_then(|url| super::model::web_url(Some(url))),
                });
            }
            // GitHub: the primary limit says none remain; a secondary one
            // says how long to wait.
            if answer.header("x-ratelimit-remaining") == Some("0")
                || answer.headers.contains_key(RETRY_AFTER)
            {
                return Some(rate_limited());
            }
            CodeHostError::MissingScope
        }
        404 => CodeHostError::NotFound,
        429 => rate_limited(),
        status => CodeHostError::Server { status },
    })
}

/// Seconds to wait: `Retry-After`, else a reset time (`X-RateLimit-Reset` on
/// GitHub, `RateLimit-Reset` on GitLab) from now, never negative.
fn retry_after_secs(headers: &HeaderMap, now_ms: i64) -> Option<i64> {
    let number = |name: &str| header(headers, name)?.trim().parse::<i64>().ok();
    if let Some(seconds) = number(RETRY_AFTER.as_str()) {
        return Some(seconds.max(0));
    }
    let reset = number("x-ratelimit-reset").or_else(|| number("ratelimit-reset"))?;
    Some(reset.saturating_sub(now_ms.div_euclid(1_000)).max(0))
}

/// The `rel="next"` target of a `Link` header (RFC 8288).
fn next_link(headers: &HeaderMap) -> Option<&str> {
    header(headers, LINK.as_str())?.split(',').find_map(|part| {
        let mut sections = part.split(';').map(str::trim);
        let target = sections.next()?.strip_prefix('<')?.strip_suffix('>')?;
        sections
            .any(|parameter| {
                let compact = parameter.replace(' ', "").to_ascii_lowercase();
                matches!(compact.as_str(), "rel=\"next\"" | "rel=next")
            })
            .then_some(target)
    })
}

/// The page GitLab says comes next; its header is blank on the last one.
fn next_page_number(headers: &HeaderMap) -> Option<u32> {
    header(headers, "x-next-page")?.trim().parse().ok()
}

/// `url` with its `page` parameter set to `page`.
fn with_page(url: &Url, page: u32) -> Url {
    let others: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(name, _)| name != "page")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    let mut next = url.clone();
    next.query_pairs_mut()
        .clear()
        .extend_pairs(others)
        .append_pair("page", &page.to_string());
    next
}

/// The host's reason in an error answer: GitHub's `message` and each
/// `errors[].message`, GitLab's `message` (a text, a list, or a list per
/// field) or `error`, Azure DevOps' `message`. One line of at most 300
/// characters; `None` when there is none.
pub(crate) fn host_message(body: &[u8]) -> Option<String> {
    fn texts(value: &Value) -> Vec<String> {
        match value {
            Value::String(text) => vec![text.clone()],
            Value::Array(items) => items.iter().flat_map(texts).collect(),
            Value::Object(fields) => match fields.get("message") {
                Some(Value::String(message)) => vec![message.clone()],
                _ => fields
                    .iter()
                    .flat_map(|(field, value)| {
                        texts(value)
                            .into_iter()
                            .map(move |text| format!("{field} {text}"))
                    })
                    .collect(),
            },
            _ => Vec::new(),
        }
    }

    let answer: Value = serde_json::from_slice(body).ok()?;
    let mut parts = answer.get("message").map(texts).unwrap_or_default();
    if parts.is_empty() {
        parts = answer.get("error").map(texts).unwrap_or_default();
    }
    if let Some(Value::Array(errors)) = answer.get("errors") {
        parts.extend(errors.iter().filter_map(|error| match error {
            Value::String(text) => Some(text.clone()),
            other => other.get("message")?.as_str().map(str::to_string),
        }));
    }
    let text = parts
        .iter()
        .map(|part| part.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then(|| text.chars().take(MAX_HOST_MESSAGE_CHARS).collect())
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
