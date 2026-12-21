//! Workflow definitions resource group.
//!
//! A *workflow* is a file the repository declares; a *pipeline* is one run of
//! it. The two are separate routes on the server and separate types here, so a
//! caller cannot accidentally render a run as a definition.
//!
//! The server reads definitions from git at a resolved commit, so every call
//! takes an optional ref. Only the enabled flag is stored server-side, which is
//! why `enable` / `disable` carry a `version` for optimistic concurrency.

use serde::Deserialize;
use serde_json::Value;

use crate::error::Error;
use crate::http::Client;
use crate::repos::repo_path;

/// One declared dispatch input.
#[derive(Debug, Clone, Deserialize)]
pub struct WorkflowInput {
    pub name: String,
    /// `string`, `boolean` or `choice`.
    #[serde(rename = "kind")]
    pub kind: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub required: Option<bool>,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub options: Vec<String>,
}

/// The events a workflow declares.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct WorkflowTriggers {
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub schedules: Vec<String>,
    #[serde(default)]
    pub push_branches: Vec<String>,
}

/// A workflow definition as the server reports it.
#[derive(Debug, Clone, Deserialize)]
pub struct Workflow {
    /// Stable identifier: the repository-relative path.
    pub id: String,
    pub path: String,
    /// Display name. Not unique across workflows.
    pub name: String,
    /// `gitea_actions` or `native`.
    pub format: String,
    #[serde(default)]
    pub triggers: WorkflowTriggers,
    /// `none`, `dispatch` or `job`.
    pub manual: String,
    #[serde(default)]
    pub inputs: Vec<WorkflowInput>,
    #[serde(default)]
    pub jobs: Vec<String>,
    pub enabled: bool,
    /// Optimistic-concurrency version; 0 when never written.
    #[serde(default)]
    pub version: i64,
    /// Whether a dispatch would be accepted right now.
    #[serde(default)]
    pub can_run: bool,
    /// Why the file cannot become a pipeline, when it cannot.
    #[serde(default)]
    pub error: Option<String>,
}

impl Workflow {
    /// Whether a manual run is possible at all (ignoring nothing: `can_run`
    /// already accounts for the enabled flag and the definition's errors).
    pub fn dispatchable(&self) -> bool {
        self.can_run
    }

    /// A short source description: the format and the path.
    pub fn source(&self) -> String {
        format!("{} ({})", self.path, self.format)
    }
}

/// `GET …/workflows` — the definitions at one commit.
#[derive(Debug, Clone, Deserialize)]
pub struct WorkflowList {
    pub commit_sha: String,
    pub workflows: Vec<Workflow>,
}

/// The outcome of an enable/disable call.
#[derive(Debug, Clone, Deserialize)]
pub struct WorkflowState {
    pub id: String,
    pub enabled: bool,
    /// The version after the write; pass it as `expected_version` next time.
    pub version: i64,
    /// `false` when the state already had this value.
    #[serde(default)]
    pub changed: bool,
}

/// `POST …/workflows/{id}/dispatches` — the pipeline that was created.
#[derive(Debug, Clone, Deserialize)]
pub struct WorkflowDispatch {
    pub id: i64,
    pub status: String,
    #[serde(default)]
    pub commit_sha: Option<String>,
    #[serde(default)]
    pub ref_name: Option<String>,
    #[serde(default)]
    pub workflow_id: Option<String>,
}

/// Accessor for the workflow endpoints of one repository.
pub struct Workflows<'a> {
    client: &'a Client,
    owner: String,
    repo: String,
}

impl Client {
    /// Workflow definition endpoints of `owner/repo`.
    pub fn workflows(&self, owner: &str, repo: &str) -> Workflows<'_> {
        Workflows {
            client: self,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }
}

