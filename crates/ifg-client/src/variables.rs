//! Repository CI variables (`actions/variables`): plain configuration scoped
//! to the repository or to one deployment environment. Values are returned by
//! the server; unlike secrets they are not hidden.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::Error;
use crate::http::Client;
use crate::repos::repo_path;
use crate::CiRepositoryScope;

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
    path: String,
    organization: bool,
}

impl Client {
    /// CI variable endpoints of `owner/repo`.
    pub fn variables(&self, owner: &str, repo: &str) -> Variables<'_> {
        Variables {
            client: self,
            path: format!("{}/actions/variables", repo_path(owner, repo)),
            organization: false,
        }
    }

    /// CI variables managed by the named organization.
    pub fn org_variables(&self, org: &str) -> Variables<'_> {
        Variables {
            client: self,
            path: format!("orgs/{}/actions/variables", crate::path_segment(org)),
            organization: true,
        }
    }
}

impl Variables<'_> {
    fn base_path(&self) -> String {
        self.path.clone()
    }

    fn item_path(&self, name: &str) -> String {
        format!("{}/{}", self.base_path(), crate::path_segment(name))
    }

    fn scoped_path(&self, path: String, environment: Option<&str>) -> Result<String, Error> {
        if self.organization && environment.is_some() {
            return Err(Error::Config(
                "organization Variables cannot target an environment".into(),
            ));
        }
        Ok(with_environment(path, environment))
    }

    /// `GET …/actions/variables`; `environment` filters one scope when set.
    pub async fn list_raw(&self, environment: Option<&str>) -> Result<Value, Error> {
        let path = self.scoped_path(self.base_path(), environment)?;
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// Typed twin of [`Variables::list_raw`].
    pub async fn list(&self, environment: Option<&str>) -> Result<Vec<CiVariable>, Error> {
        let path = self.scoped_path(self.base_path(), environment)?;
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `GET …/actions/variables/{name}`; no environment means repository scope.
    pub async fn get_raw(&self, name: &str, environment: Option<&str>) -> Result<Value, Error> {
        let path = self.scoped_path(self.item_path(name), environment)?;
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// Typed twin of [`Variables::get_raw`].
    pub async fn get(&self, name: &str, environment: Option<&str>) -> Result<CiVariable, Error> {
        let path = self.scoped_path(self.item_path(name), environment)?;
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `PUT …/actions/variables/{name}`; no environment means repository scope.
    pub async fn set_raw(
        &self,
        name: &str,
        value: &str,
        environment: Option<&str>,
    ) -> Result<Value, Error> {
        self.set_with_scope(name, value, environment, None).await
    }

    /// Write a variable with an explicit organization repository access policy.
    pub async fn set_with_scope(
        &self,
        name: &str,
        value: &str,
        environment: Option<&str>,
        scope: Option<&CiRepositoryScope>,
    ) -> Result<Value, Error> {
        if self.organization != scope.is_some() {
            return Err(Error::Config(
                "an explicit repository scope is required only for organization Variables".into(),
            ));
        }
        if self.organization && environment.is_some() {
            return Err(Error::Config(
                "organization Variables cannot target an environment".into(),
            ));
        }
        let mut body = json!({ "value": value });
        if let Some(scope) = scope {
            body["scope"] = json!(scope);
        }
        if let Some(environment) = environment {
            body["environment"] = Value::String(environment.to_string());
        }
        self.client
            .send(crate::Method::PUT, &self.item_path(name), Some(&body))
            .await
    }

    /// `DELETE …/actions/variables/{name}`; 204 becomes `null`.
    pub async fn delete_raw(&self, name: &str, environment: Option<&str>) -> Result<Value, Error> {
        let path = self.scoped_path(self.item_path(name), environment)?;
        let bytes = self.client.raw(crate::Method::DELETE, &path, None).await?;
        crate::error::json_or_null(&bytes)
    }
}

pub(crate) fn with_environment(path: String, environment: Option<&str>) -> String {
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
