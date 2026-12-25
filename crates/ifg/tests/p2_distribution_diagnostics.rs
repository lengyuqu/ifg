//! Structured diagnostics for the two distribution previews:
//! `extension upgrade --all --dry-run --json` and
//! `skill update --all --dry-run --json`.
//!
//! Both previews must report current version, resolved target, source,
//! skip/failure reason, and keep source verification separate from the
//! (unavailable) publisher-signature statement, without changing installed
//! files or downloading archives.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

const REPO: &str = "alice/ifg-hello";

fn ifg(cfg: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(cwd)
        .env("IRONFORGE_CONFIG_DIR", cfg)
        .env("HOME", cwd)
        .env_remove("IRONFORGE_URL")
        .env_remove("IRONFORGE_PAT")
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .timeout(Duration::from_secs(30));
    cmd
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn target_triple() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "aarch64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "x86_64-pc-windows-msvc"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    {
        "unsupported-target"
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

fn release_json(id: i64, tag: &str) -> Value {
    json!({
        "id": id,
        "repo_id": 1,
        "tag_name": tag,
        "target_commitish": "main",
        "title": tag,
        "body": null,
        "is_draft": false,
        "is_prerelease": false,
        "author_id": 1,
        "created_at": "2026-12-01T00:00:00Z",
        "updated_at": "2026-12-01T00:00:00Z",
    })
}

fn asset_json(id: i64, release_id: i64, filename: &str, sha256: Option<&str>) -> Value {
    json!({
        "id": id,
        "release_id": release_id,
        "filename": filename,
        "size": 32,
        "content_type": "application/octet-stream",
        "download_count": 0,
        "sha256": sha256,
        "created_at": "2026-12-01T00:00:00Z",
    })
}

fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                walk(root, &path, out);
            } else {
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

async fn mount_catalog(
    server: &MockServer,
    releases: Vec<(i64, &str, i64, String, Vec<u8>)>,
    downloads_expected: u64,
) {
    let listed: Vec<Value> = releases
        .iter()
        .rev()
        .map(|(id, tag, _, _, _)| release_json(*id, tag))
        .collect();
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/repos/{REPO}/releases")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": listed,
            "pagination": {"page": 1, "per_page": 100, "total": listed.len(),
                           "total_pages": 1, "has_next": false, "has_prev": false},
        })))
        .mount(server)
        .await;
    for (id, tag, asset_id, filename, body) in &releases {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/repos/{REPO}/releases/tags/{tag}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(release_json(*id, tag)))
            .mount(server)
            .await;
        let sha = sha256_hex(body);
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/repos/{REPO}/releases/{id}/assets")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([asset_json(
                *asset_id,
                *id,
                filename,
                Some(&sha)
            ),])))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!(
                "/api/v1/repos/{REPO}/releases/assets/{asset_id}/download"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body.clone()))
            .expect(downloads_expected)
            .mount(server)
            .await;
    }
}

