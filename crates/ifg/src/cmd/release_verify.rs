//! `ifg release verify` and `ifg release verify-asset`: report local file
//! integrity, the release manifest, digest provenance and tag source.
//!
//! Publisher trust requires explicit attestation verification and local trust.
//! Default verification retains the original digest and tag checks.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use serde_json::{json, Value};

use super::release::{release_id, resolve_stable_release_raw};
use super::release_attestation::{
    check_release_proof, legacy_attestation_not_checked, not_checked_proof, ProofOutcome,
};
use super::release_provenance::Verification;
use crate::cli::Cli;
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

fn digest_source_object() -> Value {
    json!({
        "source": "release_asset_record",
        "trust": "server_metadata_only",
        "detail": "SHA-256 values come from the release asset manifest on the same server; they detect corruption or tampering after publication but do not authenticate the publisher."
    })
}

fn build_provenance_object() -> Value {
    json!({
        "status": "not_attested",
        "verified": false,
        "detail": "Build provenance checks were not requested. Use --provenance-trust-file to evaluate CI build evidence."
    })
}

fn content_digest_object(manifest: &ManifestReport) -> Value {
    json!({
        "status": if manifest.failures.is_empty() { "verified" } else { "failed" },
        "asset_count": manifest.assets.len(),
        "missing_digest_count": manifest.missing_digests,
        "detail": "SHA-256 values are compared with the release asset records returned by the same server; they detect corruption and tampering after upload but do not authenticate the publisher.",
    })
}

struct ProofFields {
    legacy_attestation: Value,
    proof: Value,
    signature_validity: &'static str,
    publisher_trust_top: &'static str,
    failures: Vec<Value>,
}

async fn evaluate_proof(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    release: &Value,
    options: &VerifyOptions,
) -> Result<ProofFields, AppError> {
    if !options.attestation {
        return Ok(ProofFields {
            legacy_attestation: legacy_attestation_not_checked(),
            proof: not_checked_proof(),
            signature_validity: "not_checked",
            publisher_trust_top: "unverified",
            failures: Vec::new(),
        });
    }
    let ProofOutcome {
        proof,
        legacy_attestation,
        signature_validity,
        publisher_trust,
        failures,
        ..
    } = check_release_proof(
        ctx,
        repo,
        release,
        options.trust_file.as_deref(),
        options.require_attestation,
    )
    .await?;
    let publisher_trust_top = match publisher_trust {
        "trusted" => "trusted",
        "untrusted" => "untrusted",
        _ => "unverified",
    };
    Ok(ProofFields {
        legacy_attestation,
        proof,
        signature_validity,
        publisher_trust_top,
        failures,
    })
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Debug, Clone, Default)]
pub(super) struct VerifyOptions {
    pub remote: bool,
    /// Run signature/trust checks over stored attestations.
    pub attestation: bool,
    /// Fail unless a trusted valid attestation covers the current manifest.
    pub require_attestation: bool,
    pub trust_file: Option<String>,
    pub require_provenance: bool,
    pub provenance_trust_file: Option<String>,
}

impl VerifyOptions {
    async fn build_verification<'a>(
        &self,
        ctx: &'a super::CommandContext,
        repo: &'a RepoContext,
        release: &'a Value,
    ) -> Result<Option<Verification<'a>>, AppError> {
        if !self.require_provenance && self.provenance_trust_file.is_none() {
            return Ok(None);
        }
        Verification::start(ctx, repo, release, self.provenance_trust_file.as_deref())
            .await
            .map(Some)
    }
}

pub(super) fn is_commit_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) async fn resolve_release_raw(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    tag: Option<&str>,
) -> Result<Value, AppError> {
    match tag {
        Some(tag) => {
            let releases = ctx.client.releases(&repo.owner, &repo.name);
            releases
                .get_by_tag_raw(tag)
                .await?
                .ok_or_else(|| AppError::NotFound(format!("release '{tag}' not found in {repo}")))
        }
        None => resolve_stable_release_raw(ctx, repo).await,
    }
}

