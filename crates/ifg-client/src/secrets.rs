//! Repository CI secrets (`actions/secrets`): metadata listing, set and
//! delete. The server never returns a secret value; [`Secrets::set_raw`] takes
//! a [`Secret`] so the value cannot be printed by `Debug` or logging.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::Error;
use crate::http::Client;
use crate::repos::repo_path;
use crate::Secret;

/// A secret's metadata as returned by the server (never the value).
#[derive(Debug, Clone, Deserialize)]
pub struct SecretEntry {
    pub name: String,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

/// Accessor for the CI secrets of one repository.
pub struct Secrets<'a> {
    client: &'a Client,
    owner: String,
    repo: String,
}

impl Client {
    /// CI secret endpoints of `owner/repo`.
    pub fn secrets(&self, owner: &str, repo: &str) -> Secrets<'_> {
        Secrets {
            client: self,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }
}

impl Secrets<'_> {
    fn base_path(&self) -> String {
        format!("{}/actions/secrets", repo_path(&self.owner, &self.repo))
    }

    fn item_path(&self, name: &str) -> String {
        format!("{}/{}", self.base_path(), crate::path_segment(name))
    }

    /// `GET …/actions/secrets`.
    pub async fn list_raw(&self) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.base_path(), None)
            .await
    }

    /// Typed twin of [`Secrets::list_raw`].
    pub async fn list(&self) -> Result<Vec<SecretEntry>, Error> {
        self.client
            .send(crate::Method::GET, &self.base_path(), None)
            .await
    }

    /// `PUT …/actions/secrets/{name}` with `{"value": …}`. The response only
    /// carries metadata.
    pub async fn set_raw(&self, name: &str, value: &Secret) -> Result<Value, Error> {
        let body = json!({ "value": value.expose() });
        self.client
            .send(crate::Method::PUT, &self.item_path(name), Some(&body))
            .await
    }

    /// `DELETE …/actions/secrets/{name}`; 204 becomes `null`.
    pub async fn delete_raw(&self, name: &str) -> Result<Value, Error> {
        let bytes = self
            .client
            .raw(crate::Method::DELETE, &self.item_path(name), None)
            .await?;
        crate::error::json_or_null(&bytes)
    }
}