impl Workflows<'_> {
    fn base(&self) -> String {
        format!("{}/workflows", repo_path(&self.owner, &self.repo))
    }

    /// A workflow id contains `/`, so it must be one path segment.
    fn workflow_path(&self, id: &str) -> String {
        format!("{}/{}", self.base(), encode_workflow_id(id))
    }

    fn query_suffix(git_ref: Option<&str>) -> String {
        match git_ref.filter(|value| !value.trim().is_empty()) {
            Some(value) => format!("?ref={}", urlencode(value)),
            None => String::new(),
        }
    }

    /// `GET …/workflows[?ref=…]` — every definition at the commit.
    pub async fn list(&self, git_ref: Option<&str>) -> Result<WorkflowList, Error> {
        let path = format!("{}{}", self.base(), Self::query_suffix(git_ref));
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// Raw JSON twin of [`Workflows::list`].
    pub async fn list_raw(&self, git_ref: Option<&str>) -> Result<Value, Error> {
        let path = format!("{}{}", self.base(), Self::query_suffix(git_ref));
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `GET …/workflows/{id}[?ref=…]` — one definition.
    pub async fn get(&self, id: &str, git_ref: Option<&str>) -> Result<Workflow, Error> {
        let path = format!("{}{}", self.workflow_path(id), Self::query_suffix(git_ref));
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// Raw JSON twin of [`Workflows::get`].
    pub async fn get_raw(&self, id: &str, git_ref: Option<&str>) -> Result<Value, Error> {
        let path = format!("{}{}", self.workflow_path(id), Self::query_suffix(git_ref));
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `PUT …/workflows/{id}/enabled` — switch the workflow on.
    ///
    /// `expected_version` is what the caller last read; the server refuses the
    /// write with `VERSION_CONFLICT` when someone else got there first.
    pub async fn enable(
        &self,
        id: &str,
        expected_version: Option<i64>,
    ) -> Result<WorkflowState, Error> {
        self.set_enabled(id, true, expected_version).await
    }

    /// `DELETE …/workflows/{id}/enabled` — switch the workflow off.
    pub async fn disable(
        &self,
        id: &str,
        expected_version: Option<i64>,
    ) -> Result<WorkflowState, Error> {
        self.set_enabled(id, false, expected_version).await
    }

    async fn set_enabled(
        &self,
        id: &str,
        enabled: bool,
        expected_version: Option<i64>,
    ) -> Result<WorkflowState, Error> {
        let path = format!("{}/enabled", self.workflow_path(id));
        // PUT carries the version in the body; DELETE has no body, so the same
        // number travels as a query parameter. Both are read by the same
        // handler, so the two verbs cannot drift apart.
        let value = match (enabled, expected_version) {
            (true, version) => {
                let body = serde_json::json!({ "expected_version": version });
                self.client
                    .send(crate::Method::PUT, &path, Some(&body))
                    .await?
            }
            (false, Some(version)) => {
                let path = format!("{path}?expected_version={version}");
                self.client.send(crate::Method::DELETE, &path, None).await?
            }
            (false, None) => self.client.send(crate::Method::DELETE, &path, None).await?,
        };
        serde_json::from_value(value).map_err(|source| Error::Decode {
            body_snippet: String::new(),
            source,
        })
    }

    /// `POST …/workflows/{id}/dispatches` — run the workflow by hand.
    ///
    /// Returns the pipeline id, which the existing `pipelines/{id}` endpoints
    /// (and therefore `ifg ci wait`) accept unchanged.
    pub async fn dispatch(
        &self,
        id: &str,
        git_ref: Option<&str>,
        inputs: &serde_json::Map<String, Value>,
    ) -> Result<WorkflowDispatch, Error> {
        let path = format!("{}/dispatches", self.workflow_path(id));
        let body = serde_json::json!({
            "ref": git_ref,
            "inputs": inputs,
        });
        let value = self
            .client
            .send(crate::Method::POST, &path, Some(&body))
            .await?;
        serde_json::from_value(value).map_err(|source| Error::Decode {
            body_snippet: String::new(),
            source,
        })
    }

    /// Raw JSON twin of [`Workflows::dispatch`].
    pub async fn dispatch_raw(
        &self,
        id: &str,
        git_ref: Option<&str>,
        inputs: &serde_json::Map<String, Value>,
    ) -> Result<Value, Error> {
        let path = format!("{}/dispatches", self.workflow_path(id));
        let body = serde_json::json!({
            "ref": git_ref,
            "inputs": inputs,
        });
        self.client
            .send(crate::Method::POST, &path, Some(&body))
            .await
    }
}

/// Percent-encode a workflow id so its `/` stays inside one path segment.
fn encode_workflow_id(id: &str) -> String {
    let mut encoded = String::with_capacity(id.len());
    for byte in id.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

/// Percent-encode a query value (a ref name may contain `/`).
fn urlencode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workflow_id_becomes_one_path_segment() {
        assert_eq!(
            encode_workflow_id(".gitea/workflows/ci.yml"),
            ".gitea%2Fworkflows%2Fci.yml"
        );
        // The native config has no slash and is left alone.
        assert_eq!(encode_workflow_id(".ironforge-ci.yml"), ".ironforge-ci.yml");
    }

    #[test]
    fn a_ref_is_encoded_in_the_query() {
        assert_eq!(urlencode("refs/heads/main"), "refs%2Fheads%2Fmain");
        assert_eq!(urlencode("main"), "main");
    }

    #[test]
    fn a_definition_deserialises_with_the_servers_field_names() {
        let workflow: Workflow = serde_json::from_value(serde_json::json!({
            "id": ".gitea/workflows/release.yml",
            "path": ".gitea/workflows/release.yml",
            "name": "Release",
            "format": "gitea_actions",
            "triggers": {"events": ["workflow_dispatch"], "schedules": [], "push_branches": []},
            "manual": "dispatch",
            "inputs": [{
                "name": "target",
                "kind": "string",
                "required": true,
                "options": []
            }],
            "jobs": ["deploy"],
            "enabled": true,
            "version": 0,
            "can_run": true
        }))
        .unwrap();
        assert_eq!(workflow.inputs[0].name, "target");
        assert_eq!(workflow.inputs[0].kind, "string");
        assert!(workflow.dispatchable());
        assert!(workflow.source().contains(".gitea/workflows/release.yml"));
    }
}
