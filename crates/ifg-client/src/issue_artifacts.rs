//! Versioned text and link artifacts owned by an issue.

use serde_json::{json, Value};

use crate::repos::repo_path;
use crate::{Client, Error, Method, Paginator};

/// Issue artifact endpoints scoped to a single repository and issue number.
pub struct IssueArtifacts<'a> {
    client: &'a Client,
    path: String,
}

impl Client {
    /// Issue artifact endpoints of `owner/repo#number`.
    pub fn issue_artifacts(&self, owner: &str, repo: &str, number: i64) -> IssueArtifacts<'_> {
        IssueArtifacts {
            client: self,
            path: format!("{}/issues/{number}/artifacts", repo_path(owner, repo)),
        }
    }
}

impl IssueArtifacts<'_> {
    /// List artifact metadata in stable ID order.
    pub fn list(&self) -> Paginator<Value> {
        self.client.paginate(&self.path)
    }

    /// List active or deleted artifact metadata, optionally restricted to a type.
    pub fn list_filtered(&self, kind: Option<&str>, deleted: bool) -> Paginator<Value> {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(kind) = kind {
            query.append_pair("type", kind);
        }
        if deleted {
            query.append_pair("deleted", "true");
        }
        let query = query.finish();
        if query.is_empty() {
            self.list()
        } else {
            self.client.paginate(format!("{}?{query}", self.path))
        }
    }

    /// List the immutable revision metadata from newest to oldest, including deletion.
    pub fn history(&self, id: i64) -> Paginator<Value> {
        self.client.paginate(format!("{}/{id}/history", self.path))
    }

    /// Fetch an artifact, or the snapshot recorded at the specified version.
    pub async fn get(&self, id: i64, version: Option<i64>) -> Result<Value, Error> {
        let mut path = format!("{}/{id}", self.path);
        if let Some(version) = version {
            path.push_str(&format!("?version={version}"));
        }
        self.client.send(Method::GET, &path, None).await
    }

    /// Create an artifact from exactly one document or link.
    pub async fn create(&self, body: &Value) -> Result<Value, Error> {
        self.client.send(Method::POST, &self.path, Some(body)).await
    }

    /// Save a new version using the requested expected version.
    pub async fn edit(&self, id: i64, body: &Value) -> Result<Value, Error> {
        self.client
            .send(Method::PATCH, &format!("{}/{id}", self.path), Some(body))
            .await
    }

    /// Move an active artifact to the recycle bin at the expected version.
    pub async fn delete(&self, id: i64, expected_version: i64) -> Result<Value, Error> {
        self.client
            .send(
                Method::DELETE,
                &format!("{}/{id}", self.path),
                Some(&json!({ "expected_version": expected_version })),
            )
            .await
    }

    /// Recover a deleted artifact at the expected version.
    pub async fn restore(&self, id: i64, expected_version: i64) -> Result<Value, Error> {
        self.client
            .send(
                Method::POST,
                &format!("{}/{id}/restore", self.path),
                Some(&json!({ "expected_version": expected_version })),
            )
            .await
    }

    /// Create a revision using the title and contents of an earlier version.
    pub async fn restore_version(
        &self,
        id: i64,
        expected_version: i64,
        source_version: i64,
    ) -> Result<Value, Error> {
        self.client
            .send(
                Method::POST,
                &format!("{}/{id}/restore-version", self.path),
                Some(&json!({
                    "expected_version": expected_version,
                    "source_version": source_version,
                })),
            )
            .await
    }
}
