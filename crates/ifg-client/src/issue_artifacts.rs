//! Versioned text and link artifacts owned by an issue.

use serde_json::Value;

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
}
