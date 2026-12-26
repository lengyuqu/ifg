//! Verify build evidence with a locally provisioned instance key.

use std::io::Read;

use ed25519_dalek::{Signature, VerifyingKey};
use ifg_client::build_provenance::{
    AssetBuildProvenance, BuildProvenance, BuildStatement, SCHEMA, SIGNING_DOMAIN,
};
use ifg_client::TagSource;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::release::release_id;
use super::release_attestation::{decode_exact, normalize_key, unsupported_route};
use super::release_manifest::hex_encode;
use super::release_verify::{is_commit_sha, resolve_release_raw};
use super::CommandContext;
use crate::{cli::Cli, context::RepoContext, error::AppError, output};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustFile {
    version: u32,
    signer: Vec<Signer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signer {
    issuer: String,
    public_key: String,
}

fn read_trust(path: &str) -> Result<Vec<Signer>, AppError> {
    let mut text = String::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(65_537).read_to_string(&mut text))
        .map_err(|error| {
            AppError::Io(format!(
                "could not read provenance trust file {path}: {error}"
            ))
        })?;
    if text.len() > 65_536 {
        return Err(AppError::Usage(
            "provenance trust file exceeds 64 KiB".into(),
        ));
    }
    let mut trust: TrustFile = toml::from_str(&text)
        .map_err(|_| AppError::Usage(format!("invalid provenance trust file {path}")))?;
    if trust.version != 1 {
        return Err(AppError::Usage(format!(
            "unsupported provenance trust version {} (expected 1)",
            trust.version
        )));
    }
    for signer in &mut trust.signer {
        signer.public_key = normalize_key(&signer.public_key)?;
        signer.issuer = signer.issuer.trim_end_matches('/').to_owned();
        if signer.issuer.is_empty() {
            return Err(AppError::Usage(
                "build signer issuer must be an instance URL".into(),
            ));
        }
    }
    Ok(trust.signer)
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Status {
    Verified,
    NotAttested,
    Untrusted,
    Stale,
    ContentMismatch,
    InvalidSignature,
    Unavailable,
    Unsupported,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::NotAttested => "not_attested",
            Self::Untrusted => "untrusted",
            Self::Stale => "stale",
            Self::ContentMismatch => "content_mismatch",
            Self::InvalidSignature => "invalid_signature",
            Self::Unavailable => "unavailable",
            Self::Unsupported => "unsupported",
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Self::Verified => {
                "Trusted IronForge build proof matches the asset bytes and release tag."
            }
            Self::NotAttested => "No CI build provenance is recorded for this asset.",
            Self::Untrusted => {
                "The IronForge build signer is absent from the local provenance trust file."
            }
            Self::Stale => {
                "The release asset, repository, target or tag differs from the signed binding."
            }
            Self::ContentMismatch => {
                "The actual asset bytes differ from the signed size or SHA-256."
            }
            Self::InvalidSignature => "The build proof or Ed25519 signature is invalid.",
            Self::Unavailable => {
                "Build provenance, the current tag, or asset bytes could not be read."
            }
            Self::Unsupported => "The service does not advertise build provenance v1.",
        }
    }

    fn report(self) -> Value {
        json!({
            "status": self.name(),
            "verified": self == Self::Verified,
            "detail": self.detail(),
        })
    }
}

async fn capability(client: &BuildProvenance<'_>) -> Result<bool, Status> {
    match client.capability().await {
        Ok(cap) if cap.version == 1 => Ok(cap.signing_enabled),
        Ok(_) => Err(Status::Unsupported),
        Err(error) if unsupported_route(&error) => Err(Status::Unsupported),
        Err(_) => Err(Status::Unavailable),
    }
}

