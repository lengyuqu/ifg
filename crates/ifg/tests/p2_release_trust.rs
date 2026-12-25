//! P2 B group wiremock regressions: explicit latest selection and old-server
//! refusal, manifest export, detached signature submission/listing, and
//! strict trusted verification with distinct unsigned/unsupported/invalid/
//! untrusted/stale states.

use std::path::Path;
use std::time::Duration;

use assert_cmd::Command;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

fn ifg(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["--no-input", "--no-color", "-R", "alice/demo"]);
    cmd
}

fn release(id: i64, tag: &str, created: &str, draft: bool, pre: bool) -> Value {
    json!({
        "id": id, "repo_id": 7, "tag_name": tag, "title": tag,
        "target_commitish": "0123456789abcdef0123456789abcdef01234567",
        "body": null, "is_draft": draft, "is_prerelease": pre,
        "author_id": 1, "created_at": created, "updated_at": created,
        "is_latest": false,
    })
}

fn release_with_latest(id: i64, tag: &str, created: &str, latest: bool) -> Value {
    let mut value = release(id, tag, created, false, false);
    value["is_latest"] = json!(latest);
    value
}

fn asset(id: i64, release_id: i64, name: &str, data: &[u8], digest: Option<String>) -> Value {
    json!({
        "id": id, "release_id": release_id, "filename": name,
        "size": data.len(), "content_type": "application/octet-stream",
        "download_count": 0, "sha256": digest, "created_at": "2026-12-01T00:00:00Z"
    })
}

fn page(value: Value, page_no: u64, total_pages: u64) -> Value {
    json!({
        "data": value,
        "pagination": {
            "page": page_no, "per_page": 100,
            "total": total_pages * 100, "total_pages": total_pages,
            "has_next": page_no < total_pages, "has_prev": page_no > 1
        }
    })
}

async fn mount_list(server: &MockServer, items: Vec<Value>) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(json!(items), 1, 1)))
        .mount(server)
        .await;
}

async fn mount_release(server: &MockServer, item: &Value) {
    let tag = item["tag_name"].as_str().unwrap();
    Mock::given(method("GET"))
        .and(path(format!(
            "/api/v1/repos/alice/demo/releases/tags/{tag}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(item.clone()))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/repos/alice/demo/git/tags/{tag}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tag": tag,
            "object_sha": item["target_commitish"],
            "commit_sha": item["target_commitish"],
            "annotated": false,
            "message": "release",
        })))
        .mount(server)
        .await;
}

