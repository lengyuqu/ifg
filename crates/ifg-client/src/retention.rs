//! Repository CI retention policy (`actions/retention`): read/edit the
//! artifact and cache retention windows, preview what is expired and clean it
//! up. All routes require repository admin.

use serde_json::Value;

use crate::error::Error;
use crate::http::Client;
use crate::repos::repo_path;

/// Accessor for one repository's CI retention policy.
pub struct Retention<'a> {
    client: &'a Client,
    owner: String,
    repo: String,
}

impl Client {
    /// Retention endpoints of `owner/repo`.
    pub fn retention(&self, owner: &str, repo: &str) -> Retention<'_> {
        Retention {
            client: self,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }
}

impl Retention<'_> {
    fn policy_path(&self) -> String {
        format!("{}/actions/retention", repo_path(&self.owner, &self.repo))
    }

    fn expired_path(&self) -> String {
        format!("{}/expired", self.policy_path())
    }

    /// `GET …/actions/retention`.
    pub async fn get_raw(&self) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.policy_path(), None)
            .await
    }

    /// `PUT …/actions/retention`.
    pub async fn put_raw(
        &self,
        artifact_retention_days: i32,
        cache_retention_days: i32,
    ) -> Result<Value, Error> {
        let body = serde_json::json!({
            "artifact_retention_days": artifact_retention_days,
            "cache_retention_days": cache_retention_days,
        });
        self.client
            .send(crate::Method::PUT, &self.policy_path(), Some(&body))
            .await
    }

    /// `GET …/actions/retention/expired` — read-only expiry preview.
    pub async fn preview_raw(&self) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.expired_path(), None)
            .await
    }

    /// `DELETE …/actions/retention/expired` — run cleanup.
    pub async fn cleanup_raw(&self) -> Result<Value, Error> {
        self.client
            .send(crate::Method::DELETE, &self.expired_path(), None)
            .await
    }
}
