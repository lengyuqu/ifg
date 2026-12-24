//! MCP server manifest registry endpoints.
//!
//! Two views of the same registry:
//!
//! - cross-repository discovery (`GET /mcp-servers`) lists manifests published
//!   in repositories the caller may read;
//! - per-repository reads and publishing live under
//!   `GET/POST /repos/{owner}/{name}/mcp-servers`.
//!
//! A server is named `namespace/server`, two path segments. Every response is
//! returned as the server's JSON unchanged; the registry only stores metadata
//! and nothing here executes or installs a server.

use serde_json::{json, Value};

use crate::collab::segment;
use crate::{Client, Error, Method};

/// Query for `GET /mcp-servers` (cross-repository discovery).
#[derive(Debug, Clone, Default)]
pub struct McpDiscoveryQuery<'a> {
    /// Case-insensitive substring of the name or description.
    pub q: Option<&'a str>,
    /// Only manifests published in repositories owned by this user or org.
    pub owner: Option<&'a str>,
    /// Only manifests published in a repository with this name.
    pub repo: Option<&'a str>,
    /// Entries per page: 1..=100.
    pub limit: Option<usize>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<&'a str>,
}

impl McpDiscoveryQuery<'_> {
    /// The query string for one request, without the leading `?`.
    pub fn to_query_string(&self) -> String {
        let mut pairs: Vec<String> = Vec::new();
        let mut push = |key: &str, value: Option<String>| {
            if let Some(value) = value {
                pairs.push(format!("{key}={value}"));
            }
        };
        push("q", self.q.map(encode));
        push("owner", self.owner.map(encode));
        push("repo", self.repo.map(encode));
        push("limit", self.limit.map(|limit| limit.to_string()));
        push("cursor", self.cursor.map(encode));
        pairs.join("&")
    }
}

fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

/// Parse `namespace/server` into its two path segments. Exactly one `/` is
/// required and neither side may be empty or carry whitespace/control bytes.
pub fn split_server_name(name: &str) -> Result<(&str, &str), Error> {
    let (namespace, rest) = name.split_once('/').ok_or_else(|| {
        Error::Config(format!(
            "invalid MCP server name {name:?}: expected namespace/server"
        ))
    })?;
    let valid = !namespace.is_empty()
        && !rest.is_empty()
        && !rest.contains('/')
        && !name.chars().any(|ch| ch.is_control() || ch.is_whitespace());
    if !valid {
        return Err(Error::Config(format!(
            "invalid MCP server name {name:?}: expected exactly namespace/server with no spaces or control characters"
        )));
    }
    Ok((namespace, rest))
}

fn registry_path(owner: &str, repo: &str) -> String {
    format!("repos/{}/{}/mcp-servers", segment(owner), segment(repo))
}

fn server_path(owner: &str, repo: &str, name: &str) -> Result<String, Error> {
    let (namespace, server) = split_server_name(name)?;
    Ok(format!(
        "{}/{}/{}",
        registry_path(owner, repo),
        segment(namespace),
        segment(server)
    ))
}

/// Accessor for MCP server manifest registry endpoints of one client.
pub struct McpRegistry<'a> {
    client: &'a Client,
}

impl Client {
    /// MCP server manifest registry endpoints.
    pub fn mcp_registry(&self) -> McpRegistry<'_> {
        McpRegistry { client: self }
    }
}

impl McpRegistry<'_> {
    /// `GET /mcp-servers` (cross-repository discovery).
    pub async fn discover(&self, query: &McpDiscoveryQuery<'_>) -> Result<Value, Error> {
        let qs = query.to_query_string();
        let path = if qs.is_empty() {
            "mcp-servers".to_string()
        } else {
            format!("mcp-servers?{qs}")
        };
        self.client.send(Method::GET, &path, None).await
    }

    /// `GET /repos/{owner}/{name}/mcp-servers`.
    pub async fn list(&self, owner: &str, repo: &str) -> Result<Value, Error> {
        self.client
            .send(Method::GET, &registry_path(owner, repo), None)
            .await
    }

    /// `GET /repos/{owner}/{name}/mcp-servers/{namespace}/{server}`.
    pub async fn get(&self, owner: &str, repo: &str, name: &str) -> Result<Value, Error> {
        let path = server_path(owner, repo, name)?;
        self.client.send(Method::GET, &path, None).await
    }

    /// `GET /repos/{owner}/{name}/mcp-servers/{namespace}/{server}/resolve`.
    pub async fn resolve(
        &self,
        owner: &str,
        repo: &str,
        name: &str,
        constraint: Option<&str>,
    ) -> Result<Value, Error> {
        let base = format!("{}/resolve", server_path(owner, repo, name)?);
        let path = match constraint {
            Some(constraint) => format!("{base}?constraint={}", encode(constraint)),
            None => base,
        };
        self.client.send(Method::GET, &path, None).await
    }

    /// `GET …/mcp-servers/{namespace}/{server}/versions/{version}`.
    pub async fn version(
        &self,
        owner: &str,
        repo: &str,
        name: &str,
        version: &str,
    ) -> Result<Value, Error> {
        let path = format!(
            "{}/versions/{}",
            server_path(owner, repo, name)?,
            segment(version)
        );
        self.client.send(Method::GET, &path, None).await
    }

    /// `POST /repos/{owner}/{name}/mcp-servers` with `{"server": manifest}`.
    pub async fn publish(&self, owner: &str, repo: &str, manifest: &Value) -> Result<Value, Error> {
        let body = json!({ "server": manifest });
        self.client
            .send(Method::POST, &registry_path(owner, repo), Some(&body))
            .await
    }
}
