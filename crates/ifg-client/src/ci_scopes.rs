//! Shared repository-access settings for organization CI configuration.

use serde::Serialize;
use serde_json::Value;

use crate::{repos::repo_path, Client, Error, Method};

/// Repository eligibility for one organization Secret or Variable.
/// All repository IDs are interpreted within the named organization.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "visibility", rename_all = "snake_case")]
pub enum CiRepositoryScope {
    All,
    Private,
    Selected { repository_ids: Vec<i64> },
}

impl Client {
    /// Show names, source scopes and shadowing for repository CI configuration.
    pub async fn ci_effective_configuration(
        &self,
        owner: &str,
        repo: &str,
        environment: Option<&str>,
    ) -> Result<Value, Error> {
        let path = crate::variables::with_environment(
            format!("{}/actions/configuration/effective", repo_path(owner, repo)),
            environment,
        );
        self.send(Method::GET, &path, None).await
    }
}
