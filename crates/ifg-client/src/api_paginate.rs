//! Pagination for raw `ifg api` requests.
//!
//! Supported response shapes are deliberately narrow so arbitrary JSON fields
//! are never guessed as a next page:
//!
//! * `{"data": [...], "pagination": {"has_next": bool, ...}}` — existing
//!   page-number pagination (`page`/`per_page`), merged `data` arrays;
//! * `{"items": [...], "next_cursor": string|null}` — explicit cursor
//!   pagination (`cursor=<next_cursor>`);
//! * a top-level JSON array — a single page with no next page.
//!
//! The search envelope `{"results": [...], "total": N}` belongs to the
//! `search` commands and is rejected here rather than inferred.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::api::ApiRequest;
use crate::error::Error;
use crate::http::Client;
use crate::pagination::{with_page_params, PER_PAGE};

/// Upper bound on pages fetched by one `--paginate` invocation.
pub const MAX_API_PAGES: usize = 200;

/// Result of a paginated API request.
#[derive(Debug, Clone)]
pub struct ApiPagination {
    /// One item array per fetched page, preserving page boundaries.
    pub pages: Vec<Vec<Value>>,
    /// All items merged page by page.
    pub items: Vec<Value>,
}

#[derive(Debug)]
pub enum ApiPaginationError {
    Client(Error),
    InvalidResponse(String),
    LimitExceeded(usize),
}

impl std::fmt::Display for ApiPaginationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiPaginationError::Client(error) => write!(f, "{error}"),
            ApiPaginationError::InvalidResponse(message) => f.write_str(message),
            ApiPaginationError::LimitExceeded(limit) => {
                write!(f, "pagination exceeded the maximum of {limit} pages")
            }
        }
    }
}

impl std::error::Error for ApiPaginationError {}

impl From<Error> for ApiPaginationError {
    fn from(error: Error) -> Self {
        ApiPaginationError::Client(error)
    }
}

enum NextPage {
    Done,
    Page,
    Cursor(String),
}

struct ParsedPage {
    items: Vec<Value>,
    next: NextPage,
}

/// Fetch all pages of `request` (must be a GET). Collection completes before
/// returning, so a mid-run failure produces no partial result.
pub async fn paginate_api(
    client: &Client,
    request: &ApiRequest,
) -> Result<ApiPagination, ApiPaginationError> {
    if request.method != crate::Method::GET {
        return Err(ApiPaginationError::InvalidResponse(
            "--paginate requires GET".into(),
        ));
    }
    let original = request.path.clone();
    let initial_cursor = query_param_value(&original, "cursor");
    let mut cursor_mode = initial_cursor.is_some();
    let mut current_cursor = initial_cursor.clone();
    let mut seen_cursors = BTreeSet::new();
    if let Some(cursor) = &current_cursor {
        seen_cursors.insert(cursor.clone());
    }
    let mut page_no = 1u64;
    let mut pages = Vec::new();
    let mut items = Vec::new();

    loop {
        let path = if cursor_mode {
            match &current_cursor {
                Some(cursor) => with_cursor_param(&original, cursor),
                None => original.clone(),
            }
        } else {
            with_page_params(&original, page_no, PER_PAGE)
        };
        let page_request = ApiRequest {
            method: crate::Method::GET,
            path,
            body: None,
            headers: request.headers.clone(),
        };
        let response = client
            .send_api(&page_request)
            .await
            .map_err(ApiPaginationError::Client)?;
        let page = parse_api_page(&response.body)?;
        let empty = page.items.is_empty();
        pages.push(page.items.clone());
        items.extend(page.items);
        if empty {
            if !matches!(page.next, NextPage::Done) {
                tracing::warn!(
                    page = page_no,
                    "pagination returned an empty page with a next page; stopping"
                );
            }
            break;
        }
        match page.next {
            NextPage::Done => break,
            NextPage::Page => {
                if pages.len() >= MAX_API_PAGES {
                    return Err(ApiPaginationError::LimitExceeded(MAX_API_PAGES));
                }
                // A page-shaped response keeps its page-mode path even if the
                // first request happened to start in cursor mode.
                cursor_mode = false;
                page_no += 1;
            }
            NextPage::Cursor(cursor) => {
                if pages.len() >= MAX_API_PAGES {
                    return Err(ApiPaginationError::LimitExceeded(MAX_API_PAGES));
                }
                if current_cursor.as_deref() == Some(cursor.as_str())
                    || seen_cursors.contains(&cursor)
                {
                    tracing::warn!(page = page_no, "pagination repeated a cursor; stopping");
                    break;
                }
                seen_cursors.insert(cursor.clone());
                current_cursor = Some(cursor);
                cursor_mode = true;
            }
        }
    }

    Ok(ApiPagination { pages, items })
}

