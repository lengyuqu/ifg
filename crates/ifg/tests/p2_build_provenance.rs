use assert_cmd::{assert::Assert, Command};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REPO_PATH: &str = "/api/v1/repos/alice/demo";
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const CONTENT: &[u8] = b"fixture compiled by a CI job";

struct Fixture {
    server: MockServer,
    home: TempDir,
}

impl Fixture {
    async fn start(capability: bool) -> Self {
        let fixture = Self {
            server: MockServer::start().await,
            home: TempDir::new().unwrap(),
        };
        if capability {
            fixture
                .get(
                    "/build-provenance",
                    json!({"version":1,"signing_enabled":true}),
                )
                .await;
        }
        fixture
            .get(
                "/releases/tags/v1",
                json!({
                    "id":5,"repo_id":7,"tag_name":"v1","target_commitish":SHA,
                    "title":"v1","is_draft":false,"is_prerelease":false,"author_id":1,
                }),
            )
            .await;
        fixture
            .get(
                "/git/tags/v1",
                json!({
                    "tag":"v1","commit_sha":SHA,"object_sha":SHA,"annotated":false,
                }),
            )
            .await;
        fixture
            .get(
                "/releases/5/assets",
                json!([{
                    "id":8,"release_id":5,"filename":"bundle.bin","size":CONTENT.len(),
                    "sha256":format!("{:x}", Sha256::digest(CONTENT)),
                    "content_type":"application/octet-stream","download_count":0,
                }]),
            )
            .await;
        fixture
    }

    async fn get(&self, suffix: &str, value: Value) {
        Mock::given(method("GET"))
            .and(path(format!("{REPO_PATH}{suffix}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(value))
            .mount(&self.server)
            .await;
    }

    fn trust(&self, keys: &[&SigningKey]) -> String {
        let mut file = String::from("version = 1\n");
        for key in keys {
            file.push_str(&format!(
                "[[signer]]\nissuer = \"{}\"\npublic_key = \"{}\"\n",
                self.server.uri(),
                STANDARD.encode(key.verifying_key().as_bytes())
            ));
        }
        let destination = self.home.path().join("build-trust.toml");
        std::fs::write(&destination, file).unwrap();
        destination.to_string_lossy().into_owned()
    }

    fn envelope(&self, key: &SigningKey, tag_object: &str) -> Value {
        let statement = json!({
            "schema":"ironforge.build-provenance.v1","issuer":self.server.uri(),
            "repo_id":7,"repository":"alice/demo","workflow_path":".gitea/workflows/build.yml",
            "workflow_commit":SHA,"pipeline_id":9,"attempt":2,"job_id":10,
            "commit_sha":SHA,"ref_name":"refs/heads/main",
            "artifact_id":11,"artifact_name":"build.bin","size":CONTENT.len(),
            "sha256":format!("{:x}", Sha256::digest(CONTENT)),"issued_at":1_800_000_000,
            "release_id":5,"release_tag":"v1","tag_object_sha":tag_object,
            "asset_id":8,"asset_name":"bundle.bin",
        })
        .to_string();
        let signature = key.sign(format!("ironforge.build-provenance.v1\n{statement}").as_bytes());
        json!({"status":"current","proof":{
            "algorithm":"ed25519","key_id":format!("{:x}", Sha256::digest(key.verifying_key().as_bytes())),
            "statement":statement,"signature":STANDARD.encode(signature.to_bytes()),
        }})
    }

    fn run(&self, args: &[&str]) -> Assert {
        Command::cargo_bin("ifg")
            .unwrap()
            .env("IRONFORGE_URL", self.server.uri())
            .env("IRONFORGE_PAT", "ifp_test")
            .env("XDG_CONFIG_HOME", self.home.path())
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .args(["--no-input", "--no-color", "-R", "alice/demo"])
            .args(args)
            .assert()
    }
}

fn output(command: &Assert) -> Value {
    serde_json::from_slice(&command.get_output().stdout).unwrap()
}

#[tokio::test]
async fn local_proof_checks_actual_bytes_and_supports_overlapping_keys() {
    let fixture = Fixture::start(true).await;
    let old_key = SigningKey::from_bytes(&[23; 32]);
    let new_key = SigningKey::from_bytes(&[34; 32]);
    fixture
        .get(
            "/releases/assets/8/provenance",
            fixture.envelope(&old_key, SHA),
        )
        .await;
    let file = fixture.home.path().join("bundle.bin");
    std::fs::write(&file, CONTENT).unwrap();
    let file = file.to_str().unwrap();
    let trust = fixture.trust(&[&old_key, &new_key]);
    let args = [
        "--jsonl",
        "--fields",
        "build_provenance.status,signature_validity",
        "release",
        "verify-asset",
        "--tag",
        "v1",
        "--require-provenance",
        "--provenance-trust-file",
        &trust,
        file,
    ];
    let report = output(&fixture.run(&args).success());
    assert_eq!(report["build_provenance"]["status"], "verified");
    assert_eq!(report["signature_validity"], "not_checked");
    fixture.trust(&[&new_key]);
    assert_eq!(
        output(&fixture.run(&args).failure())["build_provenance"]["status"],
        "untrusted"
    );
    fixture.trust(&[&old_key]);
    std::fs::write(file, b"changed local bytes").unwrap();
    assert_eq!(
        output(&fixture.run(&args).failure())["build_provenance"]["status"],
        "content_mismatch"
    );
}

#[tokio::test]
async fn remote_strict_mode_reads_download_and_requires_local_trust() {
    let fixture = Fixture::start(true).await;
    let key = SigningKey::from_bytes(&[39; 32]);
    fixture
        .get("/releases/assets/8/provenance", fixture.envelope(&key, SHA))
        .await;
    let report = output(
        &fixture
            .run(&["--json", "release", "verify", "v1", "--require-provenance"])
            .failure(),
    );
    assert_eq!(report["build_provenance"]["status"], "untrusted");
    Mock::given(method("GET"))
        .and(path(format!("{REPO_PATH}/releases/assets/8/download")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(CONTENT))
        .expect(1)
        .mount(&fixture.server)
        .await;
    let trust = fixture.trust(&[&key]);
    let report = output(
        &fixture
            .run(&[
                "--json",
                "release",
                "verify",
                "v1",
                "--require-provenance",
                "--provenance-trust-file",
                &trust,
            ])
            .success(),
    );
    assert_eq!(report["build_provenance"]["status"], "verified");
    assert_eq!(
        report["build_provenance"]["assets"][0]["source"]["attempt"],
        2
    );
}

#[tokio::test]
async fn a_signed_binding_to_an_earlier_tag_object_is_stale() {
    let fixture = Fixture::start(true).await;
    let key = SigningKey::from_bytes(&[54; 32]);
    fixture
        .get(
            "/releases/assets/8/provenance",
            fixture.envelope(&key, &"a".repeat(40)),
        )
        .await;
    let trust = fixture.trust(&[&key]);
    let report = output(
        &fixture
            .run(&[
                "--json",
                "release",
                "verify",
                "v1",
                "--require-provenance",
                "--provenance-trust-file",
                &trust,
            ])
            .failure(),
    );
    assert_eq!(report["build_provenance"]["status"], "stale");
}

#[tokio::test]
async fn old_server_refuses_strict_verification_and_binding_before_put() {
    let fixture = Fixture::start(false).await;
    Mock::given(method("PUT"))
        .and(path(format!("{REPO_PATH}/releases/assets/8/provenance")))
        .respond_with(ResponseTemplate::new(405))
        .expect(0)
        .mount(&fixture.server)
        .await;
    let report = output(
        &fixture
            .run(&["--json", "release", "verify", "v1", "--require-provenance"])
            .failure(),
    );
    assert_eq!(report["build_provenance"]["status"], "unsupported");
    fixture
        .run(&[
            "release",
            "bind-provenance",
            "v1",
            "--asset-id",
            "8",
            "--artifact-id",
            "11",
        ])
        .failure();
}

#[tokio::test]
async fn bind_sends_explicit_ids_and_preserves_permission_denial() {
    let fixture = Fixture::start(true).await;
    Mock::given(method("PUT"))
        .and(path(format!("{REPO_PATH}/releases/assets/8/provenance")))
        .and(body_json(json!({"release_id":5,"artifact_id":11})))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error":{"code":"FORBIDDEN","message":"access denied"},
        })))
        .expect(1)
        .mount(&fixture.server)
        .await;
    fixture
        .run(&[
            "--json",
            "release",
            "bind-provenance",
            "v1",
            "--asset-id",
            "8",
            "--artifact-id",
            "11",
        ])
        .code(4);
}