async fn mount_assets(server: &MockServer, release_id: i64, assets: Value) {
    Mock::given(method("GET"))
        .and(path(format!(
            "/api/v1/repos/alice/demo/releases/{release_id}/assets"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(assets))
        .mount(server)
        .await;
}

fn instance(server: &MockServer) -> String {
    url::Url::parse(&server.uri())
        .unwrap()
        .origin()
        .ascii_serialization()
}

fn manifest_value(
    server: &MockServer,
    repo_id: i64,
    release_id: i64,
    tag: &str,
    target: &str,
    assets: Vec<Value>,
) -> Value {
    json!({
        "schema": "ironforge.release-manifest.v1",
        "instance": instance(server),
        "repository_id": repo_id,
        "release_id": release_id,
        "tag_name": tag,
        "target_commitish": target,
        "assets": assets,
    })
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CanonicalAsset {
    id: i64,
    filename: String,
    size: i64,
    sha256: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CanonicalManifest {
    schema: String,
    instance: String,
    repository_id: i64,
    release_id: i64,
    tag_name: String,
    target_commitish: String,
    assets: Vec<CanonicalAsset>,
}

fn signing_bytes(manifest: &Value) -> Vec<u8> {
    let parsed: CanonicalManifest = serde_json::from_value(manifest.clone()).unwrap();
    let mut bytes = b"ironforge.release-manifest.v1\n".to_vec();
    bytes.extend_from_slice(&serde_json::to_vec(&parsed).unwrap());
    bytes
}

fn sign(seed: [u8; 32], manifest: &Value) -> (String, String) {
    let key = SigningKey::from_bytes(&seed);
    let signature = key.sign(&signing_bytes(manifest));
    (
        STANDARD.encode(key.verifying_key().as_bytes()),
        STANDARD.encode(signature.to_bytes()),
    )
}

fn manifest_asset_row(asset: &Value) -> Value {
    json!({
        "id": asset["id"],
        "filename": asset["filename"],
        "size": asset["size"],
        "sha256": asset["sha256"],
    })
}

fn attestation_record(
    id: i64,
    manifest: &Value,
    public_key: &str,
    signature: &str,
    current: bool,
) -> Value {
    json!({
        "id": id,
        "repo_id": manifest["repository_id"],
        "release_id": manifest["release_id"],
        "manifest_sha256": sha256_hex(&signing_bytes(manifest)),
        "manifest": manifest,
        "algorithm": "ed25519",
        "public_key": public_key,
        "signature": signature,
        "submitted_by": 1,
        "created_at": "2026-12-24T00:00:00Z",
        "current": current,
        "trust": "not_evaluated",
    })
}

async fn mount_attestations(server: &MockServer, release_id: i64, records: Vec<Value>) {
    Mock::given(method("GET"))
        .and(path(format!(
            "/api/v1/repos/alice/demo/releases/{release_id}/attestations"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "release_id": release_id,
            "tag_name": "v1",
            "attestations": records,
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn list_marks_the_actual_default_before_limiting_and_preserves_raw_json() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let pinned = release_with_latest(3, "v1", "2026-12-01T00:00:00Z", true);
    let newer = release(9, "v2", "2026-12-10T00:00:00Z", false, false);
    let mut draft = release(12, "draft", "2026-12-20T00:00:00Z", true, false);
    draft["is_latest"] = json!(true);
    mount_list(&server, vec![draft, pinned.clone(), newer.clone()]).await;
    let listing = ifg(&server, &home)
        .args(["release", "list"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&listing.get_output().stdout);
    assert!(
        text.contains("DEFAULT")
            && text
                .lines()
                .any(|l| l.contains("v1") && l.contains("explicit"))
    );
    assert_eq!(text.matches("explicit").count(), 1);
    let short = ifg(&server, &home)
        .args(["release", "list", "--exclude-drafts", "--limit", "1"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&short.get_output().stdout);
    assert!(text.contains("v2") && !text.contains("explicit") && !text.contains("auto"));
    let json = ifg(&server, &home)
        .args(["release", "list", "--exclude-drafts", "--json"])
        .assert()
        .success();
    let rows: Value = serde_json::from_slice(&json.get_output().stdout).unwrap();
    assert_eq!(rows, json!([newer, pinned]));
    let server = MockServer::start().await;
    mount_list(&server, vec![newer]).await;
    let out = ifg(&server, &home)
        .args(["release", "list"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stdout)
        .lines()
        .any(|l| l.contains("v2") && l.contains("auto")));
}

#[tokio::test]
async fn explicit_latest_wins_over_newer_stable_and_ignores_markers_on_draft() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let old = release_with_latest(3, "v1", "2026-12-01T00:00:00Z", true);
    let newer = release_with_latest(9, "v2", "2026-12-10T00:00:00Z", false);
    let draft_marked = {
        let mut value = release(12, "v3-draft", "2026-12-20T00:00:00Z", true, false);
        value["is_latest"] = json!(true);
        value
    };
    mount_list(&server, vec![old.clone(), newer, draft_marked]).await;
    mount_assets(&server, 3, json!([])).await;
    let output = ifg(&server, &home)
        .args(["--json", "release", "view"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["tag_name"], "v1");
    assert_eq!(value["is_latest"], true);

    // No explicit marker -> original newest-stable ordering across pages.
    let server = MockServer::start().await;
    let page1 = vec![release(1, "v1", "2026-12-01T00:00:00Z", false, false)];
    let page2 = vec![release(2, "v2", "2026-12-10T00:00:00Z", false, false)];
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .and(wiremock::matchers::query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(json!(page1), 1, 2)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .and(wiremock::matchers::query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(json!(page2), 2, 2)))
        .mount(&server)
        .await;
    mount_assets(&server, 2, json!([])).await;
    let output = ifg(&server, &home)
        .args(["--json", "release", "view"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["tag_name"], "v2");
}

#[tokio::test]
async fn unsupported_latest_never_creates_or_partially_edits_a_release() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    mount_release(
        &server,
        &release(1, "v1", "2026-12-01T00:00:00Z", false, false),
    )
    .await;
    for args in [
        vec!["release", "create", "v2", "--latest"],
        vec!["release", "edit", "v1", "--title", "change", "--latest"],
        vec!["release", "edit", "v1", "--latest=false"],
    ] {
        let out = ifg(&server, &home).args(args).assert().failure();
        assert!(
            String::from_utf8_lossy(&out.get_output().stderr).contains("explicit latest support")
        );
    }
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.method.as_str() == "GET"));
}

#[tokio::test]
async fn server_advertising_but_ignoring_latest_is_reported_as_failure() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"supports_release_latest":true})),
        )
        .mount(&server)
        .await;
    let home = TempDir::new().unwrap();
    let legacy = release(1, "v1", "2026-12-01T00:00:00Z", false, false);
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .respond_with(ResponseTemplate::new(201).set_body_json(legacy.clone()))
        .mount(&server)
        .await;
    let output = ifg(&server, &home)
        .args(["release", "create", "v1", "--latest"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("ignored explicit latest"), "{stderr}");
    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(body["is_latest"], true);

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"supports_release_latest":true})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases/tags/v1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(release(
            1,
            "v1",
            "2026-12-01T00:00:00Z",
            false,
            false,
        )))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/releases/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(legacy))
        .mount(&server)
        .await;
    let output = ifg(&server, &home)
        .args(["release", "edit", "v1", "--latest"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("did not apply explicit latest"), "{stderr}");
}

