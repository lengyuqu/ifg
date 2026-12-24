//! P2 B group real E2E: explicit latest selection/fallback/concurrency,
//! manifest export, external OpenSSL Ed25519 signing, trusted strict verify,
//! unknown key, cross-repo rejection, overwrite invalidation and identity
//! continuity across rename and transfer.
//!
//! Run with a disposable IronForge and a built ifg binary:
//!   IFG_E2E_URL=http://127.0.0.1:PORT CARGO_BIN_EXE_ifg=<worktree>/target/debug/ifg \
//!   cargo test --locked -p ifg-e2e --test p2_release_trust -- --ignored --nocapture

use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use assert_cmd::Command as IfgCommand;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

fn e2e_url() -> String {
    std::env::var("IFG_E2E_URL").unwrap_or_else(|_| "http://localhost:8080".into())
}

fn run_id() -> String {
    format!(
        "rt-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    )
}

fn anonymous() -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p2-release-trust-e2e")
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

fn pat_client(pat: &str) -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p2-release-trust-e2e")
        .token(Secret::new(pat))
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

struct Harness {
    _home: TempDir,
    home_path: PathBuf,
    user: String,
    pat: String,
}

impl Harness {
    fn ifg_with_pat(&self, pat: &str) -> IfgCommand {
        let mut ifg = IfgCommand::new(bin_path());
        ifg.env("XDG_CONFIG_HOME", &self.home_path)
            .env("IRONFORGE_URL", e2e_url())
            .env("IRONFORGE_PAT", pat)
            .env_remove("IFG_NO_INPUT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .args(["--no-input", "--no-color"])
            .timeout(Duration::from_secs(90));
        ifg
    }

    fn ifg(&self) -> IfgCommand {
        self.ifg_with_pat(&self.pat)
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let output = self.ifg().args(args).assert().success();
        String::from_utf8(output.get_output().stdout.clone()).expect("utf-8 stdout")
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run_ok(args))
            .unwrap_or_else(|error| panic!("JSON stdout expected for {args:?}: {error}"))
    }

    fn json_fail(&self, args: &[&str]) -> Value {
        let output = self.ifg().args(args).assert().failure();
        let stdout = output.get_output().stdout.clone();
        serde_json::from_slice(&stdout).unwrap_or_else(|error| {
            panic!(
                "failure report JSON expected for {args:?}: {error}; stderr={}",
                String::from_utf8_lossy(&output.get_output().stderr)
            )
        })
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = StdCommand::new("git")
            .args(args)
            .current_dir(dir)
            .envs([
                ("GIT_AUTHOR_NAME", "ifg-e2e"),
                ("GIT_AUTHOR_EMAIL", "ifg-e2e@ifg.invalid"),
                ("GIT_COMMITTER_NAME", "ifg-e2e"),
                ("GIT_COMMITTER_EMAIL", "ifg-e2e@ifg.invalid"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_CONFIG_COUNT", "1"),
            ])
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", e2e_url().trim_end_matches('/')),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.pat),
            )
            .output()
            .expect("git is installed");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }
}

fn bin_path() -> String {
    std::env::var("CARGO_BIN_EXE_ifg")
        .unwrap_or_else(|_| assert_cmd::cargo::cargo_bin("ifg").to_string_lossy().into())
}

async fn bootstrap() -> (String, String) {
    let client = anonymous();
    for _ in 0..30 {
        if client.health().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    if let Ok(pat) = std::env::var("IFG_E2E_PAT") {
        if !pat.is_empty() {
            let me = pat_client(&pat)
                .users()
                .me()
                .await
                .expect("IFG_E2E_PAT login");
            return (me.username, pat);
        }
    }
    let id = run_id();
    let username = format!("{id}-user");
    let password = "Zq7!Pass-release-trust-e2e";
    let registered: Value = serde_json::from_slice(
        &client
            .raw(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username": username,
                    "email": format!("{username}@ifg.invalid"),
                    "password": password
                })),
            )
            .await
            .expect("register"),
    )
    .unwrap();
    let jwt = registered["token"]
        .as_str()
        .expect("register token")
        .to_string();
    let created: Value = serde_json::from_slice(
        &pat_client(&jwt)
            .raw(
                Method::POST,
                "users/tokens",
                Some(&json!({"name": format!("{id}-pat"), "scopes": "repo,user"})),
            )
            .await
            .expect("create PAT"),
    )
    .unwrap();
    let pat = created["token"].as_str().expect("PAT").to_string();
    (username, pat)
}

