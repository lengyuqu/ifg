//! Skill registry endpoints: cross-repository discovery, per-repository
//! listings, resolution, manifests, text reads, archives and publish-from-ref.
//!
//! Every read returns the server's JSON unchanged (`serde_json::Value`), so
//! `--json` prints the server's own field names and unknown fields survive.
//! The archive download keeps the response headers that carry the digests the
//! caller must verify before installing anything.

use serde_json::{json, Value};

use crate::error::Error;
use crate::http::Client;
use crate::search::urlencode;
use crate::Method;

/// Query for `GET /skills` (cross-repository discovery).
///
/// `owner` and `repo` restrict the listing to repositories the caller may
/// read; a server that predates them ignores unknown query parameters, so
/// callers should check `applied_filters` in the response.
#[derive(Debug, Clone, Default)]
pub struct SkillDiscoveryQuery<'a> {
    /// Case-insensitive substring of the skill name or description.
    pub q: Option<&'a str>,
    /// Repository owner (user or organization login).
    pub owner: Option<&'a str>,
    /// Repository name.
    pub repo: Option<&'a str>,
    /// Entries per page: 1..=100.
    pub limit: Option<usize>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<&'a str>,
}

impl SkillDiscoveryQuery<'_> {
    /// The query string for one request, without the leading `?`.
    pub fn to_query_string(&self) -> String {
        let mut pairs: Vec<String> = Vec::new();
        if let Some(q) = self.q {
            pairs.push(format!("q={}", urlencode(q)));
        }
        if let Some(owner) = self.owner {
            pairs.push(format!("owner={}", urlencode(owner)));
        }
        if let Some(repo) = self.repo {
            pairs.push(format!("repo={}", urlencode(repo)));
        }
        if let Some(limit) = self.limit {
            pairs.push(format!("limit={limit}"));
        }
        if let Some(cursor) = self.cursor {
            pairs.push(format!("cursor={}", urlencode(cursor)));
        }
        pairs.join("&")
    }
}

/// A downloaded skill archive plus the response headers that authenticate it.
#[derive(Debug, Clone)]
pub struct SkillArchive {
    /// The exact bytes returned by the server (a gzip-compressed tar).
    pub bytes: Vec<u8>,
    /// `x-checksum-sha256` — hex SHA-256 of `bytes`, when the server sent it.
    pub checksum_sha256: Option<String>,
    /// `x-content-digest` — `sha256:<hex>` of the uncompressed tar, when sent.
    pub content_digest: Option<String>,
    /// `content-type` of the response, for diagnostics.
    pub content_type: Option<String>,
}

/// Accessor for skill registry endpoints of one client.
pub struct Skills<'a> {
    client: &'a Client,
}

impl Client {
    /// Skill registry endpoints.
    pub fn skills(&self) -> Skills<'_> {
        Skills { client: self }
    }
}

fn repo_skills_path(owner: &str, repo: &str) -> String {
    format!(
        "repos/{}/{}/skills",
        crate::path_segment(owner),
        crate::path_segment(repo)
    )
}

fn skill_path(owner: &str, repo: &str, skill: &str) -> String {
    format!(
        "{}/{}",
        repo_skills_path(owner, repo),
        crate::path_segment(skill)
    )
}

fn version_path(owner: &str, repo: &str, skill: &str, version: &str) -> String {
    format!(
        "{}/versions/{}",
        skill_path(owner, repo, skill),
        crate::path_segment(version)
    )
}

/// Encode a relative bundle path one segment at a time, keeping `/` between
/// segments. Used for the `files/{*path}` endpoint.
fn encode_relative_path(path: &str) -> String {
    path.split('/')
        .map(crate::path_segment)
        .collect::<Vec<_>>()
        .join("/")
}