fn failure(kind: &str, message: impl Into<String>) -> Value {
    json!({ "kind": kind, "message": message.into() })
}

struct ManifestReport {
    assets: Vec<Value>,
    failures: Vec<Value>,
    duplicates: Vec<Value>,
    missing_digests: usize,
}

fn parse_manifest(value: &Value) -> Result<ManifestReport, AppError> {
    let items = value
        .as_array()
        .ok_or_else(|| AppError::Other("release assets response is not an array".into()))?;
    let mut failures = Vec::new();
    let mut asset_rows = Vec::new();
    let mut name_ids: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let mut parsed: Vec<(i64, String, Value)> = Vec::new();
    for item in items {
        let Some(id) = item.get("id").and_then(Value::as_i64) else {
            failures.push(failure(
                "invalid_asset_record",
                "asset record lacks a numeric id",
            ));
            continue;
        };
        let Some(filename) = item.get("filename").and_then(Value::as_str) else {
            failures.push(failure(
                "invalid_asset_record",
                format!("asset {id} lacks a filename"),
            ));
            continue;
        };
        name_ids.entry(filename.to_string()).or_default().push(id);
        let digest_value = item.get("sha256").cloned().unwrap_or(Value::Null);
        let digest_status = match &digest_value {
            Value::Null => "missing_digest",
            Value::String(text) if text.trim().is_empty() => "missing_digest",
            Value::String(text) if is_sha256(text.trim()) => "ok",
            _ => "invalid_digest",
        };
        parsed.push((id, filename.to_string(), item.clone()));
        asset_rows.push(json!({
            "id": id,
            "filename": filename,
            "size": item.get("size").cloned().unwrap_or(Value::Null),
            "sha256": digest_value,
            "digest_status": digest_status,
            "status": digest_status,
            "digest_source": "release_asset_record",
        }));
    }
    let mut duplicates = Vec::new();
    for (filename, ids) in &name_ids {
        if ids.len() > 1 {
            duplicates.push(json!({ "filename": filename, "asset_ids": ids }));
            failures.push(failure(
                "duplicate_filename",
                format!(
                    "release has {} assets named '{}' (ids {}); filename lookup is ambiguous",
                    ids.len(),
                    filename,
                    ids.iter()
                        .map(i64::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
    }
    let mut missing_digests = 0;
    for row in asset_rows.iter_mut() {
        let id = row["id"].as_i64().unwrap_or_default();
        let filename = row["filename"].as_str().unwrap_or_default().to_string();
        let digest = row["sha256"].clone();
        let (status, digest) = match &digest {
            Value::Null => {
                missing_digests += 1;
                failures.push(failure(
                    "missing_digest",
                    format!("asset {id} '{filename}' has no recorded SHA-256"),
                ));
                ("missing_digest", Value::Null)
            }
            Value::String(text) if text.trim().is_empty() => {
                missing_digests += 1;
                failures.push(failure(
                    "missing_digest",
                    format!("asset {id} '{filename}' has an empty SHA-256"),
                ));
                ("missing_digest", Value::Null)
            }
            Value::String(text) if !is_sha256(text.trim()) => {
                failures.push(failure(
                    "invalid_digest",
                    format!("asset {id} '{filename}' has a malformed SHA-256 '{text}'"),
                ));
                ("invalid_digest", digest.clone())
            }
            _ => ("ok", digest.clone()),
        };
        let duplicated = name_ids.get(&filename).is_some_and(|ids| ids.len() > 1);
        row["sha256"] = digest;
        row["digest_status"] = json!(status);
        row["status"] = json!(if duplicated {
            "duplicate_filename"
        } else {
            status
        });
    }
    let _ = parsed;
    Ok(ManifestReport {
        assets: asset_rows,
        failures,
        duplicates,
        missing_digests,
    })
}

async fn verify_tag_source(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    release: &Value,
) -> (Value, Vec<Value>) {
    let tag_name = release
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let target = release
        .get("target_commitish")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    match releases.tag_source_raw(&tag_name).await {
        Ok(source) => {
            let commit_sha = source
                .get("commit_sha")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let annotated = source
                .get("annotated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let object_sha = source
                .get("object_sha")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if target.is_empty() {
                return (
                    json!({
                        "status": "unverified",
                        "tag": tag_name,
                        "tag_commit_sha": commit_sha,
                        "annotated": annotated,
                        "object_sha": object_sha,
                        "detail": "release has no target_commitish to compare with the tag"
                    }),
                    vec![failure(
                        "target_missing",
                        format!("release '{tag_name}' has no target commit"),
                    )],
                );
            }
            if is_commit_sha(&target) {
                let matches = target.eq_ignore_ascii_case(&commit_sha);
                let status = if matches { "verified" } else { "mismatch" };
                let mut failures = Vec::new();
                if !matches {
                    failures.push(failure(
                        "tag_target_mismatch",
                        format!(
                            "tag '{tag_name}' points to {commit_sha} but the release target is {target}"
                        ),
                    ));
                }
                (
                    json!({
                        "status": status,
                        "tag": tag_name,
                        "tag_commit_sha": commit_sha,
                        "release_target": target,
                        "annotated": annotated,
                        "object_sha": object_sha,
                        "detail": if matches {
                            "tag resolves to the release's resolved target commit"
                        } else {
                            "tag commit differs from the release target commit"
                        }
                    }),
                    failures,
                )
            } else {
                (
                    json!({
                        "status": "unverified",
                        "tag": tag_name,
                        "tag_commit_sha": commit_sha,
                        "release_target": target,
                        "annotated": annotated,
                        "object_sha": object_sha,
                        "detail": "release target is not a pinned commit SHA; the tag commit cannot be compared without resolving the ref"
                    }),
                    Vec::new(),
                )
            }
        }
        Err(error) if error.is_not_found() => {
            // Distinguish a missing tag from an old server lacking the route.
            let tags = ctx.client.repos().list_tags(&repo.owner, &repo.name).await;
            match tags {
                Ok(tags) if tags.iter().any(|existing| existing == &tag_name) => (
                    json!({
                        "status": "unsupported",
                        "tag": tag_name,
                        "release_target": target,
                        "detail": format!(
                            "server does not provide GET /repos/{}/{}/git/tags/{{tag}} (upgrade IronForge); tag existence is known but its commit cannot be compared",
                            repo.owner, repo.name
                        )
                    }),
                    Vec::new(),
                ),
                Ok(_) => (
                    json!({
                        "status": "missing",
                        "tag": tag_name,
                        "release_target": target,
                        "detail": format!("tag '{tag_name}' does not exist in the repository")
                    }),
                    vec![failure(
                        "tag_missing",
                        format!("tag '{tag_name}' does not exist in the repository"),
                    )],
                ),
                Err(list_error) => (
                    json!({
                        "status": "error",
                        "tag": tag_name,
                        "release_target": target,
                        "detail": format!("could not inspect tags: {list_error}")
                    }),
                    vec![failure(
                        "tag_source_error",
                        format!("could not inspect tags: {list_error}"),
                    )],
                ),
            }
        }
        Err(error) => (
            json!({
                "status": "error",
                "tag": tag_name,
                "release_target": target,
                "detail": format!("could not inspect tag source: {error}")
            }),
            vec![failure(
                "tag_source_error",
                format!("could not inspect tag source: {error}"),
            )],
        ),
    }
}

pub(super) async fn run_verify(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: Option<&str>,
    options: &VerifyOptions,
) -> Result<(), AppError> {
    if options.trust_file.is_some() && !options.attestation {
        return Err(AppError::Usage(
            "--trust-file requires --attestation or --require-attestation".into(),
        ));
    }
    let release = resolve_release_raw(ctx, repo, tag).await?;
    let id = release_id(&release)?;
    let tag_name = release
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let assets_value = ctx
        .client
        .releases(&repo.owner, &repo.name)
        .assets_raw(id)
        .await?;
    let manifest = parse_manifest(&assets_value)?;
    let (tag_source, tag_failures) = verify_tag_source(ctx, repo, &release).await;
    let mut failures = manifest.failures.clone();
    failures.extend(tag_failures);

    let mut remote_rows = Vec::new();
    let mut remote_ok = true;
    if options.remote {
        let client = ctx.client.releases(&repo.owner, &repo.name);
        for item in assets_value.as_array().expect("validated manifest") {
            let mut row = json!({"id":item["id"],"filename":item["filename"]});
            let reason = if let Some(asset_id) = item["id"]
                .as_i64()
                .filter(|n| *n > 0 && item["release_id"] == id)
            {
                match client.verify_remote_raw(asset_id).await {
                    Ok(actual) => {
                        row["content_size"] = actual["content_size"].clone();
                        row["content_sha256"] = actual["content_sha256"].clone();
                        if actual["content_sha256"].is_null() || actual["content_size"].is_null() {
                            Some(
                                "server did not verify stored bytes; upgrade IronForge".to_string(),
                            )
                        } else if actual["id"] != asset_id
                            || actual["release_id"] != id
                            || actual["filename"] != item["filename"]
                            || actual["content_size"].as_u64().is_none()
                            || actual["content_size"] != item["size"]
                            || !actual["content_sha256"].as_str().is_some_and(|sha| {
                                is_sha256(sha)
                                    && sha.eq_ignore_ascii_case(
                                        item["sha256"].as_str().unwrap_or_default().trim(),
                                    )
                            })
                        {
                            Some("stored content does not match the release manifest".to_string())
                        } else {
                            None
                        }
                    }
                    Err(error) => Some(error.to_string()),
                }
            } else {
                Some("invalid asset or release id".to_string())
            };
            if let Some(message) = reason {
                remote_ok = false;
                row["status"] = json!("failed");
                row["message"] = json!(message);
                failures.push(failure(
                    "remote_content",
                    format!("asset {}: {message}", item["id"]),
                ));
            } else {
                row["status"] = json!("verified");
            }
            remote_rows.push(row);
        }
    }
    let remote_status = if !options.remote {
        "not_checked"
    } else if !remote_ok {
        "failed"
    } else if remote_rows.is_empty() {
        "no_assets"
    } else {
        "verified"
    };
    let proof = evaluate_proof(ctx, repo, &release, options).await?;
    failures.extend(proof.failures);
    let build_provenance =
        if let Some(mut verification) = options.build_verification(ctx, repo, &release).await? {
            for asset in assets_value.as_array().expect("validated manifest") {
                verification.check(asset, None, true).await;
            }
            verification.finish(options.require_provenance, &mut failures)
        } else {
            build_provenance_object()
        };
    let content_digest = content_digest_object(&manifest);
    let ok = failures.is_empty();
    let report = json!({
        "mode": "release",
        "integrity_scope": if options.remote { "manifest_tag_and_remote_content" } else { "manifest_and_tag" },
        "content_digest": content_digest,
        "remote_content": {"status": remote_status, "assets": remote_rows},
        "signature_validity": proof.signature_validity,
        "publisher_trust": proof.publisher_trust_top,
        "build_provenance": build_provenance,
        "publisher_proof": proof.proof,
        "tag": tag_name,
        "release_id": id,
        "release_target": release.get("target_commitish").cloned().unwrap_or(Value::Null),
        "status": if ok { "ok" } else { "failed" },
        "integrity": if ok { "verified" } else { "failed" },
        "manifest": {
            "status": if manifest.failures.is_empty() { "ok" } else { "failed" },
            "asset_count": manifest.assets.len(),
            "missing_digest_count": manifest.missing_digests,
            "duplicate_filenames": manifest.duplicates,
            "assets": manifest.assets,
        },
        "digest_source": digest_source_object(),
        "tag_source": tag_source,
        "attestation": proof.legacy_attestation,
        "failures": failures,
    });

    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&report), template),
            None => output::print_json(&report),
        }
    } else {
        print_verify_human(&report);
    }

    if ok {
        Ok(())
    } else {
        let count = report["failures"].as_array().map(Vec::len).unwrap_or(0);
        Err(AppError::Other(format!(
            "release verification failed for {tag_name}: {count} failure(s)"
        )))
    }
}

fn print_verify_human(report: &Value) {
    let tag = report["tag"].as_str().unwrap_or("");
    let id = report["release_id"].as_i64().unwrap_or(0);
    let status = report["status"].as_str().unwrap_or("");
    output::line!("Release {tag} (id {id}): {status}");
    let manifest = &report["manifest"];
    output::line!(
        "Manifest: {} ({} assets, {} missing digests, {} duplicate names)",
        manifest["status"].as_str().unwrap_or(""),
        manifest["asset_count"].as_u64().unwrap_or(0),
        manifest["missing_digest_count"].as_u64().unwrap_or(0),
        manifest["duplicate_filenames"]
            .as_array()
            .map(Vec::len)
            .unwrap_or(0)
    );
    output::line!(
        "Remote content: {}",
        report["remote_content"]["status"]
            .as_str()
            .unwrap_or("not_checked")
    );
    let tag_source = &report["tag_source"];
    output::line!(
        "Tag source: {} — {}",
        tag_source["status"].as_str().unwrap_or(""),
        tag_source["detail"].as_str().unwrap_or("")
    );
    output::line!(
        "Digest source: {} ({})",
        report["digest_source"]["source"].as_str().unwrap_or(""),
        report["digest_source"]["trust"].as_str().unwrap_or("")
    );
    output::line!(
        "Attestation: {} — {}",
        report["attestation"]["status"].as_str().unwrap_or(""),
        report["attestation"]["detail"].as_str().unwrap_or("")
    );
    output::line!(
        "Signature validity: {}",
        report["signature_validity"].as_str().unwrap_or("")
    );
    output::line!(
        "Publisher trust: {}",
        report["publisher_trust"].as_str().unwrap_or("")
    );
    output::line!(
        "Build provenance: {} — {}",
        report["build_provenance"]["status"].as_str().unwrap_or(""),
        report["build_provenance"]["detail"].as_str().unwrap_or("")
    );
    output::line!(
        "Publisher proof: {} — {}",
        report["publisher_proof"]["status"].as_str().unwrap_or(""),
        report["publisher_proof"]["detail"].as_str().unwrap_or("")
    );
    if let Some(assets) = report["manifest"]["assets"].as_array() {
        if !assets.is_empty() {
            let rows: Vec<Vec<String>> = assets
                .iter()
                .map(|asset| {
                    vec![
                        asset["id"].as_i64().unwrap_or(0).to_string(),
                        asset["filename"].as_str().unwrap_or("").to_string(),
                        asset["digest_status"].as_str().unwrap_or("").to_string(),
                        asset["status"].as_str().unwrap_or("").to_string(),
                    ]
                })
                .collect();
            output::print_table(&["ID", "ASSET", "DIGEST", "STATUS"], &rows);
        }
    }
    if let Some(failures) = report["failures"].as_array() {
        for item in failures {
            output::line!(
                "Failure: {} — {}",
                item["kind"].as_str().unwrap_or(""),
                item["message"].as_str().unwrap_or("")
            );
        }
    }
}

fn sha256_file_streaming(path: &Path) -> std::io::Result<(String, u64)> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    Ok((format!("{:x}", hasher.finalize()), total))
}

pub(super) async fn run_verify_asset(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag_opt: Option<&str>,
    args: &[String],
    selected_id: Option<i64>,
    options: &VerifyOptions,
) -> Result<(), AppError> {
    if options.trust_file.is_some() && !options.attestation {
        return Err(AppError::Usage(
            "--trust-file requires --attestation or --require-attestation".into(),
        ));
    }

    // Without --tag, a positional first argument is a tag only when it is not
    // an existing path and there is at least one file after it.
    let (tag, files): (Option<String>, Vec<String>) = match tag_opt {
        Some(tag) => (Some(tag.to_string()), args.to_vec()),
        None if args.len() > 1 && !Path::new(&args[0]).exists() => {
            (Some(args[0].clone()), args[1..].to_vec())
        }
        None => (None, args.to_vec()),
    };
    if selected_id.is_some() && files.len() != 1 {
        return Err(AppError::Usage(
            "--asset-id requires exactly one local file".into(),
        ));
    }
    if files.is_empty() {
        return Err(AppError::Usage(
            "release verify-asset needs at least one FILE".into(),
        ));
    }
    let release = resolve_release_raw(ctx, repo, tag.as_deref()).await?;
    let id = release_id(&release)?;
    let tag_name = release
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let assets_value = ctx
        .client
        .releases(&repo.owner, &repo.name)
        .assets_raw(id)
        .await?;
    let items = assets_value
        .as_array()
        .ok_or_else(|| AppError::Other("release assets response is not an array".into()))?;
    let selected = if let Some(asset_id) = selected_id {
        Some(
            items
                .iter()
                .find(|item| item["id"] == asset_id && item["release_id"] == id)
                .ok_or_else(|| {
                    AppError::NotFound(format!("asset {asset_id} not found in release {tag_name}"))
                })?,
        )
    } else {
        None
    };
    let mut by_name: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for item in items {
        if let Some(name) = item.get("filename").and_then(Value::as_str) {
            by_name.entry(name.to_string()).or_default().push(item);
        }
    }

    let mut file_reports = Vec::new();
    let mut failures = Vec::new();
    let mut verified = 0usize;
    let mut failed = 0usize;
    let mut build_verification = options.build_verification(ctx, repo, &release).await?;
    for raw_path in &files {
        let path = Path::new(raw_path);
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(raw_path.as_str())
            .to_string();
        let mut entry = json!({
            "path": raw_path,
            "filename": filename,
            "status": "error",
            "integrity": "failed",
            "asset_id": Value::Null,
            "expected_sha256": Value::Null,
            "actual_sha256": Value::Null,
            "size_expected": Value::Null,
            "size_actual": Value::Null,
            "digest_source": "release_asset_record",
            "message": Value::Null,
        });
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => {
                let message = format!("{raw_path} is not a regular file");
                entry["status"] = json!("not_regular_file");
                entry["message"] = json!(message);
                failures.push(failure_with_path("not_regular_file", raw_path, &message));
                failed += 1;
                file_reports.push(entry);
                continue;
            }
            Err(error) => {
                let kind = if error.kind() == std::io::ErrorKind::NotFound {
                    "file_not_found"
                } else {
                    "io_error"
                };
                let message = format!("cannot read {raw_path}: {error}");
                entry["status"] = json!(kind);
                entry["message"] = json!(message);
                failures.push(failure_with_path(kind, raw_path, &message));
                failed += 1;
                file_reports.push(entry);
                continue;
            }
        };
        entry["size_actual"] = json!(metadata.len());
        let matches = if let Some(ref single) = selected {
            entry["filename"] = single["filename"].clone();
            std::slice::from_ref(single)
        } else {
            by_name.get(&filename).map(Vec::as_slice).unwrap_or(&[])
        };
        let asset = match matches {
            [] => {
                let message = format!("no asset named '{filename}' exists in release '{tag_name}'");
                entry["status"] = json!("asset_not_found");
                entry["message"] = json!(message);
                failures.push(failure_with_path("asset_not_found", raw_path, &message));
                failed += 1;
                file_reports.push(entry);
                continue;
            }
            [asset] => *asset,
            many => {
                let ids: Vec<String> = many
                    .iter()
                    .filter_map(|asset| asset.get("id").and_then(Value::as_i64))
                    .map(|id| id.to_string())
                    .collect();
                let message = format!(
                    "release '{tag_name}' has {} assets named '{filename}' (ids {}); refusing an ambiguous verification",
                    many.len(),
                    ids.join(", ")
                );
                entry["status"] = json!("duplicate_asset");
                entry["message"] = json!(message);
                failures.push(failure_with_path("duplicate_asset", raw_path, &message));
                failed += 1;
                file_reports.push(entry);
                continue;
            }
        };
        let asset_id = asset.get("id").and_then(Value::as_i64);
        entry["asset_id"] = json!(asset_id);
        entry["size_expected"] = asset.get("size").cloned().unwrap_or(Value::Null);
        let provenanced_hash = if let Some(verification) = &mut build_verification {
            let hash = sha256_file_streaming(path);
            let content = hash
                .as_ref()
                .ok()
                .map(|(digest, len)| (digest.as_str(), *len));
            verification.check(asset, content, false).await;
            Some(hash)
        } else {
            None
        };
        let digest_value = asset.get("sha256").cloned().unwrap_or(Value::Null);
        let expected = match &digest_value {
            Value::Null => Err(("missing_digest", "asset has no recorded SHA-256")),
            Value::String(text) if text.trim().is_empty() => {
                Err(("missing_digest", "asset has an empty SHA-256"))
            }
            Value::String(text) if !is_sha256(text.trim()) => {
                Err(("invalid_digest", "asset has a malformed SHA-256"))
            }
            Value::String(text) => Ok(text.trim().to_ascii_lowercase()),
            _ => Err(("invalid_digest", "asset SHA-256 is not a string")),
        };
        let expected = match expected {
            Ok(expected) => expected,
            Err((kind, detail)) => {
                let message = format!("asset '{filename}': {detail}");
                entry["status"] = json!(kind);
                entry["sha256"] = digest_value;
                entry["message"] = json!(message);
                failures.push(failure_with_path(kind, raw_path, &message));
                failed += 1;
                file_reports.push(entry);
                continue;
            }
        };
        entry["expected_sha256"] = json!(expected);
        match provenanced_hash.unwrap_or_else(|| sha256_file_streaming(path)) {
            Ok((actual, _len)) => {
                entry["actual_sha256"] = json!(actual);
                if actual.eq_ignore_ascii_case(&expected) {
                    entry["status"] = json!("verified");
                    entry["integrity"] = json!("verified");
                    verified += 1;
                } else {
                    let message = format!(
                        "SHA-256 mismatch for {raw_path}: expected {expected}, got {actual}"
                    );
                    entry["status"] = json!("digest_mismatch");
                    entry["message"] = json!(message);
                    failures.push(failure_with_path("digest_mismatch", raw_path, &message));
                    failed += 1;
                }
            }
            Err(error) => {
                let message = format!("could not hash {raw_path}: {error}");
                entry["status"] = json!("io_error");
                entry["message"] = json!(message);
                failures.push(failure_with_path("io_error", raw_path, &message));
                failed += 1;
            }
        }
        file_reports.push(entry);
    }

    let content_ok = failures.is_empty();
    let proof = evaluate_proof(ctx, repo, &release, options).await?;
    failures.extend(proof.failures);
    let build_provenance = if let Some(mut verification) = build_verification {
        for file in &file_reports {
            if file["asset_id"].is_null() {
                verification.unverified_file(&file["path"]);
            }
        }
        verification.finish(options.require_provenance, &mut failures)
    } else {
        build_provenance_object()
    };
    let content_digest = json!({
        "status": if content_ok { "verified" } else { "failed" },
        "detail": "local file SHA-256 values are compared with the release asset records returned by the same server.",
    });
    let ok = failures.is_empty();
    let report = json!({
        "mode": "asset",
        "tag": tag_name,
        "release_id": id,
        "release_target": release.get("target_commitish").cloned().unwrap_or(Value::Null),
        "status": if ok { "ok" } else { "failed" },
        "integrity": if content_ok { "verified" } else { "failed" },
        "content_digest": content_digest,
        "signature_validity": proof.signature_validity,
        "publisher_trust": proof.publisher_trust_top,
        "build_provenance": build_provenance,
        "publisher_proof": proof.proof,
        "digest_source": digest_source_object(),
        "attestation": proof.legacy_attestation,
        "verified": verified,
        "failed": failed,
        "files": file_reports,
        "failures": failures,
    });

    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&report), template),
            None => output::print_json(&report),
        }
    } else {
        print_verify_asset_human(&report);
    }

    if ok {
        Ok(())
    } else if failed == 0
        && options.require_provenance
        && report["build_provenance"]["verified"] == false
    {
        Err(AppError::Other(format!(
            "build provenance verification failed for release {tag_name}"
        )))
    } else {
        Err(AppError::Other(format!(
            "asset verification failed for release {tag_name}: {failed} of {} file(s) failed",
            files.len()
        )))
    }
}