async fn harness() -> Harness {
    let (user, pat) = bootstrap().await;
    let home = TempDir::new().unwrap();
    Harness {
        home_path: home.path().to_path_buf(),
        _home: home,
        user,
        pat,
    }
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

fn openssl(args: &[&str]) {
    let output = StdCommand::new("openssl")
        .args(args)
        .output()
        .expect("openssl");
    assert!(
        output.status.success(),
        "openssl {args:?} failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Generate an Ed25519 key with OpenSSL and return the raw public key as base64.
fn generate_key(dir: &Path, name: &str) -> (PathBuf, String) {
    let private = dir.join(format!("{name}.pem"));
    openssl(&[
        "genpkey",
        "-algorithm",
        "ED25519",
        "-out",
        private.to_str().unwrap(),
    ]);
    let output = StdCommand::new("sh")
        .arg("-c")
        .arg(format!(
            "openssl pkey -in '{}' -pubout -outform DER | tail -c 32 | base64",
            private.display()
        ))
        .output()
        .expect("sh");
    assert!(output.status.success(), "derive public key");
    let public = String::from_utf8(output.stdout).unwrap().trim().to_string();
    assert_eq!(public.len(), 44, "raw 32-byte Ed25519 public key in base64");
    (private, public)
}

fn sign_file(private: &Path, tbs: &Path, out: &Path) {
    openssl(&[
        "pkeyutl",
        "-sign",
        "-rawin",
        "-inkey",
        private.to_str().unwrap(),
        "-in",
        tbs.to_str().unwrap(),
        "-out",
        out.to_str().unwrap(),
    ]);
}

fn trust_file(path: &Path, name: &str, public_key: &str) {
    write_file(
        path,
        format!("version = 1\n[[publisher]]\nname = \"{name}\"\npublic_key = \"{public_key}\"\n")
            .as_bytes(),
    );
}

fn assert_close(left: &[u8], right: &[u8], what: &str) {
    assert_eq!(left, right, "{what}");
}

#[tokio::test]
#[ignore = "needs a disposable IronForge (see docs/p2-release-trust.md)"]
async fn explicit_latest_manifest_signature_verify_and_identity_continuity() {
    let h = harness().await;
    let id = run_id();
    let repo_name = format!("{id}-repo");
    let repo = format!("{}/{}", h.user, repo_name);
    h.run_ok(&["repo", "create", &repo_name, "--init"]);

    let work = TempDir::new().unwrap();
    let remote = format!("{}/git/{repo}.git", e2e_url().trim_end_matches('/'));
    h.git(work.path(), &["clone", &remote, "clone"]);
    let clone = work.path().join("clone");
    write_file(&clone.join("README.md"), b"trust fixture\n");
    h.git(&clone, &["add", "-A"]);
    h.git(&clone, &["commit", "-m", "first"]);
    let sha1 = h.git(&clone, &["rev-parse", "HEAD"]);
    h.git(&clone, &["tag", "-a", "v1.0.0", "-m", "v1 notes"]);
    write_file(&clone.join("next.txt"), b"second\n");
    h.git(&clone, &["add", "-A"]);
    h.git(&clone, &["commit", "-m", "second"]);
    let sha2 = h.git(&clone, &["rev-parse", "HEAD"]);
    h.git(&clone, &["tag", "-a", "v2.0.0", "-m", "v2 notes"]);
    h.git(&clone, &["push", "origin", "main"]);
    h.git(
        &clone,
        &["push", "origin", "refs/tags/v1.0.0", "refs/tags/v2.0.0"],
    );

    let assets = TempDir::new().unwrap();
    let v1_bytes = b"version one artifact bytes\n";
    let v2_bytes = b"version two artifact bytes\n";
    let v1_asset = assets.path().join("v1").join("bundle.bin");
    let v2_asset = assets.path().join("v2").join("bundle.bin");
    write_file(&v1_asset, v1_bytes);
    write_file(&v2_asset, v2_bytes);

    let v1 = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "create",
        "v1.0.0",
        "-t",
        "v1.0.0",
        "-n",
        "release 1",
        "--verify-tag",
        "--latest",
        v1_asset.to_str().unwrap(),
    ]);
    assert_eq!(v1["is_latest"], true);
    assert_eq!(v1["target_commitish"], sha1);
    let v1_id = v1["id"].as_i64().unwrap();

    let v2 = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "create",
        "v2.0.0",
        "-t",
        "v2.0.0",
        "-n",
        "release 2",
        "--verify-tag",
        v2_asset.to_str().unwrap(),
    ]);
    assert_eq!(v2["is_latest"], false);
    assert_eq!(v2["target_commitish"], sha2);
    let v2_id = v2["id"].as_i64().unwrap();

    // Explicit older stable wins over newer stable across list pages.
    let view = h.json(&["--json", "-R", &repo, "release", "view"]);
    assert_eq!(view["tag_name"], "v1.0.0");
    assert_eq!(view["is_latest"], true);
    let listed = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "list",
        "--exclude-drafts",
        "--exclude-pre-releases",
    ]);
    let marked: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .filter(|release| release["is_latest"] == true)
        .map(|release| release["tag_name"].as_str().unwrap())
        .collect();
    assert_eq!(marked, vec!["v1.0.0"]);

    // Download without a tag follows the explicit default.
    let dl = TempDir::new().unwrap();
    h.run_ok(&[
        "-R",
        &repo,
        "release",
        "download",
        "--dir",
        dl.path().to_str().unwrap(),
    ]);
    assert_close(
        &std::fs::read(dl.path().join("bundle.bin")).unwrap(),
        v1_bytes,
        "default download selected explicit latest v1",
    );

    // Explicit set, clear (auto newest stable v2), demote, delete fallback.
    let v2_pinned = h.json(&[
        "--json", "-R", &repo, "release", "edit", "v2.0.0", "--latest",
    ]);
    assert_eq!(v2_pinned["is_latest"], true);
    assert_eq!(
        h.json(&["--json", "-R", &repo, "release", "view"])["tag_name"],
        "v2.0.0"
    );
    let cleared = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "edit",
        "v2.0.0",
        "--latest=false",
    ]);
    assert_eq!(cleared["is_latest"], false);
    assert_eq!(
        h.json(&["--json", "-R", &repo, "release", "view"])["tag_name"],
        "v2.0.0",
        "clearing restores automatic newest-stable selection"
    );
    h.json(&[
        "--json", "-R", &repo, "release", "edit", "v1.0.0", "--latest",
    ]);
    let demoted = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "edit",
        "v1.0.0",
        "--prerelease",
    ]);
    assert_eq!(demoted["is_prerelease"], true);
    assert_eq!(demoted["is_latest"], false);
    assert_eq!(
        h.json(&["--json", "-R", &repo, "release", "view"])["tag_name"],
        "v2.0.0"
    );
    h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "edit",
        "v1.0.0",
        "--prerelease=false",
    ]);
    assert_eq!(
        h.json(&["--json", "-R", &repo, "release", "view"])["tag_name"],
        "v2.0.0",
        "demotion cleared the marker; re-promoting to stable does not restore it"
    );
    // Deleting an explicitly pinned release falls back to automatic selection.
    let v3 = h.json(&[
        "--json", "-R", &repo, "release", "create", "v3.0.0", "-t", "v3.0.0", "--target", &sha2,
        "--latest",
    ]);
    assert_eq!(v3["is_latest"], true);
    assert_eq!(
        h.json(&["--json", "-R", &repo, "release", "view"])["tag_name"],
        "v3.0.0"
    );
    h.run_ok(&["-R", &repo, "release", "delete", "v3.0.0", "--yes"]);
    assert_eq!(
        h.json(&["--json", "-R", &repo, "release", "view"])["tag_name"],
        "v2.0.0"
    );

    // Concurrent explicit-latest edits serialize; exactly one marker survives.
    let bin = bin_path();
    let repo_for_threads = repo.clone();
    let home_for_threads = h.home_path.clone();
    let pat = h.pat.clone();
    let mut handles = Vec::new();
    for index in 0..6 {
        let tag = if index % 2 == 0 { "v1.0.0" } else { "v2.0.0" };
        let bin = bin.clone();
        let repo = repo_for_threads.clone();
        let home = home_for_threads.clone();
        let pat = pat.clone();
        handles.push(std::thread::spawn(move || {
            let output = StdCommand::new(bin)
                .args([
                    "--no-input",
                    "--no-color",
                    "-R",
                    &repo,
                    "release",
                    "edit",
                    tag,
                    "--latest",
                ])
                .env("IRONFORGE_URL", e2e_url())
                .env("IRONFORGE_PAT", pat)
                .env("XDG_CONFIG_HOME", home)
                .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
                .output()
                .unwrap();
            (
                output.status.success(),
                String::from_utf8_lossy(&output.stderr).to_string(),
            )
        }));
    }
    for handle in handles {
        let (ok, stderr) = handle.join().unwrap();
        assert!(ok, "concurrent latest edit failed: {stderr}");
    }
    let listed = h.json(&["--json", "-R", &repo, "release", "list"]);
    let marked = listed
        .as_array()
        .unwrap()
        .iter()
        .filter(|release| release["is_latest"] == true)
        .count();
    assert_eq!(
        marked, 1,
        "exactly one explicit latest after concurrent edits"
    );

    // Make v2 the explicit latest for the signing/verification flow.
    h.json(&[
        "--json", "-R", &repo, "release", "edit", "v2.0.0", "--latest",
    ]);

    let keys = TempDir::new().unwrap();
    let (priv1, pub1) = generate_key(keys.path(), "publisher1");
    let (_priv2, pub2) = generate_key(keys.path(), "publisher2");
    let trust1 = keys.path().join("trust1.toml");
    let trust2 = keys.path().join("trust2.toml");
    trust_file(&trust1, "release-bot", &pub1);
    trust_file(&trust2, "other-bot", &pub2);
    let pub_file = keys.path().join("pub1.txt");
    write_file(&pub_file, pub1.as_bytes());

    // Export manifest + exact signing bytes.
    let manifest_path = keys.path().join("manifest.json");
    let tbs_path = keys.path().join("manifest.tbs");
    let envelope = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "manifest",
        "v2.0.0",
        "--output",
        manifest_path.to_str().unwrap(),
        "--tbs-output",
        tbs_path.to_str().unwrap(),
    ]);
    assert_eq!(envelope["schema"], "ironforge.release-manifest-envelope.v1");
    let manifest = &envelope["manifest"];
    assert_eq!(manifest["repository_id"], v2["repo_id"]);
    assert_eq!(manifest["release_id"], v2_id);
    assert_eq!(manifest["tag_name"], "v2.0.0");
    assert_eq!(manifest["target_commitish"], sha2);
    assert_eq!(manifest["assets"][0]["id"], v2["assets"][0]["id"]);
    assert_eq!(manifest["assets"][0]["filename"], "bundle.bin");
    assert_eq!(manifest["assets"][0]["size"], v2_bytes.len());
    assert_eq!(manifest["assets"][0]["sha256"], v2["assets"][0]["sha256"]);
    let tbs = std::fs::read(&tbs_path).unwrap();
    assert!(tbs.starts_with(b"ironforge.release-manifest.v1\n{"));
    let digest = envelope["manifest_sha256"].as_str().unwrap().to_string();
    assert_eq!(digest.len(), 64);

    // Before signing: not_checked / unsigned / strict failure.
    let default = h.json(&["--json", "-R", &repo, "release", "verify", "v2.0.0"]);
    assert_eq!(default["status"], "ok");
    assert_eq!(default["attestation"]["status"], "unsupported");
    assert_eq!(default["publisher_trust"], "unverified");
    assert_eq!(default["publisher_proof"]["status"], "not_checked");
    let unsigned = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "verify",
        "v2.0.0",
        "--attestation",
    ]);
    assert_eq!(unsigned["publisher_proof"]["status"], "unsigned");
    assert_eq!(unsigned["signature_validity"], "none");
    let strict = h.json_fail(&[
        "--json",
        "-R",
        &repo,
        "release",
        "verify",
        "v2.0.0",
        "--require-attestation",
    ]);
    assert_eq!(strict["status"], "failed");
    assert_eq!(strict["publisher_proof"]["status"], "unsigned");
    assert_eq!(strict["failures"][0]["kind"], "attestation_unsigned");

    // External OpenSSL signing, submission, idempotent retry.
    let sig_path = keys.path().join("sig1.bin");
    sign_file(&priv1, &tbs_path, &sig_path);
    let attested = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "attest",
        "v2.0.0",
        "--manifest",
        manifest_path.to_str().unwrap(),
        "--public-key-file",
        pub_file.to_str().unwrap(),
        "--signature-file",
        sig_path.to_str().unwrap(),
    ]);
    assert_eq!(attested["manifest_sha256"], digest);
    assert_eq!(attested["current"], true);
    assert_eq!(attested["algorithm"], "ed25519");
    let attestation_id = attested["id"].as_i64().unwrap();
    let retried = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "attest",
        "v2.0.0",
        "--manifest",
        manifest_path.to_str().unwrap(),
        "--public-key",
        &pub1,
        "--signature-file",
        sig_path.to_str().unwrap(),
    ]);
    assert_eq!(
        retried["id"], attestation_id,
        "attestation retry is idempotent"
    );

    let listed = h.json(&["--json", "-R", &repo, "release", "attestations", "v2.0.0"]);
    assert_eq!(listed["attestations"].as_array().unwrap().len(), 1);
    assert_eq!(listed["attestations"][0]["signature_valid"], true);
    assert_eq!(listed["attestations"][0]["current_manifest_match"], true);
    assert_eq!(listed["attestations"][0]["trust"], "not_evaluated");

    // Trusted strict verification succeeds and never claims CI provenance.
    let verified = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "verify",
        "v2.0.0",
        "--require-attestation",
        "--trust-file",
        trust1.to_str().unwrap(),
    ]);
    assert_eq!(verified["status"], "ok", "{verified}");
    assert_eq!(verified["publisher_proof"]["status"], "verified");
    assert_eq!(verified["signature_validity"], "valid");
    assert_eq!(verified["publisher_trust"], "trusted");
    assert_eq!(verified["publisher_proof"]["publisher_trust"], "trusted");
    assert_eq!(
        verified["publisher_proof"]["trusted_publishers"][0],
        "release-bot"
    );
    assert_eq!(verified["build_provenance"]["status"], "not_attested");
    assert_eq!(verified["build_provenance"]["verified"], false);
    assert_eq!(
        verified["publisher_proof"]["build_provenance"],
        "not_attested"
    );

    // Valid signature but untrusted key: distinguishable and strict fails.
    let untrusted = h.json_fail(&[
        "--json",
        "-R",
        &repo,
        "release",
        "verify",
        "v2.0.0",
        "--require-attestation",
        "--trust-file",
        trust2.to_str().unwrap(),
    ]);
    assert_eq!(untrusted["publisher_proof"]["status"], "untrusted_key");
    assert_eq!(untrusted["signature_validity"], "valid");
    assert_eq!(untrusted["publisher_trust"], "untrusted");
    assert_eq!(
        untrusted["failures"][0]["kind"],
        "attestation_untrusted_key"
    );
    let untrusted_non_strict = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "verify",
        "v2.0.0",
        "--attestation",
        "--trust-file",
        trust2.to_str().unwrap(),
    ]);
    assert_eq!(untrusted_non_strict["status"], "ok");
    assert_eq!(
        untrusted_non_strict["publisher_proof"]["status"],
        "untrusted_key"
    );

    // verify-asset with strict proof; read-only verification does not count downloads.
    let before = h.json(&["--json", "-R", &repo, "release", "view", "v2.0.0"]);
    let downloads_before = before["assets"][0]["download_count"].as_i64().unwrap();
    let asset_ok = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "verify-asset",
        "v2.0.0",
        v2_asset.to_str().unwrap(),
        "--require-attestation",
        "--trust-file",
        trust1.to_str().unwrap(),
    ]);
    assert_eq!(asset_ok["status"], "ok", "{asset_ok}");
    assert_eq!(asset_ok["publisher_proof"]["status"], "verified");
    assert_eq!(asset_ok["verified"], 1);
    assert_eq!(asset_ok["content_digest"]["status"], "verified");
    let _ = h.json(&["--json", "-R", &repo, "release", "verify", "v2.0.0"]);
    let _ = h.json(&["--json", "-R", &repo, "release", "attestations", "v2.0.0"]);
    let after = h.json(&["--json", "-R", &repo, "release", "view", "v2.0.0"]);
    assert_eq!(
        after["assets"][0]["download_count"].as_i64().unwrap(),
        downloads_before,
        "verify, verify-asset and attestation list must not increase downloads"
    );

    // Cross-repo reuse is rejected by the server and the CLI reports failure.
    let other_repo_name = format!("{id}-other");
    h.run_ok(&["repo", "create", &other_repo_name, "--init"]);
    let other_release = h.json(&[
        "--json",
        "-R",
        &format!("{}/{}", h.user, other_repo_name),
        "release",
        "create",
        "v9.0.0",
        "-t",
        "v9.0.0",
    ]);
    let _ = other_release;
    let cross = h
        .ifg()
        .args([
            "-R",
            &format!("{}/{}", h.user, other_repo_name),
            "release",
            "attest",
            "v9.0.0",
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--public-key-file",
            pub_file.to_str().unwrap(),
            "--signature-file",
            sig_path.to_str().unwrap(),
        ])
        .assert()
        .failure();
    let cross_err = String::from_utf8_lossy(&cross.get_output().stderr).to_string();
    assert!(
        cross_err.contains("manifest")
            || cross_err.contains("409")
            || cross_err.contains("conflict"),
        "{cross_err}"
    );

    // Overwriting the asset invalidates the old proof; strict verify fails stale.
    let replacement = assets.path().join("v2-new").join("bundle.bin");
    let new_bytes = b"version two artifact replaced bytes\n";
    write_file(&replacement, new_bytes);
    h.run_ok(&[
        "-R",
        &repo,
        "release",
        "upload",
        "v2.0.0",
        "--clobber",
        replacement.to_str().unwrap(),
    ]);
    let stale = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "verify",
        "v2.0.0",
        "--attestation",
        "--trust-file",
        trust1.to_str().unwrap(),
    ]);
    assert_eq!(
        stale["status"], "ok",
        "non-strict staleness is reported only"
    );
    assert_eq!(stale["publisher_proof"]["status"], "stale");
    assert_eq!(
        stale["publisher_proof"]["records"][0]["signature_valid"],
        true
    );
    assert_eq!(
        stale["publisher_proof"]["records"][0]["matches_current_manifest"],
        false
    );
    let stale_strict = h.json_fail(&[
        "--json",
        "-R",
        &repo,
        "release",
        "verify",
        "v2.0.0",
        "--require-attestation",
        "--trust-file",
        trust1.to_str().unwrap(),
    ]);
    assert_eq!(stale_strict["publisher_proof"]["status"], "stale");
    assert_eq!(stale_strict["failures"][0]["kind"], "attestation_stale");
    let old_list = h.json(&["--json", "-R", &repo, "release", "attestations", "v2.0.0"]);
    assert_eq!(old_list["attestations"][0]["current"], false);
    assert_eq!(old_list["attestations"][0]["current_manifest_match"], false);

    // New manifest, new signature; then rename and transfer keep identity.
    let manifest2_path = keys.path().join("manifest2.json");
    let tbs2_path = keys.path().join("manifest2.tbs");
    let envelope2 = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "manifest",
        "v2.0.0",
        "--output",
        manifest2_path.to_str().unwrap(),
        "--tbs-output",
        tbs2_path.to_str().unwrap(),
    ]);
    assert_ne!(envelope2["manifest_sha256"], digest);
    let sig2_path = keys.path().join("sig2.bin");
    sign_file(&priv1, &tbs2_path, &sig2_path);
    let attested2 = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "attest",
        "v2.0.0",
        "--manifest",
        manifest2_path.to_str().unwrap(),
        "--public-key-file",
        pub_file.to_str().unwrap(),
        "--signature-file",
        sig2_path.to_str().unwrap(),
    ]);
    assert_ne!(attested2["id"], attestation_id);
    let verified2 = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "verify",
        "v2.0.0",
        "--require-attestation",
        "--trust-file",
        trust1.to_str().unwrap(),
    ]);
    assert_eq!(verified2["publisher_proof"]["status"], "verified");

    // Rename repository: manifest (stable repository id) and proof stay valid.
    let client = pat_client(&h.pat);
    let repo_state: Value = serde_json::from_slice(
        &client
            .raw(Method::GET, &format!("repos/{repo}"), None)
            .await
            .expect("repo state"),
    )
    .unwrap();
    let renamed = format!("{id}-renamed");
    client
        .raw(
            Method::POST,
            &format!("repos/{repo}/rename"),
            Some(&json!({
                "new_name": renamed,
                "expected_version": repo_state["settings_version"],
            })),
        )
        .await
        .expect("rename");
    let renamed_path = format!("{}/{}", h.user, renamed);
    let renamed_manifest = h.json(&[
        "--json",
        "-R",
        &renamed_path,
        "release",
        "manifest",
        "v2.0.0",
    ]);
    assert_eq!(
        renamed_manifest["manifest_sha256"],
        envelope2["manifest_sha256"]
    );
    assert_eq!(renamed_manifest["manifest"]["repository_id"], v2["repo_id"]);
    let renamed_verified = h.json(&[
        "--json",
        "-R",
        &renamed_path,
        "release",
        "verify",
        "v2.0.0",
        "--require-attestation",
        "--trust-file",
        trust1.to_str().unwrap(),
    ]);
    assert_eq!(renamed_verified["publisher_proof"]["status"], "verified");
    assert_eq!(
        h.json(&["--json", "-R", &renamed_path, "release", "view"])["tag_name"],
        "v2.0.0",
        "explicit latest marker survives repository rename"
    );

    // Transfer to an organization owned by the user: same repository id,
    // proof still verifies under the organization path.
    let org = format!("{id}-org");
    let _: Value = serde_json::from_slice(
        &client
            .raw(
                Method::POST,
                "orgs",
                Some(&json!({"name": org, "display_name": org})),
            )
            .await
            .expect("create org"),
    )
    .unwrap();
    client
        .repos()
        .transfer_raw(&h.user, &renamed, &org)
        .await
        .expect("transfer");
    let transferred_path = format!("{org}/{renamed}");
    let transferred = h.json(&[
        "--json",
        "-R",
        &transferred_path,
        "release",
        "verify",
        "v2.0.0",
        "--require-attestation",
        "--trust-file",
        trust1.to_str().unwrap(),
    ]);
    assert_eq!(transferred["publisher_proof"]["status"], "verified");
    assert_eq!(
        transferred["publisher_proof"]["live_manifest_sha256"],
        envelope2["manifest_sha256"]
    );
    assert_eq!(
        h.json(&["--json", "-R", &transferred_path, "release", "view"])["tag_name"],
        "v2.0.0",
        "explicit latest marker survives repository transfer"
    );
    let _ = v1_id;
}