#[tokio::test]
async fn extension_upgrade_preview_reports_targets_skips_and_leaves_install_untouched() {
    let install_server = MockServer::start().await;
    let preview_server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let asset = format!("ifg-hello-{}", target_triple());
    let v1 = b"#!/bin/sh\nprintf 'v1\\n'\n".to_vec();
    mount_catalog(
        &install_server,
        vec![(1, "v1.0.0", 11, asset.clone(), v1.clone())],
        1,
    )
    .await;
    ifg(&cfg, tmp.path())
        .env("IRONFORGE_URL", install_server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args(["extension", "install", REPO])
        .assert()
        .success();
    // A local extension has no release source and must be reported as skipped.
    ifg(&cfg, tmp.path())
        .args(["extension", "create", "localone"])
        .assert()
        .success();
    ifg(&cfg, tmp.path())
        .args(["extension", "install", "./ifg-localone"])
        .assert()
        .success();

    let v2 = b"#!/bin/sh\nprintf 'v2\\n'\n".to_vec();
    load_preview_catalog(&preview_server, &asset, &v2).await;
    let before = snapshot(&cfg.join("extensions"));
    let out = ifg(&cfg, tmp.path())
        .env("IRONFORGE_URL", preview_server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args(["extension", "upgrade", "--all", "--dry-run", "--json"])
        .assert()
        .success();
    let rows = serde_json::from_slice::<Value>(&out.get_output().stdout).expect("JSON array");
    let rows = rows.as_array().expect("top-level array preserved");
    assert_eq!(rows.len(), 2, "{rows:?}");
    let hello = rows.iter().find(|row| row["name"] == "hello").unwrap();
    assert_eq!(hello["action"], "would_upgrade");
    assert_eq!(hello["ok"], true);
    assert_eq!(hello["dry_run"], true);
    assert_eq!(hello["from_version"], "1.0.0");
    assert_eq!(hello["to_version"], "2.0.0");
    assert_eq!(hello["source"], "remote");
    assert_eq!(hello["origin"], REPO);
    assert_eq!(hello["installed_tag"], "v1.0.0");
    assert_eq!(hello["target"]["tag"], "v2.0.0");
    assert_eq!(hello["target"]["version"], "2.0.0");
    assert_eq!(hello["target"]["asset"], asset);
    assert_eq!(hello["target"]["asset_sha256"], sha256_hex(&v2));
    assert_eq!(
        hello["verification"]["source"]["status"],
        "digest_recorded_not_verified"
    );
    assert!(hello["verification"]["source"]["verified"].is_null());
    assert_eq!(hello["verification"]["signature"]["status"], "unavailable");
    assert_eq!(hello["verification"]["signature"]["provided"], false);
    assert!(hello["verification"]["signature"]["detail"]
        .as_str()
        .unwrap()
        .contains("--require-attestation"));
    assert!(hello["verification"]["signature"]["detail"]
        .as_str()
        .unwrap()
        .contains("publisher-signature"));
    assert!(hello["reason"].is_null() || hello["reason"].is_string());

    let local = rows.iter().find(|row| row["name"] == "localone").unwrap();
    assert_eq!(local["action"], "skipped");
    assert_eq!(local["ok"], true);
    assert_eq!(local["source"], "local");
    assert!(local["reason"].as_str().unwrap().contains("local path"));

    // The preview changed nothing: no downloads, no files rewritten, no
    // staging/backup directories left behind.
    assert_eq!(snapshot(&cfg.join("extensions")), before);
    let requests = preview_server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .all(|request| !request.url.path().contains("/download")),
        "preview must not download release assets"
    );
}

async fn load_preview_catalog(server: &MockServer, asset: &str, v2: &[u8]) {
    // Newest first: v2.0.0 will be selected as the upgrade target.
    mount_catalog(
        server,
        vec![
            (1, "v1.0.0", 11, asset.to_string(), b"old".to_vec()),
            (2, "v2.0.0", 21, asset.to_string(), v2.to_vec()),
        ],
        0,
    )
    .await;
}

#[tokio::test]
async fn extension_upgrade_preview_reports_missing_digest_as_failed_row() {
    let install_server = MockServer::start().await;
    let preview_server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let asset = format!("ifg-hello-{}", target_triple());
    mount_catalog(
        &install_server,
        vec![(1, "v1.0.0", 11, asset.clone(), b"v1".to_vec())],
        1,
    )
    .await;
    ifg(&cfg, tmp.path())
        .env("IRONFORGE_URL", install_server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args(["extension", "install", REPO])
        .assert()
        .success();
    // Newest release matches this platform but records no SHA-256.
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/repos/{REPO}/releases")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [release_json(2, "v2.0.0")],
            "pagination": {"page": 1, "per_page": 100, "total": 1,
                           "total_pages": 1, "has_next": false, "has_prev": false},
        })))
        .mount(&preview_server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/repos/{REPO}/releases/2/assets")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([asset_json(21, 2, &asset, None)])),
        )
        .mount(&preview_server)
        .await;
    let before = snapshot(&cfg.join("extensions"));
    let out = ifg(&cfg, tmp.path())
        .env("IRONFORGE_URL", preview_server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args(["extension", "upgrade", "hello", "--dry-run", "--json"])
        .assert()
        .code(1);
    let rows = serde_json::from_slice::<Value>(&out.get_output().stdout).expect("JSON array");
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["action"], "failed");
    assert_eq!(rows[0]["ok"], false);
    assert_eq!(rows[0]["from_version"], "1.0.0");
    assert!(rows[0]["to_version"].is_null());
    assert!(rows[0]["reason"].as_str().unwrap().contains("SHA-256"));
    assert!(rows[0]["error"].is_object());
    assert_eq!(
        rows[0]["verification"]["signature"]["status"],
        "unavailable"
    );
    assert_eq!(snapshot(&cfg.join("extensions")), before);
}