fn parse_api_page(bytes: &[u8]) -> Result<ParsedPage, ApiPaginationError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| {
        ApiPaginationError::InvalidResponse(
            "--paginate requires a JSON response in a supported pagination shape".into(),
        )
    })?;
    match value {
        Value::Array(items) => Ok(ParsedPage {
            items,
            next: NextPage::Done,
        }),
        Value::Object(map) => {
            if let (Some(Value::Array(data)), Some(Value::Object(pagination))) =
                (map.get("data"), map.get("pagination"))
            {
                let has_next = match pagination.get("has_next") {
                    Some(Value::Bool(has_next)) => *has_next,
                    _ => {
                        return Err(ApiPaginationError::InvalidResponse(
                            "unsupported pagination response shape: pagination.has_next must be a boolean"
                                .into(),
                        ))
                    }
                };
                return Ok(ParsedPage {
                    items: data.clone(),
                    next: if has_next {
                        NextPage::Page
                    } else {
                        NextPage::Done
                    },
                });
            }
            if map.get("items").is_some() && map.contains_key("next_cursor") {
                let items = map
                    .get("items")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        ApiPaginationError::InvalidResponse(
                            "unsupported pagination response shape: items must be an array".into(),
                        )
                    })?
                    .clone();
                let next = match map.get("next_cursor") {
                    Some(Value::Null) => NextPage::Done,
                    Some(Value::String(cursor)) if cursor.is_empty() => NextPage::Done,
                    Some(Value::String(cursor)) => NextPage::Cursor(cursor.clone()),
                    _ => {
                        return Err(ApiPaginationError::InvalidResponse(
                            "unsupported pagination response shape: next_cursor must be a string or null"
                                .into(),
                        ))
                    }
                };
                return Ok(ParsedPage { items, next });
            }
            Err(ApiPaginationError::InvalidResponse(
                "unsupported pagination response shape: expected a JSON array, {data, pagination.has_next}, or {items, next_cursor}; results/total envelopes are handled by the search commands".into(),
            ))
        }
        _ => Err(ApiPaginationError::InvalidResponse(
            "unsupported pagination response shape: expected a JSON object or array".into(),
        )),
    }
}

fn query_param_value(path: &str, key: &str) -> Option<String> {
    let (_, query) = path.split_once('?')?;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

fn with_cursor_param(path: &str, cursor: &str) -> String {
    let (base, query) = match path.split_once('?') {
        Some((base, query)) => (base, query),
        None => (path, ""),
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty() && !is_cursor_key(pair))
        .collect();
    let mut query = kept.join("&");
    if !query.is_empty() {
        query.push('&');
    }
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("cursor", cursor);
    query.push_str(&serializer.finish());
    format!("{base}?{query}")
}

fn is_cursor_key(pair: &str) -> bool {
    let raw = pair.split('=').next().unwrap_or_default();
    let decoded = url::form_urlencoded::parse(format!("{raw}=").as_bytes())
        .next()
        .map(|(key, _)| key.into_owned())
        .unwrap_or_default();
    decoded == "cursor"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_param_is_replaced_and_other_params_kept() {
        assert_eq!(with_cursor_param("items", "c1"), "items?cursor=c1");
        assert_eq!(
            with_cursor_param("items?state=open&cursor=old", "c 1"),
            "items?state=open&cursor=c+1"
        );
        assert_eq!(
            with_cursor_param("items?%63ursor=old&x=1", "next"),
            "items?x=1&cursor=next"
        );
        assert_eq!(
            query_param_value("items?x=1&cursor=a%2Fb", "cursor").as_deref(),
            Some("a/b")
        );
    }

    #[test]
    fn page_shapes_are_narrow() {
        let page =
            parse_api_page(br#"{"data":[1,2],"pagination":{"has_next":true,"page":1}}"#).unwrap();
        assert_eq!(page.items.len(), 2);
        assert!(matches!(page.next, NextPage::Page));

        let array = parse_api_page(b"[1,2]").unwrap();
        assert!(matches!(array.next, NextPage::Done));

        let cursor = parse_api_page(br#"{"items":[1],"next_cursor":"c"}"#).unwrap();
        assert!(matches!(cursor.next, NextPage::Cursor(ref c) if c == "c"));

        assert!(parse_api_page(br#"{"results":[1],"total":1}"#).is_err());
        assert!(parse_api_page(br#"{"data":[1],"pagination":{}}"#).is_err());
        assert!(parse_api_page(br#"{"items":[1],"next":"c"}"#).is_err());
        assert!(parse_api_page(b"not json").is_err());
    }
}
