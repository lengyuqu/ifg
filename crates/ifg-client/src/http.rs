//! HTTP layer: request building, bearer auth, retries and error-body parsing
//! (design doc §4.4).
//!
//! Retries happen for idempotent methods (`GET`/`HEAD`) on connection errors
//! and on `429`/`502`/`503`/`504`. A write request is retried only when it
//! carries an [`IdempotencyKey`] (see `ClientBuilder::idempotency_key`): the
//! same key then makes a repeat safe, so it is also retried on dropped
//! connections and on any `5xx` or `429`. Retries are at most three times
//! with exponential backoff plus jitter. A `Retry-After` response header wins
//! over the computed backoff.
//!
//! Timeouts: ordinary API calls get a total per-request timeout. Release
//! asset transfers must not, since a large file legitimately takes longer
//! than any fixed total: downloads instead fail only when the connection
//! stalls (no body bytes for one timeout period), and streamed uploads rely
//! on the connect timeout alone.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{self, Error};
use crate::idempotency::IdempotencyKey;
use crate::Secret;

/// Default request timeout (design doc §4.1).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Default maximum number of retries for idempotent requests (§4.4).
pub const DEFAULT_MAX_RETRIES: u32 = 3;
/// Default first backoff; doubles on every retry (0.5s, 1s, 2s).
pub const DEFAULT_BACKOFF: Duration = Duration::from_millis(500);
/// Upper bound for a single backoff, so a hostile `Retry-After` cannot stall
/// the CLI for minutes.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Upper bound for establishing a connection (capped by the request timeout).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A configured client for one IronForge instance. Cheap to clone: the
/// connection pool and token are shared.
#[derive(Clone)]
pub struct Client {
    base: url::Url,
    /// API calls; each request carries `timeout` as its total limit.
    http: reqwest::Client,
    /// Session credentials must never be forwarded across redirects.
    collab_http: reqwest::Client,
    /// Extended `ifg api` requests: same-origin redirects only, so credentials
    /// are never forwarded to another instance.
    api_http: reqwest::Client,
    /// Asset downloads: no total limit, `timeout` as a per-read idle limit.
    transfer_http: reqwest::Client,
    token: Option<Secret>,
    retry: RetryPolicy,
    timeout: Duration,
    /// Sent as `Idempotency-Key` on write requests of the regular API
    /// transfer. Never on reads, streamed uploads or downloads, or collab
    /// calls: those routes are not covered by the server's key support.
    idempotency_key: Option<IdempotencyKey>,
}

/// How a request is bounded in time (see the module docs).
#[derive(Clone, Copy)]
enum Transfer {
    /// Total timeout for the whole exchange, body included.
    Api,
    /// Scoped read with bounded error bodies and no URL or header logging.
    Scoped(usize),
    /// No total timeout; fails when the response body stalls.
    Download,
    Collab,
}

#[derive(Clone, Debug)]
struct RetryPolicy {
    max_retries: u32,
    initial_backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: DEFAULT_MAX_RETRIES,
            initial_backoff: DEFAULT_BACKOFF,
        }
    }
}

impl RetryPolicy {
    /// Backoff before retry `attempt` (0-based), honoring `Retry-After` when
    /// the server sent one. Jitter is up to +50%.
    fn delay(&self, attempt: u32, retry_after: Option<&HeaderValue>) -> Duration {
        if let Some(secs) = retry_after
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after)
        {
            return secs.min(MAX_BACKOFF);
        }
        let shift = attempt.min(6);
        let base = self
            .initial_backoff
            .checked_mul(1u32 << shift)
            .unwrap_or(MAX_BACKOFF)
            .min(MAX_BACKOFF);
        base + jitter(base)
    }
}

/// `Retry-After` as delta seconds or an HTTP-date (RFC 7231). A date is
/// converted to the delay from now until that instant, floored at zero so a
/// past date retries immediately rather than underflowing.
fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if let Ok(secs) = value.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let when = httpdate::parse_http_date(value).ok()?;
    Some(
        when.duration_since(SystemTime::now())
            .unwrap_or(Duration::ZERO),
    )
}