fn skill_registry_record(version: &str, content: &str) -> Value {
    let content_digest = format!("sha256:{}", "a".repeat(64));
    let archive_digest = format!("sha256:{}", "b".repeat(64));
    json!({
        "schema": 1,
        "skills": {
            "pdf-tools": {
                "owner": "alice",
                "repo": "skills",
                "skill": "pdf-tools",
                "version": version,
                "content_digest": content_digest,
                "archive_digest": archive_digest,
                "commit": "1".repeat(40),
                "git_ref": "main",
                "source_path": "skills/pdf",
                "installed_at": 1,
                "not_a_field": content.chars().count(),
            }
        }
    })
}

#[tokio::test]
async fn skill_update_preview_reports_target_and_verification_without_writes() {
    let server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("skills-root");
    std::fs::create_dir_all(root.join("pdf-tools")).unwrap();
    let skill_md = "---\nname: pdf-tools\nmetadata:\n  version: \"1.0.0\"\n---\n# PDF\n";
    std::fs::write(root.join("pdf-tools/SKILL.md"), skill_md).unwrap();
    let mut record = skill_registry_record("1.0.0", skill_md);
    // Keep only the fields the registry file knows; it ignores unknown keys.
    record["skills"]["pdf-tools"]
        .as_object_mut()
        .unwrap()
        .remove("not_a_field");
    std::fs::write(
        root.join(".ifg-skills.json"),
        serde_json::to_string_pretty(&record).unwrap(),
    )
    .unwrap();

    let commit = "2".repeat(40);
    let new_content = format!("sha256:{}", "c".repeat(64));
    let new_archive = format!("sha256:{}", "d".repeat(64));
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/skills/skills/pdf-tools/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "pdf-tools",
            "version": "1.1.0",
            "content_digest": new_content,
            "archive_digest": new_archive,
            "commit": commit,
            "yanked": false,
        })))
        .expect(1)
        .mount(&server)
        .await;
    // A preview must not fetch the manifest or archive.
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/skills/skills/pdf-tools/versions/1.1.0",
        ))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/skills/skills/pdf-tools/versions/1.1.0/archive",
        ))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;

    let before = snapshot(&root);
    let out = ifg(&tmp.path().join("cfg"), tmp.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args([
            "skill",
            "update",
            "--all",
            "--dry-run",
            "--dir",
            root.to_str().unwrap(),
            "--json",
        ])
        .assert()
        .success();
    let rows = serde_json::from_slice::<Value>(&out.get_output().stdout).expect("JSON array");
    let rows = rows.as_array().expect("top-level array preserved");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    // Existing keys keep their place and meaning.
    assert_eq!(row["name"], "pdf-tools");
    assert_eq!(row["ok"], true);
    assert_eq!(row["action"], "updated");
    assert_eq!(row["dry_run"], true);
    assert_eq!(row["from_version"], "1.0.0");
    assert_eq!(row["to_version"], "1.1.0");
    assert_eq!(row["owner"], "alice");
    assert_eq!(row["repo"], "skills");
    // Compatibility additions: resolved target and separated verification.
    assert_eq!(row["target"]["version"], "1.1.0");
    assert_eq!(row["target"]["commit"], commit);
    assert_eq!(row["target"]["content_digest"], new_content);
    assert_eq!(row["target"]["archive_digest"], new_archive);
    assert_eq!(
        row["verification"]["source"]["status"],
        "resolved_not_verified"
    );
    assert!(row["verification"]["source"]["verified"].is_null());
    assert!(row["verification"]["source"]["detail"]
        .as_str()
        .unwrap()
        .contains("without downloading"));
    assert_eq!(row["verification"]["signature"]["status"], "unavailable");
    assert_eq!(row["verification"]["signature"]["provided"], false);
    assert!(row["verification"]["signature"]["detail"]
        .as_str()
        .unwrap()
        .contains("integrity only"));
    assert_eq!(snapshot(&root), before);
}

