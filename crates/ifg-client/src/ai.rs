//! AI-oriented aggregate endpoints (`/api/v1/ai/repos/{owner}/{name}/...`).
//!
//! The server builds these objects for agents, and `ifg context --json`
//! prints them unchanged, so every method returns the server's JSON value
//! rather than a display DTO (D5). Fields are documented in the OpenAPI
//! snapshot; `pr_context` has no declared response schema.

use serde_json::Value;

use crate::error::{self, Error};
use crate::http::Client;
use crate::search::urlencode;

/// Query for `ai/repos/{owner}/{name}/tree`. Unset fields are left out so
/// the server defaults apply.
#[derive(Debug, Clone, Default)]
pub struct TreeQuery {
    /// Branch, tag or SHA (default: the default branch).
    pub git_ref: Option<String>,
    /// Subdirectory (default: the root).
    pub path: Option<String>,
    /// Directory levels to descend (server default 1, max 8).
    pub depth: Option<u32>,
    /// Entries per page (server default 200, max 1000).
    pub limit: Option<u64>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
}

/// Query for `ai/repos/{owner}/{name}/search/code`.
#[derive(Debug, Clone, Default)]
pub struct CodeSearchQuery {
    pub q: String,
    /// The index only covers the default branch. Use git_tree for other refs.
    pub git_ref: Option<String>,
    /// Max results (server default 20, max 100).
    pub limit: Option<u64>,
    /// Results to skip (server default 0).
    pub offset: Option<u64>,
    /// Accept a confirmed unborn repository in a guarded default-ref search.
    pub allow_empty: bool,
}

/// File constraints, separate from the text used by the full-text index.
#[derive(Debug, Default)]
pub struct CodeSearchFilters<'a> {
    pub path: Option<&'a str>,
    pub filename: Option<&'a str>,
    pub language: Option<&'a str>,
    pub extension: Option<&'a str>,
    pub size: Option<&'a str>,
    pub location: Option<&'a str>,

    /// Opt into a bounded read of the requested tree, leaving the index untouched.
    pub git_tree: bool,
}

impl CodeSearchFilters<'_> {
    fn advanced(&self) -> [(&'static str, Option<&str>); 3] {
        [
            ("extension", self.extension),
            ("size", self.size),
            ("match", self.location),
        ]
    }
}

/// One code search page: the server's JSON array plus the `x-total-count`
/// header when the server sent it.
#[derive(Debug, Clone)]
pub struct CodeSearchPage {
    pub results: Value,
    pub total: Option<u64>,
    /// Exact commit used for Git-tree search, if acknowledged by the server.
    pub commit_sha: Option<String>,
    /// Stable repository identity for Git-tree search.
    pub repository_id: Option<i64>,
    /// Server confirmed lifecycle protection and a final permission recheck.
    pub scope_guarded: bool,
    /// The server confirmed an unborn repository with no refs.
    pub empty_repository: bool,
}

/// Query for `ai/repos/{owner}/{name}/issues` and `ai/repos/{owner}/{name}/prs`.
/// Unset fields are left out so the server defaults apply.
#[derive(Debug, Clone, Default)]
pub struct AiListQuery {
    /// Issue state (`open` or `closed`; server default `open`) or PR state
    /// (`open`, `closed` or `merged`; server default `open`).
    pub state: Option<String>,
    /// Max results (server default 20).
    pub limit: Option<u64>,
}

/// Query for `ai/repos/{owner}/{name}/pulls/{number}/context`.
#[derive(Debug, Clone, Default)]
pub struct PrContextQuery {
    /// Approximate answer size in tokens (server default 6000, documented
    /// range 500 to 50000). Callers validate the range.
    pub budget: Option<u32>,
}

/// Query for `ai/repos/{owner}/{name}/map`. Unset fields are left out so the
/// server defaults apply.
#[derive(Debug, Clone, Default)]
pub struct MapQuery {
    /// Branch, tag or SHA (default: the default branch).
    pub git_ref: Option<String>,
    /// Subdirectory to map (default: the root).
    pub path: Option<String>,
    /// Token budget (server default 4000, range 64 to 32000). Callers
    /// validate the range; the server answers 400 `INVALID_BUDGET` otherwise.
    pub budget: Option<u32>,
}

/// Query for `ai/repos/{owner}/{name}/symbols`. The server needs `name`,
/// `path`, or both.
#[derive(Debug, Clone, Default)]
pub struct SymbolsQuery {
    /// Symbol name: exact matches first, then prefix matches.
    pub name: Option<String>,
    /// Repository-relative file path: that file's declarations.
    pub path: Option<String>,
    /// Branch, tag or SHA (default: the default branch).
    pub git_ref: Option<String>,
    /// Explicit commit; the server prefers it over `git_ref`.
    pub commit_sha: Option<String>,
    /// Max rows (server default 50, max 200).
    pub limit: Option<u32>,
}

/// Accessor for the AI aggregate endpoints.
pub struct Ai<'a> {
    client: &'a Client,
}

impl Client {
    /// AI aggregate endpoints.
    pub fn ai(&self) -> Ai<'_> {
        Ai { client: self }
    }
}