/// Pseudo-random extra delay in `[0, base/2)`, seeded from the wall clock so
/// no `rand` dependency is needed.
fn jitter(base: Duration) -> Duration {
    // Full timestamp plus pid: subsec_nanos alone repeats with a ~1s period
    // and correlates across processes started in the same tick.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
        ^ (std::process::id() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        | 1;
    let mut x = nanos;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    let frac = (x % 1000) as f32 / 1000.0;
    base.mul_f32(frac / 2.0)
}

/// Builder for [`Client`] (design doc §4.1).
pub struct ClientBuilder {
    base_url: String,
    token: Option<Secret>,
    user_agent: Option<String>,
    timeout: Option<Duration>,
    retry: RetryPolicy,
    idempotency_key: Option<IdempotencyKey>,
}

impl ClientBuilder {
    /// Start configuring a client for `base_url` (scheme + host + optional
    /// sub-path, e.g. `https://forge.example.com`).
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            token: None,
            user_agent: None,
            timeout: None,
            retry: RetryPolicy::default(),
            idempotency_key: None,
        }
    }

    /// Attach a personal access token; requests are anonymous without one.
    pub fn token(mut self, token: Secret) -> Self {
        self.token = Some(token);
        self
    }

    /// Override the `User-Agent` header (the library default is
    /// `ifg-client/<version>`).
    pub fn user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = Some(user_agent.into());
        self
    }

    /// Per-request timeout; defaults to [`DEFAULT_TIMEOUT`].
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Maximum number of retries for idempotent requests; `0` disables
    /// retries. Mainly a knob for tests and scripts.
    pub fn max_retries(mut self, max_retries: u32) -> Self {
        self.retry.max_retries = max_retries;
        self
    }

    /// First backoff between retries. Tests shrink it to keep suites fast.
    pub fn initial_backoff(mut self, initial_backoff: Duration) -> Self {
        self.retry.initial_backoff = initial_backoff;
        self
    }

    /// Send this key as `Idempotency-Key` on every write request of the
    /// regular API transfer (POST, PUT, PATCH, DELETE), and retry those
    /// writes with the same key. The key is never generated here.
    pub fn idempotency_key(mut self, key: IdempotencyKey) -> Self {
        self.idempotency_key = Some(key);
        self
    }

    /// Validate the configuration and build the client.
    pub fn build(self) -> Result<Client, Error> {
        let base = normalize_base_url(&self.base_url)?;
        let user_agent = self
            .user_agent
            .unwrap_or_else(|| concat!("ifg-client/", env!("CARGO_PKG_VERSION")).to_string());
        let timeout = self.timeout.unwrap_or(DEFAULT_TIMEOUT);
        let connect_timeout = timeout.min(CONNECT_TIMEOUT);
        let collab_http = reqwest::Client::builder()
            .user_agent(user_agent.clone())
            .connect_timeout(connect_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(Error::Transport)?;
        let http = reqwest::Client::builder()
            .user_agent(user_agent.clone())
            .connect_timeout(connect_timeout)
            .build()
            .map_err(Error::Transport)?;
        let origin = base.origin();
        let api_http = reqwest::Client::builder()
            .user_agent(user_agent.clone())
            .connect_timeout(connect_timeout)
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() >= 10 {
                    return attempt.error("too many redirects");
                }
                if attempt.url().origin() == origin {
                    attempt.follow()
                } else {
                    attempt.error("refusing to follow a redirect to another origin")
                }
            }))
            .build()
            .map_err(Error::Transport)?;
        // reqwest's read timeout resets on every body chunk, so a slow but
        // moving download never trips it. It is not used for uploads: there
        // it would bound the whole request phase like a total timeout.
        let transfer_http = reqwest::Client::builder()
            .user_agent(user_agent)
            .connect_timeout(connect_timeout)
            .read_timeout(timeout)
            .build()
            .map_err(Error::Transport)?;
        Ok(Client {
            base,
            http,
            collab_http,
            api_http,
            transfer_http,
            token: self.token,
            retry: self.retry,
            timeout,
            idempotency_key: self.idempotency_key,
        })
    }
}

