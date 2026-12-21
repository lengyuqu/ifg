//! Repository CI variables (`actions/variables`): plain configuration scoped
//! to the repository or to one deployment environment. Values are returned by
//! the server; unlike secrets they are not hidden.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::Error;
use crate::http::Client;
use crate::repos::repo_path;

/// A CI variable as returned by the server.
#[derive(Debug, Clone, Deserialize)]
pub struct CiVariable {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

/// Accessor for the CI variables of one repository.
pub struct Variables<'a> {
    client: &'a Client,
    owner: String,
    repo: String,
}

impl Client {
    /// CI variable endpoints of `owner/repo`.
    pub fn variables(&self, owner: &str, repo: &str) -> Variables<'_> {
        Variables {
            client: self,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }
}

impl Variables<'_> {
    fn base_path(&self) -> String {
        format!("{}/actions/variables", repo_path(&self.owner, &self.repo))
    }

    fn item_path(&self, name: &str) -> String {
        format!("{}/{}", self.base_path(), crate::path_segment(name))
    }

    /// `GET …/actions/variables`; `environment` filters one scope when set.
    pub async fn list_raw(&self, environment: Option<&str>) -> Result<Value, Error> {
        let path = with_environment(self.base_path(), environment);
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// Typed twin of [`Variables::list_raw`].
    pub async fn list(&self, environment: Option<&str>) -> Result<Vec<CiVariable>, Error> {
        let path = with_environment(self.base_path(), environment);
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `GET …/actions/variables/{name}`; no environment means repository scope.
    pub async fn get_raw(&self, name: &str, environment: Option<&str>) -> Result<Value, Error> {
        let path = with_environment(self.item_path(name), environment);
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// Typed twin of [`Variables::get_raw`].
    pub async fn get(&self, name: &str, environment: Option<&str>) -> Result<CiVariable, Error> {
        let path = with_environment(self.item_path(name), environment);
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `PUT …/actions/variables/{name}`; no environment means repository scope.
    pub async fn set_raw(
        &self,
        name: &str,
        value: &str,
        environment: Option<&str>,
    ) -> Result<Value, Error> {
        let mut body = json!({ "value": value });
        if let Some(environment) = environment {
            body["environment"] = Value::String(environment.to_string());
        }
        self.client
            .send(crate::Method::PUT, &self.item_path(name), Some(&body))
            .await
    }

    /// `DELETE …/actions/variables/{name}`; 204 becomes `null`.
    pub async fn delete_raw(&self, name: &str, environment: Option<&str>) -> Result<Value, Error> {
        let path = with_environment(self.item_path(name), environment);
        let bytes = self.client.raw(crate::Method::DELETE, &path, None).await?;
        crate::error::json_or_null(&bytes)
    }
}

fn with_environment(path: String, environment: Option<&str>) -> String {
    match environment {
        Some(environment) => {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            query.append_pair("environment", environment);
            format!("{path}?{}", query.finish())
        }
        None => path,
    }
}

#[cfg(test)]
mod tests {
    use super::with_environment;

    #[test]
    fn environment_is_query_encoded() {
        assert_eq!(
            with_environment("variables/NAME".into(), Some("prod / blue")),
            "variables/NAME?environment=prod+%2F+blue"
        );
        assert_eq!(
            with_environment("variables/NAME".into(), None),
            "variables/NAME"
        );
    }
}