fn failure_with_path(kind: &str, path: &str, message: &str) -> Value {
    json!({ "kind": kind, "path": path, "message": message })
}

fn print_verify_asset_human(report: &Value) {
    let tag = report["tag"].as_str().unwrap_or("");
    output::line!(
        "Release {tag}: {} file(s) verified, {} failed",
        report["verified"].as_u64().unwrap_or(0),
        report["failed"].as_u64().unwrap_or(0)
    );
    if let Some(files) = report["files"].as_array() {
        let rows: Vec<Vec<String>> = files
            .iter()
            .map(|item| {
                vec![
                    item["path"].as_str().unwrap_or("").to_string(),
                    item["status"].as_str().unwrap_or("").to_string(),
                    item["expected_sha256"]
                        .as_str()
                        .map(|sha| sha.to_string())
                        .unwrap_or_else(|| "—".into()),
                    item["actual_sha256"]
                        .as_str()
                        .map(|sha| sha.to_string())
                        .unwrap_or_else(|| "—".into()),
                ]
            })
            .collect();
        output::print_table(
            &["FILE", "STATUS", "EXPECTED SHA-256", "ACTUAL SHA-256"],
            &rows,
        );
    }
    output::line!(
        "Digest source: {} ({})",
        report["digest_source"]["source"].as_str().unwrap_or(""),
        report["digest_source"]["trust"].as_str().unwrap_or("")
    );
    output::line!(
        "Attestation: {} — {}",
        report["attestation"]["status"].as_str().unwrap_or(""),
        report["attestation"]["detail"].as_str().unwrap_or("")
    );
    output::line!(
        "Signature validity: {}",
        report["signature_validity"].as_str().unwrap_or("")
    );
    output::line!(
        "Publisher trust: {}",
        report["publisher_trust"].as_str().unwrap_or("")
    );
    output::line!(
        "Build provenance: {} — {}",
        report["build_provenance"]["status"].as_str().unwrap_or(""),
        report["build_provenance"]["detail"].as_str().unwrap_or("")
    );
    output::line!(
        "Publisher proof: {} — {}",
        report["publisher_proof"]["status"].as_str().unwrap_or(""),
        report["publisher_proof"]["detail"].as_str().unwrap_or("")
    );
    if let Some(failures) = report["failures"].as_array() {
        for item in failures {
            output::line!(
                "Failure: {} — {}",
                item["kind"].as_str().unwrap_or(""),
                item["message"].as_str().unwrap_or("")
            );
        }
    }
}