/// Parse and canonicalize a base URL: http(s) only, no query or fragment,
/// no trailing slash on the path.
fn normalize_base_url(base_url: &str) -> Result<url::Url, Error> {
    let url = url::Url::parse(base_url).map_err(|e| Error::Config(format!("invalid URL: {e}")))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(Error::Config(format!(
            "unsupported scheme '{}': use http or https",
            url.scheme()
        )));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(Error::Config(
            "base URL must not carry a query or fragment".into(),
        ));
    }
    // Credentials belong in IRONFORGE_PAT, never in a URL that is logged or
    // shown in error messages. Reject userinfo outright so no secret can leak
    // through `url.as_str()`.
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Error::Config(
            "base URL must not contain credentials; use IRONFORGE_PAT".into(),
        ));
    }
    let mut url = url;
    while url.path().len() > 1 && url.path().ends_with('/') {
        let trimmed = url.path().trim_end_matches('/').to_string();
        url.set_path(&trimmed);
    }
    Ok(url)
}

/// Append `path` (relative to `/api/v1/`) to a base URL. A leading `/` and a
/// redundant `api/v1/` prefix are tolerated; the path may already carry a
/// query string. Built by string concatenation and parsed once: `set_path`
/// would percent-encode a query string embedded in the path.
pub(crate) fn join_path(base: &url::Url, path: &str) -> Result<url::Url, Error> {
    let mut path = path.trim_start_matches('/');
    if let Some(rest) = path.strip_prefix("api/v1/") {
        path = rest;
    }
    let mut url = base.as_str().to_string();
    if !url.ends_with('/') {
        url.push('/');
    }
    url.push_str("api/v1/");
    url.push_str(path);
    url::Url::parse(&url).map_err(|e| Error::Config(format!("invalid API path '{path}': {e}")))
}

impl Client {
    /// Reuse this client's configuration and pool with automatic retries disabled.
    pub fn without_retries(mut self) -> Self {
        self.retry.max_retries = 0;
        self
    }

    pub(crate) fn base(&self) -> &url::Url {
        &self.base
    }

    pub(crate) fn api_http(&self) -> &reqwest::Client {
        &self.api_http
    }

    pub(crate) fn no_redirect_http(&self) -> &reqwest::Client {
        &self.collab_http
    }

    pub(crate) fn with_org_grant_token(&self, token: Secret) -> Self {
        let mut scoped = self.clone();
        scoped.token = Some(token);
        scoped.api_http = self.collab_http.clone();
        scoped.http = self.collab_http.clone();
        scoped.transfer_http = self.collab_http.clone();
        scoped
    }

    pub(crate) fn token_option(&self) -> Option<&Secret> {
        self.token.as_ref()
    }

    pub(crate) fn request_timeout(&self) -> Duration {
        self.timeout
    }

    pub(crate) fn max_retries(&self) -> u32 {
        self.retry.max_retries
    }

    pub(crate) fn retry_delay(&self, attempt: u32, retry_after: Option<&HeaderValue>) -> Duration {
        self.retry.delay(attempt, retry_after)
    }

    pub(crate) fn idempotency_for(&self, method: &reqwest::Method) -> Option<&IdempotencyKey> {
        self.idempotency_key.as_ref().filter(|_| is_write(method))
    }

