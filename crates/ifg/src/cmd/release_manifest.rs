//! `ifg release manifest`: export the version 1 release manifest and the
//! exact bytes a publisher signs.
//!
//! Format (pinned by docs/p2-release-trust.md and golden tests):
//! signing input = `ironforge.release-manifest.v1\n` + compact JSON of
//! [`Manifest`] with fields in declaration order and `assets` sorted by `id`.
//! The manifest binds the instance origin, stable repository id, release id,
//! tag, pinned target commit and every asset's id/filename/size/SHA-256.

use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::release::{release_id, resolve_stable_release_raw};
use super::release_verify::resolve_release_raw;
use crate::cli::Cli;
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

pub(super) const MANIFEST_SCHEMA: &str = "ironforge.release-manifest.v1";
pub(super) const SIGNING_DOMAIN: &[u8] = b"ironforge.release-manifest.v1\n";
pub(super) const ENVELOPE_SCHEMA: &str = "ironforge.release-manifest-envelope.v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ManifestAsset {
    pub id: i64,
    pub filename: String,
    pub size: i64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Manifest {
    pub schema: String,
    pub instance: String,
    pub repository_id: i64,
    pub release_id: i64,
    pub tag_name: String,
    pub target_commitish: String,
    pub assets: Vec<ManifestAsset>,
}

impl Manifest {
    pub fn normalize(&mut self) {
        self.assets.sort_by_key(|asset| asset.id);
    }

    pub fn signing_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        let mut manifest = self.clone();
        manifest.normalize();
        let mut bytes = Vec::with_capacity(SIGNING_DOMAIN.len() + 256);
        bytes.extend_from_slice(SIGNING_DOMAIN);
        bytes.extend_from_slice(&serde_json::to_vec(&manifest)?);
        Ok(bytes)
    }

    pub fn manifest_sha256(&self) -> Result<String, serde_json::Error> {
        Ok(hex_encode(&Sha256::digest(self.signing_bytes()?)))
    }

    pub fn canonical_json(&self) -> Result<Vec<u8>, serde_json::Error> {
        let mut manifest = self.clone();
        manifest.normalize();
        serde_json::to_vec(&manifest)
    }
}

pub(super) struct LiveManifest {
    pub manifest: Manifest,
    pub signing_bytes: Vec<u8>,
    pub manifest_sha256: String,
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub(super) fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn is_pinned_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Canonical instance identity: lower-case origin (`scheme://host[:port]`),
/// default ports and any path/query/fragment dropped.
pub(super) fn instance_origin(raw: &str) -> Result<String, AppError> {
    let url = url::Url::parse(raw.trim())
        .map_err(|error| AppError::Usage(format!("invalid IronForge URL {raw:?}: {error}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(AppError::Usage(format!(
            "instance URL {raw:?} must use http or https"
        )));
    }
    Ok(url.origin().ascii_serialization())
}