impl Ai<'_> {
    /// `GET ai/repos/{owner}/{name}/summary`.
    pub async fn summary(&self, owner: &str, name: &str) -> Result<Value, Error> {
        let path = format!("ai/repos/{}/{}/summary", seg(owner), seg(name));
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `GET ai/repos/{owner}/{name}/tree`, one page.
    pub async fn tree(&self, owner: &str, name: &str, query: &TreeQuery) -> Result<Value, Error> {
        let path = with_query(
            format!("ai/repos/{}/{}/tree", seg(owner), seg(name)),
            &[
                ("ref", query.git_ref.clone()),
                ("path", query.path.clone()),
                ("depth", query.depth.map(|v| v.to_string())),
                ("limit", query.limit.map(|v| v.to_string())),
                ("cursor", query.cursor.clone()),
            ],
        );
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `GET ai/repos/{owner}/{name}/search/code`.
    pub async fn search_code(
        &self,
        owner: &str,
        name: &str,
        query: &CodeSearchQuery,
    ) -> Result<CodeSearchPage, Error> {
        self.search_code_filtered(owner, name, query, &CodeSearchFilters::default())
            .await
    }

    /// Require the server to acknowledge file filters or a Git tree request.
    /// Legacy hosts may silently ignore unknown query parameters.
    pub async fn search_code_filtered(
        &self,
        owner: &str,
        name: &str,
        query: &CodeSearchQuery,
        filters: &CodeSearchFilters<'_>,
    ) -> Result<CodeSearchPage, Error> {
        self.search_code_filtered_impl(owner, name, query, filters, None)
            .await
    }

    /// Code search with a bounded response body for explicit multi-repo scans.
    pub async fn search_code_filtered_bounded(
        &self,
        owner: &str,
        name: &str,
        query: &CodeSearchQuery,
        filters: &CodeSearchFilters<'_>,
        max_bytes: usize,
    ) -> Result<CodeSearchPage, Error> {
        self.search_code_filtered_impl(owner, name, query, filters, Some(max_bytes))
            .await
    }

    async fn search_code_filtered_impl(
        &self,
        owner: &str,
        name: &str,
        query: &CodeSearchQuery,
        filters: &CodeSearchFilters<'_>,
        max_bytes: Option<usize>,
    ) -> Result<CodeSearchPage, Error> {
        let advanced = filters.advanced();
        let requested_advanced = advanced.iter().any(|(_, value)| value.is_some());
        let source = if filters.git_tree || requested_advanced {
            Some("git")
        } else if filters.path.is_some() || filters.filename.is_some() || filters.language.is_some()
        {
            Some("index")
        } else {
            None
        };
        let path = with_query(
            format!("ai/repos/{}/{}/search/code", seg(owner), seg(name)),
            &[
                ("q", Some(query.q.clone())),
                ("source", source.map(str::to_owned)),
                ("scoped", max_bytes.map(|_| "true".to_owned())),
                ("allow_empty", query.allow_empty.then(|| "true".to_owned())),
                ("filename", filters.filename.map(str::to_owned)),
                ("path", filters.path.map(str::to_owned)),
                ("language", filters.language.map(str::to_owned)),
                ("extension", filters.extension.map(str::to_owned)),
                ("size", filters.size.map(str::to_owned)),
                ("match", filters.location.map(str::to_owned)),
                ("ref", query.git_ref.clone()),
                ("limit", query.limit.map(|v| v.to_string())),
                ("offset", query.offset.map(|v| v.to_string())),
            ],
        );
        // The total travels in a header, so read the response rather than
        // the body-only helpers.
        let mut response = if let Some(max_bytes) = max_bytes {
            self.client.scoped_response(&path, max_bytes).await?
        } else {
            self.client
                .raw_response(crate::Method::GET, &path, None)
                .await?
        };
        if let Some(expected) = source {
            if response
                .headers()
                .get("x-code-search-source")
                .and_then(|v| v.to_str().ok())
                != Some(expected)
            {
                return Err(Error::Config(
                    "code filters and explicit refs require an updated IronForge server".into(),
                ));
            }
        }
        let acknowledged = response
            .headers()
            .get("x-code-search-filters")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        for (name, value) in advanced {
            if value.is_some() && !acknowledged.split(',').any(|key| key == name) {
                return Err(Error::Config(format!(
                    "server did not confirm --{name}; upgrade IronForge before using this filter"
                )));
            }
        }
        let total = response
            .headers()
            .get("x-total-count")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        let commit_sha = response
            .headers()
            .get("x-code-search-commit")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let repository_id = response
            .headers()
            .get("x-code-search-repo-id")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<i64>().ok());
        let scope_guarded = response
            .headers()
            .get("x-code-search-scoped")
            .and_then(|value| value.to_str().ok())
            == Some("true");
        let empty_repository = response
            .headers()
            .get("x-code-search-empty")
            .and_then(|value| value.to_str().ok())
            == Some("true");
        let bytes = if let Some(max_bytes) = max_bytes {
            if response
                .content_length()
                .is_some_and(|n| n > max_bytes as u64)
            {
                return Err(Error::Config(
                    "code search response exceeded its byte budget".into(),
                ));
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(Error::Transport)? {
                if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
                    return Err(Error::Config(
                        "code search response exceeded its byte budget".into(),
                    ));
                }
                bytes.extend_from_slice(&chunk);
            }
            bytes
        } else {
            response.bytes().await.map_err(Error::Transport)?.to_vec()
        };
        let results = serde_json::from_slice(&bytes).map_err(|source| Error::Decode {
            body_snippet: error::snippet(&bytes),
            source,
        })?;
        Ok(CodeSearchPage {
            results,
            total,
            commit_sha,
            repository_id,
            scope_guarded,
            empty_repository,
        })
    }

    /// `GET ai/repos/{owner}/{name}/pulls/{number}/context` with the server's
    /// default budget (no `budget` parameter is sent).
    pub async fn pr_context(&self, owner: &str, name: &str, number: i64) -> Result<Value, Error> {
        self.pr_context_with(owner, name, number, &PrContextQuery::default())
            .await
    }

    /// `GET ai/repos/{owner}/{name}/pulls/{number}/context` with the given query.
    pub async fn pr_context_with(
        &self,
        owner: &str,
        name: &str,
        number: i64,
        query: &PrContextQuery,
    ) -> Result<Value, Error> {
        let path = with_query(
            format!(
                "ai/repos/{}/{}/pulls/{number}/context",
                seg(owner),
                seg(name)
            ),
            &[("budget", query.budget.map(|v| v.to_string()))],
        );
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `GET ai/repos/{owner}/{name}/map`: a budget-trimmed repository map.
    pub async fn map(&self, owner: &str, name: &str, query: &MapQuery) -> Result<Value, Error> {
        let path = with_query(
            format!("ai/repos/{}/{}/map", seg(owner), seg(name)),
            &[
                ("ref", query.git_ref.clone()),
                ("path", query.path.clone()),
                ("budget", query.budget.map(|v| v.to_string())),
            ],
        );
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `GET ai/repos/{owner}/{name}/symbols`: definitions of one commit.
    pub async fn symbols(
        &self,
        owner: &str,
        name: &str,
        query: &SymbolsQuery,
    ) -> Result<Value, Error> {
        let path = with_query(
            format!("ai/repos/{}/{}/symbols", seg(owner), seg(name)),
            &[
                ("name", query.name.clone()),
                ("path", query.path.clone()),
                ("ref", query.git_ref.clone()),
                ("commit_sha", query.commit_sha.clone()),
                ("limit", query.limit.map(|v| v.to_string())),
            ],
        );
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `POST ai/repos/{owner}/{name}/index`: rebuild the full-text and symbol
    /// index of `commit` (a commit or ref; default: the default branch).
    /// Needs write access. The report counts what was written and pruned.
    pub async fn index(
        &self,
        owner: &str,
        name: &str,
        commit: Option<&str>,
    ) -> Result<Value, Error> {
        let path = format!("ai/repos/{}/{}/index", seg(owner), seg(name));
        let body = match commit {
            Some(commit) => serde_json::json!({ "commit_sha": commit }),
            None => serde_json::json!({}),
        };
        self.client
            .send(crate::Method::POST, &path, Some(&body))
            .await
    }

    /// `GET ai/repos/{owner}/{name}/issues`: the server's array of issue summaries.
    pub async fn issues(
        &self,
        owner: &str,
        name: &str,
        query: &AiListQuery,
    ) -> Result<Value, Error> {
        self.list(owner, name, "issues", query).await
    }

    /// `GET ai/repos/{owner}/{name}/prs`: the server's array of PR summaries.
    pub async fn prs(&self, owner: &str, name: &str, query: &AiListQuery) -> Result<Value, Error> {
        self.list(owner, name, "prs", query).await
    }

    async fn list(
        &self,
        owner: &str,
        name: &str,
        resource: &str,
        query: &AiListQuery,
    ) -> Result<Value, Error> {
        let path = with_query(
            format!("ai/repos/{}/{}/{resource}", seg(owner), seg(name)),
            &[
                ("state", query.state.clone()),
                ("limit", query.limit.map(|v| v.to_string())),
            ],
        );
        self.client.send(crate::Method::GET, &path, None).await
    }
}

fn seg(value: &str) -> String {
    crate::path_segment(value)
}

/// Append the present parameters as a query string.
fn with_query(path: String, params: &[(&str, Option<String>)]) -> String {
    let pairs: Vec<String> = params
        .iter()
        .filter_map(|(key, value)| value.as_ref().map(|v| format!("{key}={}", urlencode(v))))
        .collect();
    if pairs.is_empty() {
        path
    } else {
        format!("{path}?{}", pairs.join("&"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_omits_unset_parameters() {
        assert_eq!(with_query("a".into(), &[("x", None)]), "a");
        assert_eq!(
            with_query(
                "a".into(),
                &[
                    ("q", Some("fn main".into())),
                    ("limit", None),
                    ("offset", Some("20".into()))
                ]
            ),
            "a?q=fn+main&offset=20"
        );
    }
}