#[tokio::test]
async fn manifest_export_binds_instance_repo_release_tag_target_and_assets() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let rel = release(5, "v1", "2026-12-01T00:00:00Z", false, false);
    mount_release(&server, &rel).await;
    let data_b = b"second file";
    let data_a = b"first";
    let asset_b = asset(9, 5, "b.txt", data_b, Some(sha256_hex(data_b)));
    let asset_a = asset(4, 5, "a.txt", data_a, Some(sha256_hex(data_a)));
    mount_assets(&server, 5, json!([asset_b, asset_a])).await;
    let dir = TempDir::new().unwrap();
    let manifest_path = dir.path().join("manifest.json");
    let tbs_path = dir.path().join("manifest.tbs");
    let output = ifg(&server, &home)
        .args([
            "release",
            "manifest",
            "v1",
            "--output",
            manifest_path.to_str().unwrap(),
            "--tbs-output",
            tbs_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let envelope: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(envelope["schema"], "ironforge.release-manifest-envelope.v1");
    assert_eq!(
        envelope["manifest"]["schema"],
        "ironforge.release-manifest.v1"
    );
    assert_eq!(envelope["manifest"]["instance"], instance(&server));
    assert_eq!(envelope["manifest"]["repository_id"], 7);
    assert_eq!(envelope["manifest"]["release_id"], 5);
    assert_eq!(envelope["manifest"]["tag_name"], "v1");
    assert_eq!(
        envelope["manifest"]["target_commitish"],
        "0123456789abcdef0123456789abcdef01234567"
    );
    assert_eq!(
        envelope["manifest"]["assets"][0]["id"], 4,
        "assets are sorted by id"
    );
    assert_eq!(envelope["manifest"]["assets"][1]["id"], 9);
    let tbs = std::fs::read(&tbs_path).unwrap();
    assert_eq!(tbs, signing_bytes(&envelope["manifest"]));
    assert_eq!(sha256_hex(&tbs), envelope["manifest_sha256"]);
    assert_eq!(
        STANDARD.encode(&tbs),
        envelope["signing_input_base64"].as_str().unwrap()
    );
    let manifest_file = std::fs::read(&manifest_path).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&manifest_file).unwrap(),
        envelope["manifest"]
    );

    // Unpinned targets and missing digests cannot produce a signed manifest.
    let mut unpinned = release(5, "v1", "2026-12-01T00:00:00Z", false, false);
    unpinned["target_commitish"] = json!("main");
    let server2 = MockServer::start().await;
    mount_release(&server2, &unpinned).await;
    let failed = ifg(&server2, &home)
        .args(["release", "manifest", "v1"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&failed.get_output().stderr).contains("pinned commit SHA"));

    let server3 = MockServer::start().await;
    let rel3 = release(5, "v1", "2026-12-01T00:00:00Z", false, false);
    mount_release(&server3, &rel3).await;
    mount_assets(&server3, 5, json!([asset(1, 5, "legacy.bin", b"x", None)])).await;
    let failed = ifg(&server3, &home)
        .args(["release", "manifest", "v1"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&failed.get_output().stderr).contains("SHA-256"));
}