fn verify_signature(
    proof: AssetBuildProvenance,
    issuer: &str,
    signers: &[Signer],
) -> Result<BuildStatement, Status> {
    if proof.status == "not_attested" && proof.proof.is_none() {
        return Err(Status::NotAttested);
    }
    if proof.status != "current" && proof.status != "stale" {
        return Err(Status::InvalidSignature);
    }
    let envelope = proof.proof.ok_or(Status::InvalidSignature)?;
    if envelope.algorithm != "ed25519" || envelope.statement.len() > 32_768 {
        return Err(Status::InvalidSignature);
    }
    let key_bytes: [u8; 32] = signers
        .iter()
        .filter(|key| key.issuer == issuer)
        .filter_map(|key| decode_exact(&key.public_key, 32))
        .find(|bytes| hex_encode(&Sha256::digest(bytes)) == envelope.key_id)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(Status::Untrusted)?;
    let key = VerifyingKey::from_bytes(&key_bytes).map_err(|_| Status::Untrusted)?;
    let signature: [u8; 64] = decode_exact(&envelope.signature, 64)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(Status::InvalidSignature)?;
    let mut message = SIGNING_DOMAIN.to_vec();
    message.extend_from_slice(envelope.statement.as_bytes());
    key.verify_strict(&message, &Signature::from_bytes(&signature))
        .map_err(|_| Status::InvalidSignature)?;
    let statement: BuildStatement =
        serde_json::from_str(&envelope.statement).map_err(|_| Status::InvalidSignature)?;
    if statement.schema != SCHEMA
        || statement.issuer != issuer
        || statement.attempt < 1
        || statement.pipeline_id < 1
        || statement.job_id < 1
        || statement.artifact_id < 1
        || statement.repo_id < 1
        || statement.issued_at < 1
        || statement.workflow_path.is_empty()
        || statement.ref_name.is_empty()
        || statement.artifact_name.is_empty()
        || statement.workflow_commit != statement.commit_sha
        || !is_commit_sha(&statement.commit_sha)
        || !is_commit_sha(&statement.tag_object_sha)
        || !super::release_manifest::is_sha256_hex(&statement.sha256)
    {
        return Err(Status::InvalidSignature);
    }
    if proof.status == "stale" {
        return Err(Status::Stale);
    }
    Ok(statement)
}

pub(super) struct Verification<'a> {
    ctx: &'a CommandContext,
    repo: &'a RepoContext,
    release: &'a Value,
    signers: Vec<Signer>,
    capability: Result<bool, Status>,
    tag: Option<Result<TagSource, ifg_client::Error>>,
    rows: Vec<Value>,
    status: Option<Status>,
}

impl<'a> Verification<'a> {
    pub(super) async fn start(
        ctx: &'a CommandContext,
        repo: &'a RepoContext,
        release: &'a Value,
        trust: Option<&str>,
    ) -> Result<Self, AppError> {
        let signers = trust.map(read_trust).transpose()?.unwrap_or_default();
        let capability = capability(&ctx.client.build_provenance(&repo.owner, &repo.name)).await;
        Ok(Self {
            ctx,
            repo,
            release,
            signers,
            capability,
            tag: None,
            rows: Vec::new(),
            status: capability.err(),
        })
    }

    pub(super) async fn check(
        &mut self,
        asset: &Value,
        local: Option<(&str, u64)>,
        download: bool,
    ) {
        let asset_id = asset["id"].as_i64();
        let result = self.check_asset(asset, local, download).await;
        let status = result
            .as_ref()
            .map_or_else(|&status| status, |_| Status::Verified);
        let mut row = status.report();
        row["asset_id"] = json!(asset_id);
        row["filename"] = asset["filename"].clone();
        if let Ok(statement) = result {
            row["source"] = json!(statement);
        }
        self.rows.push(row);
        self.status = Some(self.status.map_or(status, |previous| previous.max(status)));
    }

    pub(super) fn unverified_file(&mut self, path: &Value) {
        let status = self.capability.err().unwrap_or(Status::Unavailable);
        let mut row = status.report();
        row["path"] = path.clone();
        self.rows.push(row);
        self.status = Some(self.status.map_or(status, |previous| previous.max(status)));
    }

