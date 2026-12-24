//! Detached publisher signatures: submit, list and locally verify attestations.
//!
//! Trust is always local: the server stores public keys and signatures and
//! never decides whether a key is trusted. `--trust-file` names the keys the
//! caller chooses to trust; a server-supplied public key is only reported as
//! "valid signature from an untrusted key" unless the same bytes appear there.

use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::release::release_id;
use super::release_manifest::{
    build_live_manifest, hex_encode, resolve_for_manifest, LiveManifest, Manifest, MANIFEST_SCHEMA,
};
use crate::cli::Cli;
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SIGNATURE_FILE_BYTES: u64 = 64 * 1024;

#[derive(Debug, Deserialize)]
struct TrustFile {
    version: u32,
    #[serde(default, alias = "publishers")]
    publisher: Vec<TrustPublisher>,
}

#[derive(Debug, Deserialize)]
struct TrustPublisher {
    name: String,
    public_key: String,
}

#[derive(Debug, Clone)]
pub(super) struct TrustedKey {
    pub name: String,
    pub public_key: String,
}

#[derive(Debug, Clone, Default)]
pub(super) struct TrustStore {
    pub configured: bool,
    pub keys: Vec<TrustedKey>,
}

impl TrustStore {
    pub fn lookup(&self, public_key: &str) -> Option<&TrustedKey> {
        let normalized = normalize_key(public_key).ok()?;
        self.keys
            .iter()
            .find(|key| key.public_key.eq_ignore_ascii_case(&normalized))
    }
}

pub(super) fn decode_exact(value: &str, len: usize) -> Option<Vec<u8>> {
    let bytes = STANDARD.decode(value.trim()).ok()?;
    (bytes.len() == len).then_some(bytes)
}

/// Normalize a public key given as 32 raw bytes, base64 text or 64-char hex.
pub(super) fn normalize_key_input(raw: &[u8]) -> Result<String, AppError> {
    if raw.len() == 32 {
        return Ok(STANDARD.encode(raw));
    }
    let text = std::str::from_utf8(raw)
        .map_err(|_| AppError::Usage("public key file is neither 32 raw bytes nor text".into()))?
        .trim();
    if let Some(bytes) = decode_exact(text, 32) {
        return Ok(STANDARD.encode(bytes));
    }
    let hex = text.strip_prefix("0x").unwrap_or(text);
    if hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        if let Some(bytes) = decode_hex(hex) {
            if bytes.len() == 32 {
                return Ok(STANDARD.encode(bytes));
            }
        }
    }
    Err(AppError::Usage(
        "public key must be 32 raw bytes, base64 (44 chars) or 64 hex chars for Ed25519".into(),
    ))
}

/// Normalize a detached signature given as 64 raw bytes, base64 text or hex.
pub(super) fn normalize_signature_input(raw: &[u8]) -> Result<String, AppError> {
    if raw.len() == 64 {
        return Ok(STANDARD.encode(raw));
    }
    let text = std::str::from_utf8(raw)
        .map_err(|_| AppError::Usage("signature file is neither 64 raw bytes nor text".into()))?
        .trim();
    if let Some(bytes) = decode_exact(text, 64) {
        return Ok(STANDARD.encode(bytes));
    }
    let hex = text.strip_prefix("0x").unwrap_or(text);
    if hex.len() == 128 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        if let Some(bytes) = decode_hex(hex) {
            if bytes.len() == 64 {
                return Ok(STANDARD.encode(bytes));
            }
        }
    }
    Err(AppError::Usage(
        "signature must be 64 raw bytes, base64 (88 chars) or 128 hex chars for Ed25519".into(),
    ))
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for pair in bytes.as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

pub(super) fn normalize_key(public_key: &str) -> Result<String, AppError> {
    let bytes = decode_exact(public_key, 32)
        .ok_or_else(|| AppError::Usage("public key is not valid Ed25519 base64".into()))?;
    Ok(STANDARD.encode(bytes))
}

pub(super) fn key_fingerprint(public_key: &str) -> String {
    match decode_exact(public_key, 32) {
        Some(bytes) => hex_encode(&Sha256::digest(&bytes))[..16].to_string(),
        None => "invalid-key".to_string(),
    }
}