#[tokio::test]
async fn attest_submits_external_signature_and_rejects_bad_signature_locally() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let rel = release(5, "v1", "2026-12-01T00:00:00Z", false, false);
    mount_release(&server, &rel).await;
    let data = b"artifact bytes";
    let art = asset(8, 5, "app.bin", data, Some(sha256_hex(data)));
    mount_assets(&server, 5, json!([art.clone()])).await;
    let dir = TempDir::new().unwrap();
    let manifest_path = dir.path().join("manifest.json");
    let tbs_path = dir.path().join("manifest.tbs");
    ifg(&server, &home)
        .args([
            "release",
            "manifest",
            "v1",
            "--output",
            manifest_path.to_str().unwrap(),
            "--tbs-output",
            tbs_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let key = SigningKey::from_bytes(&[11u8; 32]);
    let tbs = std::fs::read(&tbs_path).unwrap();
    let signature = key.sign(&tbs);
    let sig_path = dir.path().join("sig.bin");
    std::fs::write(&sig_path, signature.to_bytes()).unwrap();
    let pub_path = dir.path().join("pub.txt");
    std::fs::write(&pub_path, STANDARD.encode(key.verifying_key().as_bytes())).unwrap();
    let manifest: Value = serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    let expected_digest = sha256_hex(&tbs);
    let public_b64 = STANDARD.encode(key.verifying_key().as_bytes());
    let sig_b64 = STANDARD.encode(signature.to_bytes());
    let response_body = json!({
        "id": 21, "repo_id": 7, "release_id": 5,
        "manifest_sha256": expected_digest,
        "manifest": manifest,
        "algorithm": "ed25519",
        "public_key": public_b64,
        "signature": sig_b64,
        "submitted_by": 1,
        "created_at": "2026-12-24T00:00:00Z",
        "current": true,
        "trust": "not_evaluated",
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases/5/attestations"))
        .respond_with(ResponseTemplate::new(201).set_body_json(response_body))
        .expect(1)
        .mount(&server)
        .await;
    let output = ifg(&server, &home)
        .args([
            "--json",
            "release",
            "attest",
            "v1",
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--public-key-file",
            pub_path.to_str().unwrap(),
            "--signature-file",
            sig_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["id"], 21);
    let requests = server.received_requests().await.unwrap();
    let post = requests
        .iter()
        .find(|request| request.method == "POST")
        .unwrap();
    let body: Value = serde_json::from_slice(&post.body).unwrap();
    assert_eq!(body["algorithm"], "ed25519");
    assert_eq!(body["public_key"], public_b64);
    assert_eq!(body["signature"], sig_b64);
    assert_eq!(body["manifest"], manifest);

    // Tampered signature is refused before any POST.
    let bad_server = MockServer::start().await;
    let rel_bad = release(5, "v1", "2026-12-01T00:00:00Z", false, false);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases/tags/v1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(rel_bad))
        .mount(&bad_server)
        .await;
    let bad_sig_path = dir.path().join("bad.sig");
    std::fs::write(&bad_sig_path, [0u8; 64]).unwrap();
    let failed = ifg(&bad_server, &home)
        .args([
            "release",
            "attest",
            "v1",
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--public-key",
            &public_b64,
            "--signature-file",
            bad_sig_path.to_str().unwrap(),
        ])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&failed.get_output().stderr).contains("does not verify"));
    let requests = bad_server.received_requests().await.unwrap();
    assert!(
        requests.is_empty(),
        "local signature check fails before network: {requests:?}"
    );
}

#[tokio::test]
async fn attestations_view_reports_local_signature_and_current_status() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let rel = release(5, "v1", "2026-12-01T00:00:00Z", false, false);
    mount_release(&server, &rel).await;
    let data = b"artifact";
    let art = asset(8, 5, "app.bin", data, Some(sha256_hex(data)));
    mount_assets(&server, 5, json!([art.clone()])).await;
    let manifest = manifest_value(
        &server,
        7,
        5,
        "v1",
        "0123456789abcdef0123456789abcdef01234567",
        vec![manifest_asset_row(&art)],
    );
    let (public_key, signature) = sign([11u8; 32], &manifest);
    let record = attestation_record(1, &manifest, &public_key, &signature, true);
    mount_attestations(&server, 5, vec![record]).await;
    let output = ifg(&server, &home)
        .args(["--json", "release", "attestations", "v1"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["attestations"][0]["signature_valid"], true);
    assert_eq!(value["attestations"][0]["current_manifest_match"], true);
    assert_eq!(value["attestations"][0]["trust"], "not_evaluated");
    assert_eq!(
        value["live_manifest_sha256"],
        sha256_hex(&signing_bytes(&manifest))
    );
}

struct VerifyFixture {
    server: MockServer,
    home: TempDir,
    release: Value,
    asset: Value,
    manifest: Value,
}

async fn verify_fixture() -> VerifyFixture {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let release = release(5, "v1", "2026-12-01T00:00:00Z", false, false);
    let data = b"verified artifact";
    let asset = asset(8, 5, "app.bin", data, Some(sha256_hex(data)));
    let manifest = manifest_value(
        &server,
        7,
        5,
        "v1",
        "0123456789abcdef0123456789abcdef01234567",
        vec![manifest_asset_row(&asset)],
    );
    VerifyFixture {
        server,
        home,
        release,
        asset,
        manifest,
    }
}

impl VerifyFixture {
    async fn mount_release(&self, records: Vec<Value>) {
        mount_release(&self.server, &self.release).await;
        mount_assets(&self.server, 5, json!([self.asset.clone()])).await;
        mount_attestations(&self.server, 5, records).await;
    }

    fn trust_file(&self, seed: [u8; 32], name: &str) -> std::path::PathBuf {
        let key = SigningKey::from_bytes(&seed);
        let path = self.home.path().join(format!("{name}.toml"));
        std::fs::write(
            &path,
            format!(
                "version = 1\n[[publisher]]\nname = \"{name}\"\npublic_key = \"{}\"\n",
                STANDARD.encode(key.verifying_key().as_bytes())
            ),
        )
        .unwrap();
        path
    }

    fn verify(&self, args: &[&str]) -> assert_cmd::assert::Assert {
        ifg(&self.server, &self.home).args(args).assert()
    }
}

#[tokio::test]
async fn verify_default_compat_and_strict_proof_states() {
    let fixture = verify_fixture().await;
    let (public_key, signature) = sign([21u8; 32], &fixture.manifest);
    let good = attestation_record(1, &fixture.manifest, &public_key, &signature, true);
    fixture.mount_release(vec![good]).await;

    // Default: legacy fields unchanged, proof not checked, exit success.
    let output = fixture
        .verify(&["--json", "release", "verify", "v1"])
        .success();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["status"], "ok");
    assert_eq!(report["attestation"]["status"], "unsupported");
    assert_eq!(report["publisher_trust"], "unverified");
    assert_eq!(report["publisher_proof"]["status"], "not_checked");
    assert_eq!(report["signature_validity"], "not_checked");
    assert_eq!(report["build_provenance"]["status"], "not_attested");
    let requests = fixture.server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .all(|request| !request.url.path().ends_with("/attestations")),
        "default verify must not call the attestation endpoint"
    );

    // Checked with trusted key: valid, trusted, strict succeeds.
    let trust = fixture.trust_file([21u8; 32], "release-bot");
    let output = fixture
        .verify(&[
            "--json",
            "release",
            "verify",
            "v1",
            "--require-attestation",
            "--trust-file",
            trust.to_str().unwrap(),
        ])
        .success();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["status"], "ok", "{report}");
    assert_eq!(report["publisher_proof"]["status"], "verified");
    assert_eq!(report["publisher_proof"]["publisher_trust"], "trusted");
    assert_eq!(report["signature_validity"], "valid");
    assert_eq!(report["publisher_trust"], "trusted");
    assert_eq!(report["build_provenance"]["status"], "not_attested");
    assert_eq!(
        report["publisher_proof"]["build_provenance"],
        "not_attested"
    );
    assert_eq!(
        report["publisher_proof"]["trusted_publishers"][0],
        "release-bot"
    );

    // Valid signature but key not in the trust file -> untrusted_key.
    let other_trust = fixture.trust_file([99u8; 32], "other-publisher");
    let output = fixture
        .verify(&[
            "--json",
            "release",
            "verify",
            "v1",
            "--require-attestation",
            "--trust-file",
            other_trust.to_str().unwrap(),
        ])
        .failure();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["publisher_proof"]["status"], "untrusted_key");
    assert_eq!(report["publisher_proof"]["publisher_trust"], "untrusted");
    assert_eq!(report["signature_validity"], "valid");
    assert_eq!(report["failures"][0]["kind"], "attestation_untrusted_key");

    // Non-strict --attestation reports untrusted but keeps exit success.
    let output = fixture
        .verify(&[
            "--json",
            "release",
            "verify",
            "v1",
            "--attestation",
            "--trust-file",
            other_trust.to_str().unwrap(),
        ])
        .success();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["status"], "ok");
    assert_eq!(report["publisher_proof"]["status"], "untrusted_key");
}

