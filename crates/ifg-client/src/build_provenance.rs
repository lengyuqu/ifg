//! Versioned CI build provenance endpoints.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{repos::repo_path, Client, Error, Method};

pub const SCHEMA: &str = "ironforge.build-provenance.v1";
pub const SIGNING_DOMAIN: &[u8] = b"ironforge.build-provenance.v1\n";

#[derive(Debug, Deserialize)]
pub struct BuildProvenanceCapability {
    pub version: u32,
    pub signing_enabled: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BuildStatement {
    pub schema: String,
    pub issuer: String,
    pub repo_id: i64,
    pub repository: String,
    pub workflow_path: String,
    pub workflow_commit: String,
    pub pipeline_id: i64,
    pub attempt: i64,
    pub job_id: i64,
    #[serde(default)]
    pub runner_id: Option<i64>,
    pub commit_sha: String,
    pub ref_name: String,
    pub artifact_id: i64,
    pub artifact_name: String,
    pub size: u64,
    pub sha256: String,
    pub issued_at: i64,
    pub release_id: i64,
    pub release_tag: String,
    pub tag_object_sha: String,
    pub asset_id: i64,
    pub asset_name: String,
}

#[derive(Debug, Deserialize)]
pub struct BuildProof {
    pub algorithm: String,
    pub key_id: String,
    /// Exact UTF-8 JSON bytes, signed after the versioned domain prefix.
    pub statement: String,
    pub signature: String,
}

#[derive(Debug, Deserialize)]
pub struct AssetBuildProvenance {
    pub status: String,
    pub proof: Option<BuildProof>,
}

pub struct BuildProvenance<'a> {
    client: &'a Client,
    repo_path: String,
}

impl Client {
    pub fn build_provenance(&self, owner: &str, name: &str) -> BuildProvenance<'_> {
        BuildProvenance {
            client: self,
            repo_path: repo_path(owner, name),
        }
    }
}

impl BuildProvenance<'_> {
    pub async fn capability(&self) -> Result<BuildProvenanceCapability, Error> {
        self.client
            .send(
                Method::GET,
                &format!("{}/build-provenance", self.repo_path),
                None,
            )
            .await
    }

    pub async fn artifact(&self, artifact_id: i64) -> Result<Value, Error> {
        self.client
            .send(
                Method::GET,
                &format!("{}/artifacts/{artifact_id}/provenance", self.repo_path),
                None,
            )
            .await
    }

    fn asset_path(&self, asset_id: i64) -> String {
        format!("{}/releases/assets/{asset_id}/provenance", self.repo_path)
    }

    pub async fn asset(&self, asset_id: i64) -> Result<AssetBuildProvenance, Error> {
        self.client
            .send(Method::GET, &self.asset_path(asset_id), None)
            .await
    }

    pub async fn asset_raw(&self, asset_id: i64) -> Result<Value, Error> {
        self.client
            .send(Method::GET, &self.asset_path(asset_id), None)
            .await
    }

    pub async fn bind(
        &self,
        release_id: i64,
        asset_id: i64,
        artifact_id: i64,
    ) -> Result<Value, Error> {
        self.client
            .send(
                Method::PUT,
                &self.asset_path(asset_id),
                Some(&serde_json::json!({"release_id": release_id, "artifact_id": artifact_id})),
            )
            .await
    }
}