/// Ed25519 verification over exact bytes with raw base64 key/signature.
pub(super) fn verify_ed25519(public_key: &str, signature: &str, message: &[u8]) -> bool {
    let Some(key_bytes) = decode_exact(public_key, 32) else {
        return false;
    };
    let Some(sig_bytes) = decode_exact(signature, 64) else {
        return false;
    };
    let key: [u8; 32] = key_bytes.try_into().expect("32 bytes");
    let sig: [u8; 64] = sig_bytes.try_into().expect("64 bytes");
    let Ok(verifying) = VerifyingKey::from_bytes(&key) else {
        return false;
    };
    verifying
        .verify(message, &Signature::from_bytes(&sig))
        .is_ok()
}

pub(super) fn load_trust_file(path: &str) -> Result<TrustStore, AppError> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| AppError::Io(format!("could not read trust file {path}: {error}")))?;
    let parsed: TrustFile = toml::from_str(&text)
        .map_err(|error| AppError::Usage(format!("invalid trust file {path}: {error}")))?;
    if parsed.version != 1 {
        return Err(AppError::Usage(format!(
            "unsupported trust file version {} in {path} (expected 1)",
            parsed.version
        )));
    }
    let mut keys = Vec::with_capacity(parsed.publisher.len());
    for publisher in parsed.publisher {
        let name = publisher.name.trim();
        if name.is_empty() {
            return Err(AppError::Usage(format!(
                "trust file {path}: publisher name cannot be empty"
            )));
        }
        let public_key = normalize_key(&publisher.public_key).map_err(|error| {
            AppError::Usage(format!("trust file {path}: publisher '{name}': {error}"))
        })?;
        if keys
            .iter()
            .any(|key: &TrustedKey| key.public_key.eq_ignore_ascii_case(&public_key))
        {
            return Err(AppError::Usage(format!(
                "trust file {path}: duplicate publisher key for '{name}'"
            )));
        }
        keys.push(TrustedKey {
            name: name.to_string(),
            public_key,
        });
    }
    Ok(TrustStore {
        configured: true,
        keys,
    })
}

/// An older IronForge has no attestation route: it either answers 404/405 or
/// falls through to the SPA HTML page with HTTP 200, which fails JSON decode.
pub(super) fn unsupported_route(error: &ifg_client::Error) -> bool {
    if error.is_not_found() || error.status() == Some(405) {
        return true;
    }
    matches!(
        error,
        ifg_client::Error::Decode { body_snippet, .. }
            if {
                let lower = body_snippet.trim_start().to_ascii_lowercase();
                lower.starts_with("<!doctype html") || lower.starts_with("<html") || lower.starts_with('<')
            }
    )
}

fn read_limited(path: &str, what: &str, limit: u64) -> Result<Vec<u8>, AppError> {
    let metadata = std::fs::metadata(Path::new(path))
        .map_err(|error| AppError::Io(format!("could not read {what} {path}: {error}")))?;
    if !metadata.is_file() {
        return Err(AppError::Usage(format!(
            "{what} {path} is not a regular file"
        )));
    }
    if metadata.len() > limit {
        return Err(AppError::Usage(format!(
            "{what} {path} is larger than {limit} bytes"
        )));
    }
    std::fs::read(path)
        .map_err(|error| AppError::Io(format!("could not read {what} {path}: {error}")))
}