#[tokio::test]
async fn skill_update_preview_reports_current_and_failure_reasons() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("skills-root");
    std::fs::create_dir_all(root.join("pdf-tools")).unwrap();
    let skill_md = "---\nname: pdf-tools\nmetadata:\n  version: \"1.0.0\"\n---\n";
    std::fs::write(root.join("pdf-tools/SKILL.md"), skill_md).unwrap();
    let record = skill_registry_record("1.0.0", skill_md);
    std::fs::write(
        root.join(".ifg-skills.json"),
        serde_json::to_string_pretty(&record).unwrap(),
    )
    .unwrap();
    let before = snapshot(&root);

    // Same version and digests: current with an explicit reason.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/skills/skills/pdf-tools/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "pdf-tools",
            "version": "1.0.0",
            "content_digest": format!("sha256:{}", "a".repeat(64)),
            "archive_digest": format!("sha256:{}", "b".repeat(64)),
            "commit": "1".repeat(40),
            "yanked": false,
        })))
        .mount(&server)
        .await;
    let out = ifg(&tmp.path().join("cfg"), tmp.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args([
            "skill",
            "update",
            "--all",
            "--dry-run",
            "--dir",
            root.to_str().unwrap(),
            "--json",
        ])
        .assert()
        .success();
    let rows = serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap();
    assert_eq!(rows[0]["action"], "current");
    assert!(rows[0]["reason"]
        .as_str()
        .unwrap()
        .contains("already at the resolved version"));
    assert_eq!(
        rows[0]["verification"]["source"]["status"],
        "resolved_not_verified"
    );

    // Failure: resolve returns a structured 404; row keeps error and reason.
    let failing = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/skills/skills/pdf-tools/resolve"))
        .respond_with(ResponseTemplate::new(500).set_body_json(
            json!({"error": {"code": "INTERNAL", "message": "storage unavailable"}}),
        ))
        .mount(&failing)
        .await;
    let out = ifg(&tmp.path().join("cfg"), tmp.path())
        .env("IRONFORGE_URL", failing.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args([
            "skill",
            "update",
            "--all",
            "--dry-run",
            "--dir",
            root.to_str().unwrap(),
            "--json",
        ])
        .assert()
        .code(1);
    let rows = serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap();
    assert_eq!(rows[0]["action"], "failed");
    assert_eq!(rows[0]["ok"], false);
    assert_eq!(rows[0]["from_version"], "1.0.0");
    assert!(rows[0]["to_version"].is_null());
    assert!(rows[0]["reason"]
        .as_str()
        .unwrap()
        .contains("storage unavailable"));
    assert!(rows[0]["error"].is_object());
    assert!(stderr_of(out.get_output()).contains("could not be updated"));
    assert_eq!(snapshot(&root), before);
}