/// Build the canonical manifest from the live release and its current assets.
/// Refuses unpinned targets and assets without a valid SHA-256 so a signed
/// manifest can never silently cover unverifiable content.
pub(super) async fn build_live_manifest(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    release: &Value,
) -> Result<LiveManifest, AppError> {
    let id = release_id(release)?;
    let tag_name = release
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::Other("release response lacks tag_name".into()))?
        .to_string();
    let target_commitish = release
        .get("target_commitish")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !is_pinned_commit(&target_commitish) {
        return Err(AppError::Other(format!(
            "release '{tag_name}' target {target_commitish:?} is not a pinned commit SHA; \
             a signed manifest binds a fixed commit (set --target to a commit SHA or use --verify-tag)"
        )));
    }
    let repository_id = release
        .get("repo_id")
        .and_then(Value::as_i64)
        .ok_or_else(|| AppError::Other("release response lacks repository id".into()))?;
    let instance = instance_origin(&ctx.host.url)?;
    let assets_value = ctx
        .client
        .releases(&repo.owner, &repo.name)
        .assets_raw(id)
        .await?;
    let items = assets_value
        .as_array()
        .ok_or_else(|| AppError::Other("release assets response is not an array".into()))?;
    let mut assets = Vec::with_capacity(items.len());
    for item in items {
        let asset_id = item
            .get("id")
            .and_then(Value::as_i64)
            .filter(|value| *value > 0)
            .ok_or_else(|| AppError::Other("release asset lacks a numeric id".into()))?;
        let filename = item
            .get("filename")
            .and_then(Value::as_str)
            .ok_or_else(|| AppError::Other(format!("asset {asset_id} lacks a filename")))?
            .to_string();
        let size = item
            .get("size")
            .and_then(Value::as_i64)
            .filter(|value| *value >= 0)
            .ok_or_else(|| AppError::Other(format!("asset {asset_id} lacks a valid size")))?;
        let sha256 = item
            .get("sha256")
            .and_then(Value::as_str)
            .filter(|sha| is_sha256_hex(sha.trim()))
            .map(|sha| sha.trim().to_ascii_lowercase())
            .ok_or_else(|| {
                AppError::Other(format!(
                    "asset {asset_id} '{filename}' has no valid recorded SHA-256; \
                     a signed manifest cannot bind an unverifiable asset"
                ))
            })?;
        assets.push(ManifestAsset {
            id: asset_id,
            filename,
            size,
            sha256,
        });
    }
    let mut manifest = Manifest {
        schema: MANIFEST_SCHEMA.to_string(),
        instance,
        repository_id,
        release_id: id,
        tag_name,
        target_commitish,
        assets,
    };
    manifest.normalize();
    if manifest
        .assets
        .windows(2)
        .any(|pair| pair[0].id == pair[1].id)
    {
        return Err(AppError::Other(
            "release assets response contains duplicate asset ids".into(),
        ));
    }
    let signing_bytes = manifest
        .signing_bytes()
        .map_err(|error| AppError::Other(format!("could not serialize manifest: {error}")))?;
    let manifest_sha256 = hex_encode(&Sha256::digest(&signing_bytes));
    Ok(LiveManifest {
        manifest,
        signing_bytes,
        manifest_sha256,
    })
}

fn write_export(path: &str, bytes: &[u8], what: &str) -> Result<(), AppError> {
    if let Some(parent) = Path::new(path).parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            return Err(AppError::Io(format!(
                "cannot write {what} to {path}: parent directory does not exist"
            )));
        }
    }
    std::fs::write(path, bytes)
        .map_err(|error| AppError::Io(format!("could not write {what} to {path}: {error}")))
}

/// Read a release (explicit tag or the explicit/automatic default stable
/// release) before exporting its manifest.
pub(super) async fn resolve_for_manifest(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    tag: Option<&str>,
) -> Result<Value, AppError> {
    match tag {
        Some(tag) => resolve_release_raw(ctx, repo, Some(tag)).await,
        None => resolve_stable_release_raw(ctx, repo).await,
    }
}

pub(super) async fn run_manifest(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: Option<&str>,
    output_path: Option<&str>,
    tbs_output: Option<&str>,
) -> Result<(), AppError> {
    let release = resolve_for_manifest(ctx, repo, tag).await?;
    let live = build_live_manifest(ctx, repo, &release).await?;
    let manifest_json = live
        .manifest
        .canonical_json()
        .map_err(|error| AppError::Other(format!("could not serialize manifest: {error}")))?;
    if let Some(path) = output_path {
        write_export(path, &manifest_json, "manifest")?;
    }
    if let Some(path) = tbs_output {
        write_export(path, &live.signing_bytes, "signing bytes")?;
    }
    let envelope = serde_json::json!({
        "schema": ENVELOPE_SCHEMA,
        "manifest": live.manifest,
        "manifest_sha256": live.manifest_sha256,
        "signing_input_base64": STANDARD.encode(&live.signing_bytes),
    });
    if let Some(template) = &cli.template {
        output::print_template(std::slice::from_ref(&envelope), template);
    } else {
        output::print_json(&envelope);
    }
    Ok(())
}