#[tokio::test]
async fn verify_strict_distinguishes_unsigned_unsupported_invalid_and_stale() {
    // Unsigned on a supporting server.
    let fixture = verify_fixture().await;
    fixture.mount_release(vec![]).await;
    let output = fixture
        .verify(&["--json", "release", "verify", "v1", "--require-attestation"])
        .failure();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["publisher_proof"]["status"], "unsigned");
    assert_eq!(report["signature_validity"], "none");
    assert_eq!(report["failures"][0]["kind"], "attestation_unsigned");
    let output = fixture
        .verify(&["--json", "release", "verify", "v1", "--attestation"])
        .success();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["publisher_proof"]["status"], "unsigned");

    // Old server: attestations route missing.
    let fixture = verify_fixture().await;
    mount_release(&fixture.server, &fixture.release).await;
    mount_assets(&fixture.server, 5, json!([fixture.asset.clone()])).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases/5/attestations"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "no route"}
        })))
        .mount(&fixture.server)
        .await;
    let output = fixture
        .verify(&["--json", "release", "verify", "v1", "--require-attestation"])
        .failure();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["publisher_proof"]["status"], "unsupported");
    assert_eq!(report["failures"][0]["kind"], "attestation_unsupported");
    assert_eq!(report["attestation"]["status"], "unsupported");

    // Old server SPA fallback: HTTP 200 HTML instead of JSON is also unsupported.
    let fixture = verify_fixture().await;
    mount_release(&fixture.server, &fixture.release).await;
    mount_assets(&fixture.server, 5, json!([fixture.asset.clone()])).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases/5/attestations"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html; charset=utf-8")
                .set_body_string("<!doctype html><html><body>app</body></html>"),
        )
        .mount(&fixture.server)
        .await;
    let output = fixture
        .verify(&["--json", "release", "verify", "v1", "--require-attestation"])
        .failure();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["publisher_proof"]["status"], "unsupported");
    assert_eq!(report["failures"][0]["kind"], "attestation_unsupported");

    // Invalid signature (tampered bytes) even though the key is trusted.
    let fixture = verify_fixture().await;
    let (public_key, _) = sign([21u8; 32], &fixture.manifest);
    let bad = attestation_record(
        1,
        &fixture.manifest,
        &public_key,
        &STANDARD.encode([3u8; 64]),
        true,
    );
    fixture.mount_release(vec![bad]).await;
    let trust = fixture.trust_file([21u8; 32], "release-bot");
    let output = fixture
        .verify(&[
            "--json",
            "release",
            "verify",
            "v1",
            "--require-attestation",
            "--trust-file",
            trust.to_str().unwrap(),
        ])
        .failure();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["publisher_proof"]["status"], "invalid_signature");
    assert_eq!(report["signature_validity"], "invalid");
    assert_eq!(
        report["failures"][0]["kind"],
        "attestation_invalid_signature"
    );

    // Valid signature over an old manifest after the asset content changed.
    let fixture = verify_fixture().await;
    let old_asset = asset(
        8,
        5,
        "app.bin",
        b"old artifact",
        Some(sha256_hex(b"old artifact")),
    );
    let old_manifest = manifest_value(
        &fixture.server,
        7,
        5,
        "v1",
        "0123456789abcdef0123456789abcdef01234567",
        vec![manifest_asset_row(&old_asset)],
    );
    let (public_key, signature) = sign([21u8; 32], &old_manifest);
    let stale = attestation_record(1, &old_manifest, &public_key, &signature, false);
    fixture.mount_release(vec![stale]).await;
    let trust = fixture.trust_file([21u8; 32], "release-bot");
    let output = fixture
        .verify(&[
            "--json",
            "release",
            "verify",
            "v1",
            "--require-attestation",
            "--trust-file",
            trust.to_str().unwrap(),
        ])
        .failure();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["publisher_proof"]["status"], "stale");
    assert_eq!(report["signature_validity"], "valid");
    assert_eq!(report["failures"][0]["kind"], "attestation_stale");

    // A valid signature from another instance does not cover this instance.
    let fixture = verify_fixture().await;
    let mut foreign = fixture.manifest.clone();
    foreign["instance"] = json!("https://other.example");
    let (public_key, signature) = sign([21u8; 32], &foreign);
    let foreign_record = attestation_record(1, &foreign, &public_key, &signature, true);
    fixture.mount_release(vec![foreign_record]).await;
    let trust = fixture.trust_file([21u8; 32], "release-bot");
    let output = fixture
        .verify(&[
            "--json",
            "release",
            "verify",
            "v1",
            "--require-attestation",
            "--trust-file",
            trust.to_str().unwrap(),
        ])
        .failure();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["publisher_proof"]["status"], "stale");
}