    async fn check_asset(
        &mut self,
        asset: &Value,
        local: Option<(&str, u64)>,
        download: bool,
    ) -> Result<BuildStatement, Status> {
        self.capability?;
        let id = asset["id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or(Status::Stale)?;
        let proof = self
            .ctx
            .client
            .build_provenance(&self.repo.owner, &self.repo.name)
            .asset(id)
            .await
            .map_err(|_| Status::Unavailable)?;
        let issuer = self.ctx.client.base_url().as_str().trim_end_matches('/');
        let statement = verify_signature(proof, issuer, &self.signers)?;
        let tag_name = self.release["tag_name"].as_str().ok_or(Status::Stale)?;
        if statement.repository != self.repo.to_string()
            || self.release["repo_id"] != statement.repo_id
            || self.release["id"] != statement.release_id
            || self.release["target_commitish"] != statement.commit_sha
            || statement.release_tag != tag_name
            || asset["release_id"] != statement.release_id
            || id != statement.asset_id
            || asset["filename"] != statement.asset_name
        {
            return Err(Status::Stale);
        }
        let releases = self.ctx.client.releases(&self.repo.owner, &self.repo.name);
        if self.tag.is_none() {
            self.tag = Some(releases.tag_source(tag_name).await);
        }
        let tag = match self.tag.as_ref().expect("tag lookup completed") {
            Ok(tag) => tag,
            Err(error) if error.is_not_found() => return Err(Status::Stale),
            Err(_) => return Err(Status::Unavailable),
        };
        if tag.tag != tag_name
            || tag.commit_sha != statement.commit_sha
            || tag.object_sha != statement.tag_object_sha
        {
            return Err(Status::Stale);
        }
        let matches = if download {
            let mut response = releases
                .download(id)
                .await
                .map_err(|_| Status::Unavailable)?;
            let mut digest = Sha256::new();
            let mut size = 0_u64;
            while let Some(chunk) = response.chunk().await.map_err(|_| Status::Unavailable)? {
                size = size.saturating_add(chunk.len() as u64);
                if size > statement.size {
                    return Err(Status::ContentMismatch);
                }
                digest.update(chunk);
            }
            size == statement.size && hex_encode(&digest.finalize()) == statement.sha256
        } else {
            let (digest, size) = local.ok_or(Status::Unavailable)?;
            size == statement.size && digest.eq_ignore_ascii_case(&statement.sha256)
        };
        if !matches {
            return Err(Status::ContentMismatch);
        }
        Ok(statement)
    }

    pub(super) fn finish(self, strict: bool, failures: &mut Vec<Value>) -> Value {
        let status = self.status.unwrap_or(Status::NotAttested);
        let mut report = status.report();
        report["assets"] = json!(self.rows);
        if strict && status != Status::Verified {
            failures.push(json!({
                "kind": format!("provenance_{}", status.name()),
                "message": status.detail(),
            }));
        }
        report
    }
}

async fn ensure_capability(client: &BuildProvenance<'_>) -> Result<bool, AppError> {
    match client.capability().await {
        Ok(capability) if capability.version == 1 => Ok(capability.signing_enabled),
        Ok(_) => Err(AppError::Other(Status::Unsupported.detail().into())),
        Err(error) if unsupported_route(&error) => {
            Err(AppError::Other(Status::Unsupported.detail().into()))
        }
        Err(error) => Err(error.into()),
    }
}

fn print(cli: &Cli, value: &Value) {
    if let Some(template) = &cli.template {
        output::print_template(std::slice::from_ref(value), template);
    } else {
        output::print_json(value);
    }
}

pub(super) async fn show_artifact(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    artifact_id: i64,
) -> Result<(), AppError> {
    let client = ctx.client.build_provenance(&repo.owner, &repo.name);
    ensure_capability(&client).await?;
    print(cli, &client.artifact(artifact_id).await?);
    Ok(())
}

pub(super) async fn show_asset(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: Option<&str>,
    asset_id: i64,
) -> Result<(), AppError> {
    let client = ctx.client.build_provenance(&repo.owner, &repo.name);
    ensure_capability(&client).await?;
    let release = resolve_release_raw(ctx, repo, tag).await?;
    let release_id = release_id(&release)?;
    let assets = ctx
        .client
        .releases(&repo.owner, &repo.name)
        .assets(release_id)
        .await?;
    if !assets
        .iter()
        .any(|asset| asset.id == asset_id && asset.release_id == release_id)
    {
        return Err(AppError::NotFound(format!(
            "asset {asset_id} is outside release {release_id}"
        )));
    }
    print(cli, &client.asset_raw(asset_id).await?);
    Ok(())
}

pub(super) async fn bind(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: &str,
    asset_id: i64,
    artifact_id: i64,
) -> Result<(), AppError> {
    let client = ctx.client.build_provenance(&repo.owner, &repo.name);
    if !ensure_capability(&client).await? {
        return Err(AppError::Other(
            "IronForge build signing is disabled".into(),
        ));
    }
    let release = resolve_release_raw(ctx, repo, Some(tag)).await?;
    let result = client
        .bind(release_id(&release)?, asset_id, artifact_id)
        .await?;
    if result["status"] != "current" || !result["proof"].is_object() {
        return Err(AppError::Other(
            "IronForge did not return a current build binding".into(),
        ));
    }
    print(cli, &result);
    Ok(())
}