impl Skills<'_> {
    /// `GET /skills?q=&owner=&repo=&limit=&cursor=`.
    pub async fn discover(&self, query: &SkillDiscoveryQuery<'_>) -> Result<Value, Error> {
        let qs = query.to_query_string();
        let path = if qs.is_empty() {
            "skills".to_string()
        } else {
            format!("skills?{qs}")
        };
        self.client.send(Method::GET, &path, None).await
    }

    /// `GET /repos/{owner}/{name}/skills`.
    pub async fn list_repo(&self, owner: &str, repo: &str) -> Result<Value, Error> {
        self.client
            .send(Method::GET, &repo_skills_path(owner, repo), None)
            .await
    }

    /// `GET /repos/{owner}/{name}/skills/{skill}`.
    pub async fn get(&self, owner: &str, repo: &str, skill: &str) -> Result<Value, Error> {
        self.client
            .send(Method::GET, &skill_path(owner, repo, skill), None)
            .await
    }

    /// `GET /repos/{owner}/{name}/skills/{skill}/resolve?constraint=`.
    pub async fn resolve(
        &self,
        owner: &str,
        repo: &str,
        skill: &str,
        constraint: Option<&str>,
    ) -> Result<Value, Error> {
        let base = format!("{}/resolve", skill_path(owner, repo, skill));
        let path = match constraint {
            Some(constraint) => format!("{base}?constraint={}", urlencode(constraint)),
            None => base,
        };
        self.client.send(Method::GET, &path, None).await
    }

    /// `GET /repos/{owner}/{name}/skills/{skill}/versions/{version}`.
    pub async fn manifest(
        &self,
        owner: &str,
        repo: &str,
        skill: &str,
        version: &str,
    ) -> Result<Value, Error> {
        self.client
            .send(
                Method::GET,
                &version_path(owner, repo, skill, version),
                None,
            )
            .await
    }

    /// `GET …/versions/{version}/content` (the `SKILL.md` text as JSON).
    pub async fn content(
        &self,
        owner: &str,
        repo: &str,
        skill: &str,
        version: &str,
    ) -> Result<Value, Error> {
        self.client
            .send(
                Method::GET,
                &format!("{}/content", version_path(owner, repo, skill, version)),
                None,
            )
            .await
    }

    /// `GET …/versions/{version}/files/{path}` (one text file).
    pub async fn file(
        &self,
        owner: &str,
        repo: &str,
        skill: &str,
        version: &str,
        path: &str,
    ) -> Result<Value, Error> {
        self.client
            .send(
                Method::GET,
                &format!(
                    "{}/files/{}",
                    version_path(owner, repo, skill, version),
                    encode_relative_path(path)
                ),
                None,
            )
            .await
    }

    /// `GET …/versions/{version}/archive`: the stored `.tar.gz` bytes together
    /// with the digest headers the caller must verify before unpacking.
    pub async fn archive(
        &self,
        owner: &str,
        repo: &str,
        skill: &str,
        version: &str,
    ) -> Result<SkillArchive, Error> {
        let path = format!("{}/archive", version_path(owner, repo, skill, version));
        let response = self.client.raw_response(Method::GET, &path, None).await?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        };
        let checksum_sha256 = header("x-checksum-sha256");
        let content_digest = header("x-content-digest");
        let content_type = header("content-type");
        let bytes = response.bytes().await.map_err(Error::Transport)?.to_vec();
        Ok(SkillArchive {
            bytes,
            checksum_sha256,
            content_digest,
            content_type,
        })
    }

    /// `POST /repos/{owner}/{name}/skills/publish`: ask the server to build a
    /// deterministic bundle from the tree of `git_ref` at `path` and publish it
    /// as `version` (or the version declared in `SKILL.md`).
    ///
    /// The response is the server's `PublishOutcome` unchanged; `existing` is
    /// true when that exact version and content were already published.
    pub async fn publish(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        git_ref: &str,
        version: Option<&str>,
    ) -> Result<Value, Error> {
        let mut body = json!({"path": path, "ref": git_ref});
        if let Some(version) = version {
            body["version"] = json!(version);
        }
        self.client
            .send(
                Method::POST,
                &format!("{}/publish", repo_skills_path(owner, repo)),
                Some(&body),
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_query_encodes_only_set_fields() {
        let query = SkillDiscoveryQuery {
            q: Some("pdf tools"),
            owner: Some("alice"),
            repo: None,
            limit: Some(10),
            cursor: Some("42"),
        };
        assert_eq!(
            query.to_query_string(),
            "q=pdf+tools&owner=alice&limit=10&cursor=42"
        );
        assert_eq!(SkillDiscoveryQuery::default().to_query_string(), "");
    }

    #[test]
    fn relative_paths_keep_slashes_and_encode_segments() {
        assert_eq!(encode_relative_path("scripts/run.py"), "scripts/run.py");
        assert_eq!(encode_relative_path("a b/c?d"), "a%20b/c%3Fd");
    }
}
