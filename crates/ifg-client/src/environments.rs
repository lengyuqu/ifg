//! Repository deployment environments (`actions/environments`): approval
//! configuration for protected jobs. Raw JSON is returned unchanged so unknown
//! fields survive and the CLI can render the server object as-is.

use serde_json::Value;

use crate::error::Error;
use crate::http::Client;
use crate::repos::repo_path;

/// Accessor for one repository's deployment environments.
pub struct Environments<'a> {
    client: &'a Client,
    owner: String,
    repo: String,
}

impl Client {
    /// Environment endpoints of `owner/repo`.
    pub fn environments(&self, owner: &str, repo: &str) -> Environments<'_> {
        Environments {
            client: self,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }
}

impl Environments<'_> {
    fn base_path(&self) -> String {
        format!(
            "{}/actions/environments",
            repo_path(&self.owner, &self.repo)
        )
    }

    fn item_path(&self, id: i64) -> String {
        format!("{}/{}", self.base_path(), id)
    }

    /// `GET …/actions/environments`.
    pub async fn list_raw(&self) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.base_path(), None)
            .await
    }

    /// `POST …/actions/environments` with the full configuration object.
    pub async fn create_raw(&self, body: &Value) -> Result<Value, Error> {
        self.client
            .send(crate::Method::POST, &self.base_path(), Some(body))
            .await
    }

    /// `PUT …/actions/environments/{id}` with the complete configuration
    /// object (the server replaces all fields).
    pub async fn update_raw(&self, id: i64, body: &Value) -> Result<Value, Error> {
        self.client
            .send(crate::Method::PUT, &self.item_path(id), Some(body))
            .await
    }

    /// `DELETE …/actions/environments/{id}`; 204 becomes `null`.
    pub async fn delete_raw(&self, id: i64) -> Result<Value, Error> {
        let bytes = self
            .client
            .raw(crate::Method::DELETE, &self.item_path(id), None)
            .await?;
        crate::error::json_or_null(&bytes)
    }
}