fn parse_manifest_bytes(bytes: &[u8]) -> Result<Manifest, AppError> {
    let mut manifest: Manifest = serde_json::from_slice(bytes).map_err(|error| {
        AppError::Usage(format!("manifest is not valid version 1 JSON: {error}"))
    })?;
    if manifest.schema != MANIFEST_SCHEMA {
        return Err(AppError::Usage(format!(
            "unsupported manifest schema {:?} (expected {MANIFEST_SCHEMA})",
            manifest.schema
        )));
    }
    manifest.normalize();
    Ok(manifest)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_attest(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: &str,
    manifest_path: &str,
    public_key: Option<&str>,
    public_key_file: Option<&str>,
    signature_file: &str,
) -> Result<(), AppError> {
    let manifest_bytes = read_limited(manifest_path, "manifest", MAX_MANIFEST_BYTES)?;
    let manifest = parse_manifest_bytes(&manifest_bytes)?;
    let signing_bytes = manifest
        .signing_bytes()
        .map_err(|error| AppError::Other(format!("could not serialize manifest: {error}")))?;
    let computed_digest = hex_encode(&Sha256::digest(&signing_bytes));

    let public_key_b64 = match (public_key, public_key_file) {
        (Some(value), None) => normalize_key_input(value.as_bytes())?,
        (None, Some(path)) => {
            let raw = read_limited(path, "public key file", 4096)?;
            normalize_key_input(&raw)?
        }
        _ => {
            return Err(AppError::Usage(
                "pass exactly one of --public-key or --public-key-file".into(),
            ))
        }
    };
    let signature_raw = read_limited(signature_file, "signature file", MAX_SIGNATURE_FILE_BYTES)?;
    let signature_b64 = normalize_signature_input(&signature_raw)?;
    if !verify_ed25519(&public_key_b64, &signature_b64, &signing_bytes) {
        return Err(AppError::Other(format!(
            "signature does not verify for {manifest_path} (manifest SHA-256 {computed_digest}); \
             sign the exact bytes exported by --tbs-output"
        )));
    }

    let release = super::release_verify::resolve_release_raw(ctx, repo, Some(tag)).await?;
    let id = release_id(&release)?;
    let request = json!({
        "manifest": manifest,
        "algorithm": "ed25519",
        "public_key": public_key_b64,
        "signature": signature_b64,
    });
    let value = ctx
        .client
        .releases(&repo.owner, &repo.name)
        .submit_attestation_raw(id, &request)
        .await
        .map_err(|error| {
            if unsupported_route(&error) {
                AppError::NotFound(format!(
                    "server does not support release attestations (upgrade IronForge): {error}"
                ))
            } else {
                AppError::Client(error)
            }
        })?;
    if value.get("manifest_sha256").and_then(Value::as_str) != Some(computed_digest.as_str()) {
        return Err(AppError::Other(format!(
            "server stored attestation for a different manifest digest than {computed_digest}"
        )));
    }
    if value.get("current").and_then(Value::as_bool) == Some(false) {
        return Err(AppError::Other(
            "server stored the attestation as stale; the release changed during submission".into(),
        ));
    }
    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    output::line!(
        "Stored attestation {} for release {} (id {}) from Ed25519 key {} (manifest {})",
        value.get("id").and_then(Value::as_i64).unwrap_or(0),
        output::sanitize(tag),
        id,
        key_fingerprint(&public_key_b64),
        computed_digest
    );
    Ok(())
}

pub(super) async fn run_attestations(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: Option<&str>,
) -> Result<(), AppError> {
    let release = resolve_for_manifest(ctx, repo, tag).await?;
    let id = release_id(&release)?;
    let tag_name = release
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let live: Option<LiveManifest> = build_live_manifest(ctx, repo, &release).await.ok();
    let response = ctx
        .client
        .releases(&repo.owner, &repo.name)
        .list_attestations_raw(id)
        .await
        .map_err(|error| {
            if unsupported_route(&error) {
                AppError::NotFound(format!(
                    "server does not support release attestations (upgrade IronForge): {error}"
                ))
            } else {
                AppError::Client(error)
            }
        })?;
    let records = response
        .get("attestations")
        .and_then(Value::as_array)
        .ok_or_else(|| AppError::Other("attestations response lacks an array".into()))?;
    let mut rows = Vec::with_capacity(records.len());
    for record in records {
        let mut row = record.clone();
        let server_current = record.get("current").and_then(Value::as_bool);
        row["server_current"] = json!(server_current);
        let parsed = record
            .get("manifest")
            .and_then(|value| serde_json::from_value::<Manifest>(value.clone()).ok())
            .map(|mut manifest| {
                manifest.normalize();
                manifest
            });
        let public_key = record
            .get("public_key")
            .and_then(Value::as_str)
            .unwrap_or("");
        let signature = record
            .get("signature")
            .and_then(Value::as_str)
            .unwrap_or("");
        row["key_fingerprint"] = json!(key_fingerprint(public_key));
        row["trust"] = json!("not_evaluated");
        if let Some(manifest) = &parsed {
            let signing = manifest.signing_bytes().ok();
            let digest = manifest.manifest_sha256().ok();
            let digest_matches =
                digest.as_deref() == record.get("manifest_sha256").and_then(Value::as_str);
            let signature_valid = digest_matches
                && signing
                    .as_deref()
                    .is_some_and(|bytes| verify_ed25519(public_key, signature, bytes));
            row["manifest_digest_matches"] = json!(digest_matches);
            row["signature_valid"] = json!(signature_valid);
            let current = live.as_ref().map(|live| manifest == &live.manifest);
            row["current_manifest_match"] = json!(current);
            if let Some(current) = current {
                row["current"] = json!(current);
            }
        } else {
            row["manifest_digest_matches"] = json!(false);
            row["signature_valid"] = json!(false);
            row["current_manifest_match"] = json!(false);
            row["current"] = json!(false);
        }
        rows.push(row);
    }
    let report = json!({
        "release_id": id,
        "tag_name": tag_name,
        "live_manifest_sha256": live.as_ref().map(|live| live.manifest_sha256.clone()),
        "attestations": rows,
    });
    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&report), template),
            None => output::print_json(&report),
        }
        return Ok(());
    }
    output::line!(
        "Release {tag_name} (id {id}): {} stored attestation(s)",
        report["attestations"].as_array().map(Vec::len).unwrap_or(0)
    );
    if let Some(items) = report["attestations"].as_array() {
        if !items.is_empty() {
            let table: Vec<Vec<String>> = items
                .iter()
                .map(|item| {
                    vec![
                        item["id"].as_i64().unwrap_or(0).to_string(),
                        item["algorithm"].as_str().unwrap_or("").to_string(),
                        item["key_fingerprint"].as_str().unwrap_or("").to_string(),
                        item["manifest_sha256"]
                            .as_str()
                            .map(|sha| sha.chars().take(12).collect())
                            .unwrap_or_default(),
                        if item["signature_valid"].as_bool() == Some(true) {
                            "valid".into()
                        } else {
                            "invalid".into()
                        },
                        if item["current"].as_bool() == Some(true) {
                            "current".into()
                        } else {
                            "stale".into()
                        },
                    ]
                })
                .collect();
            output::print_table(&["ID", "ALG", "KEY", "MANIFEST", "SIG", "CONTENT"], &table);
        }
    }
    output::line!("Publisher trust: not evaluated (use release verify --attestation --trust-file for local verification)");
    Ok(())
}