    /// First-party OAuth device flow. Never attach credentials, follow redirects,
    /// log form data or include a response snippet in a decode error.
    pub async fn device_grant(&self, device: Option<&str>) -> Result<Value, Error> {
        let mut form = vec![("client_id", "ifg")];
        let path = if let Some(code) = device {
            form.push(("grant_type", "urn:ietf:params:oauth:grant-type:device_code"));
            form.push(("device_code", code));
            "oauth/token"
        } else {
            form.push(("scope", "repo user"));
            "oauth/device/code"
        };
        let response = self
            .collab_http
            .post(join_path(&self.base, path)?)
            .timeout(self.timeout)
            .form(&form)
            .send()
            .await
            .map_err(Error::Transport)?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(Error::Transport)?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|source| Error::Decode {
            body_snippet: "[redacted]".into(),
            source,
        })?;
        if status.is_success() || (status.as_u16() == 400 && value["error"].is_string()) {
            Ok(value)
        } else {
            Err(error::api_error(status.as_u16(), b""))
        }
    }

    /// Start building a client for `base_url`.
    pub fn builder(base_url: impl Into<String>) -> ClientBuilder {
        ClientBuilder::new(base_url)
    }

    /// Iterate over the pages of a GET list endpoint (design doc §4.3).
    pub fn paginate<T: DeserializeOwned>(
        &self,
        path: impl Into<String>,
    ) -> crate::pagination::Paginator<T> {
        crate::pagination::Paginator::new_with_body(self, reqwest::Method::GET, path, None)
    }

    /// Same as [`Client::paginate`], for list endpoints that take a body.
    pub fn paginate_with_body<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: impl Into<String>,
        body: Value,
    ) -> crate::pagination::Paginator<T> {
        crate::pagination::Paginator::new_with_body(self, method, path, Some(body))
    }

    /// Discover build provenance and versioned capabilities when the server
    /// supports its authenticated discovery endpoint.
    pub async fn capabilities(&self) -> Result<Value, Error> {
        self.send(reqwest::Method::GET, "collaboration/capabilities", None)
            .await
    }

    /// `GET /repos/{owner}/{name}/collaboration/capabilities`: the same
    /// contract plus the caller's access to that repository.
    pub async fn repo_capabilities(&self, owner: &str, name: &str) -> Result<Value, Error> {
        let path = format!(
            "{}/collaboration/capabilities",
            crate::repos::repo_path(owner, name)
        );
        self.send(reqwest::Method::GET, &path, None).await
    }

    /// `GET /health` — outside `/api/v1/`. Returns the parsed JSON body
    /// (includes `version`; D10 uses it for server-version checks). A
    /// degraded `503` still parses, because "server is up" is the signal
    /// callers want.
    pub async fn health(&self) -> Result<serde_json::Value, Error> {
        // Build "/health" relative to the base path ("/" or "/forge"),
        // avoiding the double slash that falls into the SPA catch-all.
        let mut path = self.base.path().to_string();
        if !path.ends_with('/') {
            path.push('/');
        }
        path.push_str("health");
        let mut url = self.base.clone();
        url.set_path(&path);
        let response = self
            .http
            .get(url)
            .timeout(self.timeout)
            .send()
            .await
            .map_err(Error::Transport)?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(Error::Transport)?;
        match serde_json::from_slice(&bytes) {
            Ok(value) => Ok(value),
            Err(source) => {
                if !status.is_success() {
                    Err(error::api_error(status.as_u16(), &bytes))
                } else {
                    Err(Error::Decode {
                        body_snippet: error::snippet(&bytes),
                        source,
                    })
                }
            }
        }
    }

    /// Issue a request and decode the JSON body into `T`.
    pub async fn send<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T, Error> {
        let bytes = self.raw(method, path, body).await?;
        serde_json::from_slice(&bytes).map_err(|source| Error::Decode {
            body_snippet: error::snippet(&bytes),
            source,
        })
    }

    /// Issue a request and return the raw response body bytes. This is the
    /// `ifg api` pass-through (D5: the server's bytes, never re-serialized
    /// through a DTO).
    pub async fn raw(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Vec<u8>, Error> {
        let response = self.raw_response(method, path, body).await?;
        let bytes = response.bytes().await.map_err(Error::Transport)?;
        // `Bytes -> Vec<u8>` hands over the buffer when it is uniquely owned,
        // avoiding a second full copy for large `ifg api` responses.
        Ok(bytes.into())
    }

    /// Issue a request and return the un-read `reqwest::Response` — for
    /// streaming bodies (release asset downloads). Error bodies are still
    /// parsed into [`Error::Api`].
    pub async fn raw_response(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<reqwest::Response, Error> {
        self.send_with_retry(method, path, body, Transfer::Api, None)
            .await
    }

    pub(crate) async fn scoped_response(
        &self,
        path: &str,
        max_error_bytes: usize,
    ) -> Result<reqwest::Response, Error> {
        self.send_with_retry(
            reqwest::Method::GET,
            path,
            None,
            Transfer::Scoped(max_error_bytes),
            None,
        )
        .await
    }

    /// `GET` a large body (release asset download) without a total timeout;
    /// reading fails only if the body stalls for one timeout period.
    pub(crate) async fn download_response(&self, path: &str) -> Result<reqwest::Response, Error> {
        self.send_with_retry(reqwest::Method::GET, path, None, Transfer::Download, None)
            .await
    }

    pub(crate) async fn collab_raw(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        session: Option<&crate::collab::SessionCredentials>,
    ) -> Result<Vec<u8>, Error> {
        let response = self
            .send_with_retry(method, path, body, Transfer::Collab, session)
            .await?;
        Ok(response.bytes().await.map_err(Error::Transport)?.to_vec())
    }

    async fn send_with_retry(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        transfer: Transfer,
        session: Option<&crate::collab::SessionCredentials>,
    ) -> Result<reqwest::Response, Error> {
        let url = join_path(&self.base, path)?;
        let idempotent = matches!(method, reqwest::Method::GET | reqwest::Method::HEAD);
        // Only regular API writes carry the key; see `ClientBuilder::idempotency_key`.
        let keyed = match (&self.idempotency_key, transfer) {
            (Some(key), Transfer::Api) if is_write(&method) => Some(key),
            _ => None,
        };
        let mut attempt: u32 = 0;

        loop {
            let started = std::time::Instant::now();
            let mut request = match transfer {
                Transfer::Api | Transfer::Scoped(_) => self
                    .http
                    .request(method.clone(), url.clone())
                    .timeout(self.timeout),
                Transfer::Download => self.transfer_http.request(method.clone(), url.clone()),
                Transfer::Collab => self
                    .collab_http
                    .request(method.clone(), url.clone())
                    .timeout(self.timeout),
            };
            if let Some(token) = &self.token {
                request = request.bearer_auth(token.expose());
            }
            if let Some(session) = session {
                request = request
                    .header("X-Ironforge-Session", &session.id)
                    .header("X-Ironforge-Session-Secret", session.secret.expose());
            }
            if let Some(key) = keyed {
                request = request.header("Idempotency-Key", key.as_str());
            }
            if let Some(body) = body {
                request = request.json(body);
            }

            let response = request.send().await;
            match response {
                Ok(response) => {
                    let status = response.status();
                    if matches!(transfer, Transfer::Scoped(_)) {
                        tracing::info!(method = %method, status = status.as_u16(), elapsed = ?started.elapsed(), "scoped request");
                    } else {
                        tracing::info!(method = %method, url = %url, status = status.as_u16(), elapsed = ?started.elapsed(), "request");
                    }
                    let retry_status = if keyed.is_some() {
                        is_retryable_write(status)
                    } else {
                        idempotent && is_retryable(status)
                    };
                    if retry_status && attempt < self.retry.max_retries {
                        let headers = response.headers().clone();
                        let delay = self.retry.delay(attempt, headers.get("Retry-After"));
                        tracing::info!(
                            status = status.as_u16(),
                            attempt,
                            ?delay,
                            "retrying idempotent request"
                        );
                        drop(response);
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                        continue;
                    }
                    if !matches!(transfer, Transfer::Scoped(_)) {
                        tracing::debug!(headers = ?masked(response.headers()), "response headers");
                    }
                    if !status.is_success() {
                        let bytes = if let Transfer::Scoped(max) = transfer {
                            let mut response = response;
                            let mut bytes = Vec::new();
                            while let Some(chunk) =
                                response.chunk().await.map_err(Error::Transport)?
                            {
                                if chunk.len() > max.saturating_sub(bytes.len()) {
                                    return Err(Error::Api {
                                        status: status.as_u16(),
                                        code: None,
                                        message:
                                            "scoped request failed with an oversized error response"
                                                .into(),
                                        request_id: None,
                                        reason: None,
                                        hint: None,
                                        details: None,
                                    });
                                }
                                bytes.extend_from_slice(&chunk);
                            }
                            bytes
                        } else {
                            response.bytes().await.map_err(Error::Transport)?.to_vec()
                        };
                        let mut err = error::api_error(status.as_u16(), &bytes);
                        if matches!(transfer, Transfer::Collab) {
                            if let Error::Api {
                                code,
                                message,
                                request_id,
                                ..
                            } = &mut err
                            {
                                if code.is_none() {
                                    *message = "unstructured collaboration error response".into();
                                }
                                if let Some(session) =
                                    session.filter(|s| !s.secret.expose().is_empty())
                                {
                                    *message =
                                        message.replace(session.secret.expose(), "[REDACTED]");
                                    if let Some(id) = request_id {
                                        *id = id.replace(session.secret.expose(), "[REDACTED]");
                                    }
                                    if let Some(code) = code.as_mut() {
                                        *code = code.replace(session.secret.expose(), "[REDACTED]");
                                    }
                                }
                                if let Some(code) = code.as_ref() {
                                    *message = format!("{message} [{code}]");
                                }
                            }
                        }
                        return Err(err);
                    }
                    return Ok(response);
                }
                Err(e) => {
                    // A keyed write whose connection dropped may or may not
                    // have been applied; the same key makes the repeat safe.
                    // Timeouts are not retried: the whole exchange already
                    // used its budget.
                    let retry_connection = if keyed.is_some() {
                        !e.is_timeout() && (e.is_connect() || e.is_request())
                    } else {
                        idempotent && e.is_connect()
                    };
                    if retry_connection && attempt < self.retry.max_retries {
                        let delay = self.retry.delay(attempt, None);
                        if matches!(transfer, Transfer::Scoped(_)) {
                            tracing::info!(attempt, ?delay, "retrying scoped connection error");
                        } else {
                            tracing::info!(error = %e, attempt, ?delay, "retrying connection error");
                        }
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(Error::Transport(e));
                }
            }
        }
    }

    /// Send a multipart upload (issue/PR attachments). Uses the transfer
    /// client (no total timeout); the optional idempotency key is only sent
    /// when the caller enables it for a body small enough for the server's
    /// idempotency buffer.
    pub(crate) async fn send_multipart_raw(
        &self,
        path: &str,
        form: reqwest::multipart::Form,
        allow_idempotency: bool,
        recovery_header: Option<&str>,
    ) -> Result<reqwest::Response, Error> {
        let url = join_path(&self.base, path)?;
        let started = std::time::Instant::now();
        let mut request = self.transfer_http.post(url.clone()).multipart(form);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token.expose());
        }
        if let Some(header) = recovery_header {
            request = request.header("X-Ironforge-Write-Recovery", header);
        }
        if allow_idempotency {
            if let Some(key) = &self.idempotency_key {
                request = request.header("Idempotency-Key", key.as_str());
            }
        }
        let response = request.send().await.map_err(Error::Transport)?;
        let status = response.status();
        tracing::info!(
            method = "upload",
            url = %url,
            status = status.as_u16(),
            elapsed = ?started.elapsed(),
            "request"
        );
        if !status.is_success() {
            let bytes = response.bytes().await.map_err(Error::Transport)?;
            return Err(error::api_error(status.as_u16(), &bytes));
        }
        Ok(response)
    }

    /// Send a streaming request body (release asset upload, design doc
    /// §4.5: never buffer the whole file in memory). Stream bodies cannot be
    /// cloned, so there is no retry: a failure surfaces and the caller
    /// retries explicitly. Only the connect timeout applies: the upload plus
    /// the server's processing of a large file has no meaningful upper bound.
    /// The idempotency key is never sent here.
    pub(crate) async fn raw_with_stream_body(
        &self,
        method: reqwest::Method,
        path: &str,
        body: reqwest::Body,
        content_type: &str,
        extra_headers: &[(HeaderName, HeaderValue)],
    ) -> Result<reqwest::Response, Error> {
        let url = join_path(&self.base, path)?;
        let started = std::time::Instant::now();
        let mut request = self.http.request(method, url.clone());
        if let Some(token) = &self.token {
            request = request.bearer_auth(token.expose());
        }
        request = request
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(body);
        for (name, value) in extra_headers {
            request = request.header(name, value);
        }
        let response = request.send().await.map_err(Error::Transport)?;
        let status = response.status();
        tracing::info!(
            method = "upload",
            url = %url,
            status = status.as_u16(),
            elapsed = ?started.elapsed(),
            "request"
        );
        if !status.is_success() {
            let bytes = response.bytes().await.map_err(Error::Transport)?;
            return Err(error::api_error(status.as_u16(), &bytes));
        }
        Ok(response)
    }
}