#[tokio::test]
async fn publisher_and_build_signatures_use_independent_trust() {
    let fixture = Fixture::start(true).await;
    let build = SigningKey::from_bytes(&[64; 32]);
    let publisher = SigningKey::from_bytes(&[47; 32]);
    fixture
        .get(
            "/releases/assets/8/provenance",
            fixture.envelope(&build, SHA),
        )
        .await;
    let manifest = output(
        &fixture
            .run(&["--json", "release", "manifest", "v1"])
            .success(),
    );
    let tbs = STANDARD
        .decode(manifest["signing_input_base64"].as_str().unwrap())
        .unwrap();
    let publisher_key = STANDARD.encode(publisher.verifying_key().as_bytes());
    fixture
        .get(
            "/releases/5/attestations",
            json!({"attestations":[{
                "id":17, "manifest_sha256":format!("{:x}", Sha256::digest(&tbs)),
                "manifest":manifest["manifest"], "algorithm":"ed25519", "public_key":publisher_key,
                "signature":STANDARD.encode(publisher.sign(&tbs).to_bytes()), "current":true,
            }]}),
        )
        .await;
    let publisher_trust = fixture.home.path().join("publisher.toml");
    let write_publisher_trust = |key: &str| {
        std::fs::write(
            &publisher_trust,
            format!("version = 1\n[[publisher]]\nname = \"test\"\npublic_key = \"{key}\"\n",),
        )
        .unwrap();
    };
    write_publisher_trust(&publisher_key);
    let file = fixture.home.path().join("bundle.bin");
    std::fs::write(&file, CONTENT).unwrap();
    let trust = fixture.trust(&[&build]);
    let args = [
        "--json",
        "release",
        "verify-asset",
        "--tag",
        "v1",
        "--require-provenance",
        "--provenance-trust-file",
        &trust,
        "--require-attestation",
        "--trust-file",
        publisher_trust.to_str().unwrap(),
        file.to_str().unwrap(),
    ];
    let report = output(&fixture.run(&args).success());
    assert_eq!(report["build_provenance"]["status"], "verified");
    assert_eq!(report["publisher_trust"], "trusted");
    fixture.trust(&[&publisher]);
    let report = output(&fixture.run(&args).failure());
    assert_eq!(report["build_provenance"]["status"], "untrusted");
    assert_eq!(report["publisher_trust"], "trusted");
    fixture.trust(&[&build]);
    write_publisher_trust(&STANDARD.encode(build.verifying_key().as_bytes()));
    let report = output(&fixture.run(&args).failure());
    assert_eq!(report["build_provenance"]["status"], "verified");
    assert_eq!(report["publisher_trust"], "untrusted");
}