/// Legacy `attestation` object kept for older scripts when no check was asked.
pub(super) fn legacy_attestation_not_checked() -> Value {
    json!({
        "status": "unsupported",
        "provided": false,
        "detail": "IronForge exposes no signed release attestation or publisher-signature API; publisher identity and build provenance are not provided."
    })
}

pub(super) fn not_checked_proof() -> Value {
    json!({
        "status": "not_checked",
        "checked": false,
        "required": false,
        "signature_validity": "not_checked",
        "publisher_trust": "not_checked",
        "build_provenance": "not_attested",
        "trust_configured": false,
        "live_manifest_sha256": Value::Null,
        "detail": "pass --attestation to verify stored signatures and --trust-file to name trusted publishers; --require-attestation makes a trusted proof mandatory",
        "records": [],
    })
}

pub(super) struct ProofOutcome {
    pub signature_validity: &'static str,
    pub publisher_trust: &'static str,
    pub proof: Value,
    pub legacy_attestation: Value,
    pub failures: Vec<Value>,
}

#[allow(clippy::too_many_arguments)]
fn build_proof(
    status: &'static str,
    signature_validity: &'static str,
    publisher_trust: &'static str,
    detail: String,
    live_manifest_sha256: Option<&str>,
    trust_configured: bool,
    trusted_publishers: Vec<String>,
    records: Vec<Value>,
    required: bool,
) -> Value {
    json!({
        "status": status,
        "checked": true,
        "required": required,
        "signature_validity": signature_validity,
        "publisher_trust": publisher_trust,
        "build_provenance": "not_attested",
        "detail": detail,
        "trust_configured": trust_configured,
        "trusted_publishers": trusted_publishers,
        "live_manifest_sha256": live_manifest_sha256,
        "records": records,
    })
}

fn fail_if_required(require: bool, kind: &str, message: String) -> Vec<Value> {
    if require {
        vec![json!({ "kind": kind, "message": message })]
    } else {
        Vec::new()
    }
}