pub(crate) fn is_retryable(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 429 | 502 | 503 | 504)
}

/// Retry rule for a keyed write: any server error and rate limiting. The key
/// makes the repeat safe whichever status the first attempt produced.
pub(crate) fn is_retryable_write(status: reqwest::StatusCode) -> bool {
    status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS
}

/// Methods that change server state.
fn is_write(method: &reqwest::Method) -> bool {
    matches!(
        *method,
        reqwest::Method::POST
            | reqwest::Method::PUT
            | reqwest::Method::PATCH
            | reqwest::Method::DELETE
    )
}

/// Header map with the `Authorization` value reduced to `Bearer <prefix>…`,
/// safe to log (design doc §5.6).
fn masked(headers: &HeaderMap) -> HeaderMap {
    let mut copy = headers.clone();
    if let Some(value) = copy.get(AUTHORIZATION).cloned() {
        if let Ok(text) = value.to_str() {
            let redacted = match text.strip_prefix("Bearer ") {
                Some(token) => {
                    // ASCII dots: header values must stay to_str()-able.
                    let visible: String = token.chars().take(8).collect();
                    format!("Bearer {visible}...")
                }
                None => "[REDACTED]".to_string(),
            };
            if let Ok(v) = HeaderValue::from_str(&redacted) {
                copy.insert(AUTHORIZATION, v);
            }
        }
    }
    copy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_path_appends_api_v1_and_tolerates_prefixes() {
        let base = url::Url::parse("https://forge.example.com").unwrap();
        assert_eq!(
            join_path(&base, "users/me").unwrap().as_str(),
            "https://forge.example.com/api/v1/users/me"
        );
        assert_eq!(
            join_path(&base, "/users/me").unwrap().as_str(),
            "https://forge.example.com/api/v1/users/me"
        );
        assert_eq!(
            join_path(&base, "/api/v1/users/me").unwrap().as_str(),
            "https://forge.example.com/api/v1/users/me"
        );
        assert_eq!(
            join_path(&base, "repos?page=2").unwrap().as_str(),
            "https://forge.example.com/api/v1/repos?page=2"
        );
    }

    #[test]
    fn join_path_keeps_sub_path_deployments() {
        let base = url::Url::parse("https://example.com/forge").unwrap();
        assert_eq!(
            join_path(&base, "users/me").unwrap().as_str(),
            "https://example.com/forge/api/v1/users/me"
        );
    }

    #[test]
    fn normalize_base_url_rejects_bad_input() {
        assert!(normalize_base_url("ftp://x").is_err());
        assert!(normalize_base_url("not a url").is_err());
        assert!(normalize_base_url("https://x/?q=1").is_err());
        assert!(normalize_base_url("https://user:pass@x").is_err());
        assert!(normalize_base_url("https://user@x").is_err());
        let base = normalize_base_url("https://x/forge/").unwrap();
        assert_eq!(base.path(), "/forge");
    }

    #[test]
    fn masked_authorization_keeps_only_prefix() {
        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_static("Bearer ifp_0123456789abcdef"),
        );
        let masked = masked(&headers);
        assert_eq!(
            masked.get(AUTHORIZATION).unwrap().to_str().unwrap(),
            "Bearer ifp_0123..."
        );
    }

    #[test]
    fn retry_after_is_parsed_in_seconds() {
        assert_eq!(parse_retry_after("2"), Some(Duration::from_secs(2)));
        assert_eq!(parse_retry_after("0"), Some(Duration::from_secs(0)));
        assert_eq!(parse_retry_after("soon"), None);
    }

    #[test]
    fn retry_after_accepts_http_dates() {
        let now = SystemTime::now();
        let future = httpdate::fmt_http_date(now + Duration::from_secs(120));
        let delay = parse_retry_after(&future).expect("future date parses");
        assert!(delay <= Duration::from_secs(120));
        assert!(delay >= Duration::from_secs(115), "delay was {delay:?}");
        // A date already in the past retries immediately, never underflows.
        let past = httpdate::fmt_http_date(now - Duration::from_secs(120));
        assert_eq!(parse_retry_after(&past), Some(Duration::ZERO));
        assert_eq!(parse_retry_after("not-a-date"), None);
    }

    #[test]
    fn backoff_grows_and_stays_capped() {
        let policy = RetryPolicy {
            max_retries: 3,
            initial_backoff: Duration::from_millis(500),
        };
        let first = policy.delay(0, None);
        assert!(first >= Duration::from_millis(500));
        assert!(first <= Duration::from_millis(750));
        let second = policy.delay(1, None);
        assert!(second >= Duration::from_secs(1));
        let capped = policy.delay(9, None);
        assert!(capped <= MAX_BACKOFF + MAX_BACKOFF / 2);
        assert_eq!(
            policy.delay(0, Some(&HeaderValue::from_static("7"))),
            Duration::from_secs(7)
        );
    }
}
