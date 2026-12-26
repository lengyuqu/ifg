//! Repository CI secrets (`actions/secrets`): metadata listing, set and
//! delete. The server never returns a secret value; [`Secrets::set_raw`] takes
//! a [`Secret`] so the value cannot be printed by `Debug` or logging.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::Error;
use crate::http::Client;
use crate::repos::repo_path;
use crate::{CiRepositoryScope, Secret};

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
    path: String,
    organization: bool,
}

impl Client {
    /// CI secret endpoints of `owner/repo`.
    pub fn secrets(&self, owner: &str, repo: &str) -> Secrets<'_> {
        Secrets {
            client: self,
            path: format!("{}/actions/secrets", repo_path(owner, repo)),
            organization: false,
        }
    }

    /// CI secrets managed by the named organization.
    pub fn org_secrets(&self, org: &str) -> Secrets<'_> {
        Secrets {
            client: self,
            path: format!("orgs/{}/actions/secrets", crate::path_segment(org)),
            organization: true,
        }
    }

    /// CI secrets bound to one deployment environment.
    pub fn environment_secrets(&self, owner: &str, repo: &str, environment: &str) -> Secrets<'_> {
        Secrets {
            client: self,
            path: format!(
                "{}/actions/environments/by-name/{}/secrets",
                repo_path(owner, repo),
                crate::path_segment(environment)
            ),
            organization: false,
        }
    }
}

impl Secrets<'_> {
    fn base_path(&self) -> String {
        self.path.clone()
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
        self.set_with_scope(name, value, None).await
    }

    /// Write an organization secret with an explicit repository access policy.
    pub async fn set_with_scope(
        &self,
        name: &str,
        value: &Secret,
        scope: Option<&CiRepositoryScope>,
    ) -> Result<Value, Error> {
        if self.organization != scope.is_some() {
            return Err(Error::Config(
                "an explicit repository scope is required only for organization Secrets".into(),
            ));
        }
        let mut body = json!({ "value": value.expose() });
        if let Some(scope) = scope {
            body["scope"] = json!(scope);
        }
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