/// Verify stored attestations for the current release manifest against the
/// explicit trust file. Returns a report; only `--require-attestation` turns
/// a missing/untrusted/invalid/stale proof into failures.
pub(super) async fn check_release_proof(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    release: &Value,
    trust_file: Option<&str>,
    require: bool,
) -> Result<ProofOutcome, AppError> {
    let trust = match trust_file {
        Some(path) => load_trust_file(path)?,
        None => TrustStore::default(),
    };
    let id = release_id(release)?;
    let live = match build_live_manifest(ctx, repo, release).await {
        Ok(live) => live,
        Err(error) => {
            let detail = format!("cannot build the current manifest: {error}");
            let legacy = json!({
                "status": "manifest_unavailable",
                "provided": false,
                "detail": detail,
            });
            let proof = build_proof(
                "manifest_unavailable",
                "not_checked",
                "unverified",
                detail.clone(),
                None,
                trust.configured,
                Vec::new(),
                Vec::new(),
                require,
            );
            return Ok(ProofOutcome {
                signature_validity: "not_checked",
                publisher_trust: "unverified",
                proof,
                legacy_attestation: legacy,
                failures: fail_if_required(require, "attestation_unavailable", detail),
            });
        }
    };
    let response = match ctx
        .client
        .releases(&repo.owner, &repo.name)
        .list_attestations_raw(id)
        .await
    {
        Ok(response) => response,
        Err(error) if unsupported_route(&error) => {
            let detail = format!(
                "server does not support release attestations (upgrade IronForge): {error}"
            );
            let legacy = json!({
                "status": "unsupported",
                "provided": false,
                "detail": detail,
            });
            let proof = build_proof(
                "unsupported",
                "not_checked",
                "unverified",
                detail.clone(),
                Some(&live.manifest_sha256),
                trust.configured,
                Vec::new(),
                Vec::new(),
                require,
            );
            return Ok(ProofOutcome {
                signature_validity: "not_checked",
                publisher_trust: "unverified",
                proof,
                legacy_attestation: legacy,
                failures: fail_if_required(require, "attestation_unsupported", detail),
            });
        }
        Err(error) => {
            let detail = format!("could not read release attestations: {error}");
            let legacy = json!({
                "status": "error",
                "provided": false,
                "detail": detail,
            });
            let proof = build_proof(
                "error",
                "not_checked",
                "unverified",
                detail.clone(),
                Some(&live.manifest_sha256),
                trust.configured,
                Vec::new(),
                Vec::new(),
                require,
            );
            return Ok(ProofOutcome {
                signature_validity: "not_checked",
                publisher_trust: "unverified",
                proof,
                legacy_attestation: legacy,
                failures: fail_if_required(require, "attestation_error", detail),
            });
        }
    };
    let records = response
        .get("attestations")
        .and_then(Value::as_array)
        .ok_or_else(|| AppError::Other("attestations response lacks an array".into()))?;
    if records.is_empty() {
        let detail = "release has no stored publisher attestations".to_string();
        let legacy = json!({
            "status": "unsigned",
            "provided": false,
            "detail": detail,
        });
        let proof = build_proof(
            "unsigned",
            "none",
            "unverified",
            detail.clone(),
            Some(&live.manifest_sha256),
            trust.configured,
            Vec::new(),
            Vec::new(),
            require,
        );
        return Ok(ProofOutcome {
            signature_validity: "none",
            publisher_trust: "unverified",
            proof,
            legacy_attestation: legacy,
            failures: fail_if_required(require, "attestation_unsigned", detail),
        });
    }

    let mut rows = Vec::with_capacity(records.len());
    let mut verified_publishers = Vec::new();
    let mut valid_untrusted = false;
    let mut invalid_present = false;
    let mut stale_records = 0usize;
    for record in records {
        let record_id = record.get("id").and_then(Value::as_i64);
        let claimed_digest = record
            .get("manifest_sha256")
            .and_then(Value::as_str)
            .unwrap_or("");
        let public_key = record
            .get("public_key")
            .and_then(Value::as_str)
            .unwrap_or("");
        let signature = record
            .get("signature")
            .and_then(Value::as_str)
            .unwrap_or("");
        let fingerprint = key_fingerprint(public_key);
        let trusted = trust.lookup(public_key).cloned();
        let parsed = record
            .get("manifest")
            .and_then(|value| serde_json::from_value::<Manifest>(value.clone()).ok())
            .map(|mut manifest| {
                manifest.normalize();
                manifest
            });
        let mut digest_matches = false;
        let mut signature_valid = false;
        let mut matches_current = false;
        let record_detail: String;
        let mut row_status = "invalid_signature";
        if let Some(manifest) = &parsed {
            let signing = manifest.signing_bytes().ok();
            let digest = manifest.manifest_sha256();
            digest_matches = matches!(
                (&digest, Some(claimed_digest)),
                (Ok(computed), Some(claimed)) if computed.eq_ignore_ascii_case(claimed)
            );
            signature_valid = digest_matches
                && signing
                    .as_deref()
                    .is_some_and(|bytes| verify_ed25519(public_key, signature, bytes));
            matches_current = *manifest == live.manifest;
            if !digest_matches {
                record_detail = "recorded digest does not match the stored manifest bytes".into();
            } else if !signature_valid {
                record_detail = "Ed25519 signature does not verify over the stored manifest".into();
            } else if !matches_current {
                stale_records += 1;
                row_status = "stale";
                record_detail =
                    "signature is valid for an older/different manifest and does not cover current content".into();
            } else if let Some(trusted) = &trusted {
                row_status = "verified";
                record_detail =
                    "signature is valid for the current manifest and the key is in the local trust file"
                        .into();
                if !verified_publishers.contains(&trusted.name) {
                    verified_publishers.push(trusted.name.clone());
                }
            } else {
                valid_untrusted = true;
                row_status = "untrusted_key";
                record_detail = if trust.configured {
                    "signature is valid for the current manifest but the key is not in the local trust file".into()
                } else {
                    "signature is valid for the current manifest but no trust file was provided"
                        .into()
                };
            }
        } else {
            record_detail = "stored attestation lacks a valid version 1 manifest".into();
        }
        if row_status == "invalid_signature" {
            invalid_present = true;
        }
        rows.push(json!({
            "id": record_id,
            "manifest_sha256": claimed_digest,
            "manifest_digest_matches": digest_matches,
            "signature_valid": signature_valid,
            "matches_current_manifest": matches_current,
            "signer": {
                "key_fingerprint": fingerprint,
                "publisher": trusted.as_ref().map(|key| key.name.clone()),
                "trusted": trusted.is_some(),
            },
            "status": row_status,
            "detail": record_detail,
        }));
    }

    let status = if !verified_publishers.is_empty() {
        "verified"
    } else if valid_untrusted {
        "untrusted_key"
    } else if invalid_present {
        "invalid_signature"
    } else {
        "stale"
    };
    let (signature_validity, publisher_trust) = match status {
        "verified" => ("valid", "trusted"),
        "untrusted_key" => ("valid", "untrusted"),
        "invalid_signature" => ("invalid", "unverified"),
        _ => ("valid", "unverified"),
    };
    let detail = match status {
        "verified" => format!(
            "verified publisher signature from trusted key(s): {}",
            verified_publishers.join(", ")
        ),
        "untrusted_key" => {
            if trust.configured {
                "signature is valid for the current manifest but no signer key is in the local trust file".into()
            } else {
                "signature is valid for the current manifest but no trust file was provided; publisher trust is not established".into()
            }
        }
        "invalid_signature" => "stored attestation signature or manifest digest is invalid".into(),
        _ => format!(
            "{stale_records} stored signature(s) are valid for older manifests but none covers the current manifest"
        ),
    };
    let failure_kind = match status {
        "verified" => None,
        "untrusted_key" => Some("attestation_untrusted_key"),
        "invalid_signature" => Some("attestation_invalid_signature"),
        _ => Some("attestation_stale"),
    };
    let failures = match failure_kind {
        Some(kind) => fail_if_required(require, kind, format!("{status}: {detail}")),
        None => Vec::new(),
    };
    let legacy = json!({
        "status": status,
        "provided": !rows.is_empty(),
        "detail": detail,
    });
    let proof = build_proof(
        status,
        signature_validity,
        publisher_trust,
        detail,
        Some(&live.manifest_sha256),
        trust.configured,
        verified_publishers,
        rows,
        require,
    );
    Ok(ProofOutcome {
        signature_validity,
        publisher_trust,
        proof,
        legacy_attestation: legacy,
        failures,
    })
}