#[tokio::test]
async fn verify_asset_strict_requires_trusted_proof_but_integrity_is_independent() {
    let fixture = verify_fixture().await;
    let (public_key, signature) = sign([21u8; 32], &fixture.manifest);
    let good = attestation_record(1, &fixture.manifest, &public_key, &signature, true);
    fixture.mount_release(vec![good]).await;
    let dir = TempDir::new().unwrap();
    let local = dir.path().join("app.bin");
    std::fs::write(&local, b"verified artifact").unwrap();
    let trust = fixture.trust_file([21u8; 32], "release-bot");
    let output = fixture
        .verify(&[
            "--json",
            "release",
            "verify-asset",
            "v1",
            local.to_str().unwrap(),
            "--require-attestation",
            "--trust-file",
            trust.to_str().unwrap(),
        ])
        .success();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["status"], "ok", "{report}");
    assert_eq!(report["verified"], 1);
    assert_eq!(report["publisher_proof"]["status"], "verified");
    assert_eq!(report["content_digest"]["status"], "verified");
    assert_eq!(report["build_provenance"]["status"], "not_attested");

    // Strict proof failure fails the command even when the local file matches.
    let fixture = verify_fixture().await;
    fixture.mount_release(vec![]).await;
    let dir = TempDir::new().unwrap();
    let local = dir.path().join("app.bin");
    std::fs::write(&local, b"verified artifact").unwrap();
    let output = fixture
        .verify(&[
            "--json",
            "release",
            "verify-asset",
            "v1",
            local.to_str().unwrap(),
            "--require-attestation",
        ])
        .failure();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["verified"], 1);
    assert_eq!(report["publisher_proof"]["status"], "unsigned");
    assert_eq!(report["integrity"], "verified");
}

#[tokio::test]
async fn trust_file_is_required_to_be_explicit_and_valid() {
    let fixture = verify_fixture().await;
    fixture.mount_release(vec![]).await;
    let bad = fixture.home.path().join("bad.toml");
    std::fs::write(&bad, "version = 2\n").unwrap();
    let output = fixture
        .verify(&[
            "release",
            "verify",
            "v1",
            "--require-attestation",
            "--trust-file",
            bad.to_str().unwrap(),
        ])
        .failure();
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(
        stderr.contains("unsupported trust file version"),
        "{stderr}"
    );
    // --trust-file without an attestation check is a usage error.
    let usage = fixture
        .verify(&[
            "release",
            "verify",
            "v1",
            "--trust-file",
            bad.to_str().unwrap(),
        ])
        .code(2);
    assert!(String::from_utf8_lossy(&usage.get_output().stderr).contains("--trust-file"));
    let _ = Path::new("unused");
    let _ = Duration::from_secs(1);
}
