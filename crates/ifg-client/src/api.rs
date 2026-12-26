//! Extended raw API transport for `ifg api`.
//!
//! This sits alongside [`crate::http::Client::raw`] and preserves its retry and
//! idempotency rules, while adding custom request headers, response metadata
//! for `--include`, and same-origin-only redirects. Request bodies and header
//! values are never logged.

use std::time::Instant;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::{Method, StatusCode, Version};
use serde_json::Value;

use crate::error::{self, Error};
use crate::http::{is_retryable, is_retryable_write, join_path, Client};

/// Headers whose value ifg owns. Callers cannot override authentication,
/// session, host/framing or idempotency headers through `-H`.
pub const RESERVED_REQUEST_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "host",
    "idempotency-key",
    "x-ironforge-session",
    "x-ironforge-session-secret",
    "x-ironforge-grant-exchange",
    "content-length",
    "transfer-encoding",
    "connection",
    "upgrade",
    "te",
    "trailer",
    "expect",
    "x-http-method-override",
    "x-method-override",
];

/// Whether `name` is a header ifg manages itself.
pub fn is_reserved_request_header(name: &str) -> bool {
    RESERVED_REQUEST_HEADERS
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

/// A raw API request. `path` is relative to `/api/v1/` (query included).
pub struct ApiRequest {
    pub method: Method,
    pub path: String,
    pub body: Option<Value>,
    pub headers: Vec<(HeaderName, HeaderValue)>,
}

/// A complete API response, including metadata for `--include` and cache
/// response-policy checks.
pub struct ApiResponse {
    pub status: StatusCode,
    pub version: Version,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Client {
    /// The canonical base URL of this client (scheme, host, port and any
    /// deployment sub-path, without a trailing slash).
    pub fn base_url(&self) -> &url::Url {
        self.base()
    }

    /// Send a raw API request. Retry, idempotency-key and connection-error
    /// rules match [`Client::raw`]: idempotent reads retry on connection
    /// errors, 429/502/503/504; writes retry only when the client carries an
    /// idempotency key. Only the scheme/host/port of the configured instance
    /// may receive credentials across redirects.
    pub async fn send_api(&self, request: &ApiRequest) -> Result<ApiResponse, Error> {
        let url = join_path(self.base(), &request.path)?;
        let prefix = format!("{}/api/v1/", self.base().path().trim_end_matches('/'));
        if url.origin() != self.base().origin()
            || !url.path().starts_with(&prefix)
            || url.fragment().is_some()
        {
            return Err(Error::Config(
                "API path must stay under the selected instance's /api/v1/".into(),
            ));
        }
        let mut content_types = 0usize;
        for (name, _) in &request.headers {
            if is_reserved_request_header(name.as_str()) {
                return Err(Error::Config(format!(
                    "request header '{name}' is managed by ifg and cannot be overridden"
                )));
            }
            if name == CONTENT_TYPE {
                content_types += 1;
            }
        }
        if content_types > 1 {
            return Err(Error::Config(
                "duplicate Content-Type request headers".into(),
            ));
        }

        let body_bytes = match &request.body {
            Some(value) => Some(serde_json::to_vec(value).map_err(|error| {
                Error::Config(format!("could not encode request body: {error}"))
            })?),
            None => None,
        };
        let mut header_map = HeaderMap::new();
        for (name, value) in &request.headers {
            header_map.append(name.clone(), value.clone());
        }
        if body_bytes.is_some() && !header_map.contains_key(CONTENT_TYPE) {
            header_map.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }

        let method = request.method.clone();
        let idempotent = matches!(method, Method::GET | Method::HEAD);
        let keyed = self.idempotency_for(&method).is_some();
        let log_url = {
            let mut clean = url.clone();
            clean.set_query(None);
            clean.set_fragment(None);
            clean
        };
        let max_retries = self.max_retries();
        let mut attempt = 0u32;

        loop {
            let started = Instant::now();
            let mut builder = self
                .api_http()
                .request(method.clone(), url.clone())
                .timeout(self.request_timeout());
            if let Some(token) = self.token_option() {
                builder = builder.bearer_auth(token.expose());
            }
            if let Some(key) = self.idempotency_for(&method) {
                builder = builder.header("Idempotency-Key", key.as_str());
            }
            builder = builder.headers(header_map.clone());
            if let Some(bytes) = &body_bytes {
                builder = builder.body(bytes.clone());
            }

            match builder.send().await {
                Ok(response) => {
                    let status = response.status();
                    tracing::info!(
                        method = %method,
                        url = %log_url,
                        status = status.as_u16(),
                        elapsed = ?started.elapsed(),
                        "request"
                    );
                    let retry_status = if keyed {
                        is_retryable_write(status)
                    } else {
                        idempotent && is_retryable(status)
                    };
                    if retry_status && attempt < max_retries {
                        let retry_after = response.headers().get("Retry-After").cloned();
                        let delay = self.retry_delay(attempt, retry_after.as_ref());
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
                    let headers = response.headers().clone();
                    let version = response.version();
                    if !status.is_success() {
                        let bytes = response
                            .bytes()
                            .await
                            .map_err(|error| Error::Transport(error.without_url()))?;
                        return Err(error::api_error(status.as_u16(), &bytes));
                    }
                    let bytes = response
                        .bytes()
                        .await
                        .map_err(|error| Error::Transport(error.without_url()))?;
                    return Ok(ApiResponse {
                        status,
                        version,
                        headers,
                        body: bytes.into(),
                    });
                }
                Err(error) => {
                    let retry_connection = if keyed {
                        !error.is_timeout() && (error.is_connect() || error.is_request())
                    } else {
                        idempotent && error.is_connect()
                    };
                    if retry_connection && attempt < max_retries {
                        let delay = self.retry_delay(attempt, None);
                        tracing::info!(attempt, ?delay, "retrying connection error");
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(Error::Transport(error.without_url()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_header_names_are_case_insensitive() {
        assert!(is_reserved_request_header("Authorization"));
        assert!(is_reserved_request_header("HOST"));
        assert!(is_reserved_request_header("idempotency-key"));
        assert!(is_reserved_request_header("X-Ironforge-Session-Secret"));
        assert!(!is_reserved_request_header("X-Custom"));
        assert!(!is_reserved_request_header("Accept"));
    }
}
