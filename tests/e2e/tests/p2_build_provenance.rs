//! Real CI upload, Release association and client verification against an
//! isolated, build-identified IronForge with an explicitly trusted test key.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use assert_cmd::Command as Ifg;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

const WORKFLOW: &str = ".gitea/workflows/provenance.yml";
const CONTENT: &[u8] = b"CI OUTPUT\n";
const WORKFLOW_CONTENT: &str = r#"
name: Build provenance fixture
on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: sh build-provenance.sh
"#;
const BUILD_SCRIPT: &str = r#"set -eu
tr '[:lower:]' '[:upper:]' < source.txt > bundle.bin
if [ "${PROVENANCE_MODE:-ok}" = fail ]; then
  printf 'failed attempt output\n' > bundle.bin
fi
token=$(curl -fsS --oauth2-bearer "$CI_JOB_TOKEN" "$CI_OIDC_TOKEN_URL?audience=ironforge:artifact-upload:v1" | sed -n 's/.*"value":"\([^"]*\)".*/\1/p')
test -n "$token"
endpoint="${CI_OIDC_TOKEN_URL%/oidc/token}/provenance/artifacts"
upload() {
  curl -sS --oauth2-bearer "$token" -H 'X-Artifact-Name: bundle.bin' -H 'Content-Type: application/octet-stream' --data-binary "@$1" "$endpoint"
}
first=$(upload bundle.bin)
echo "$first" | grep -Eq '^\{"id":[0-9]+\}$'
test "$(upload bundle.bin)" = "$first"
echo 'different bytes' > other.bin
denied=$(curl -sS -o /dev/null -w '%{http_code}' --oauth2-bearer "$token" -H 'X-Artifact-Name: bundle.bin' --data-binary @other.bin "$endpoint")
test "$denied" = 409
case "${PROVENANCE_MODE:-ok}" in
  fail) exit 9 ;;
  wait) sleep 120 ;;
esac
"#;

struct Harness {
    root: TempDir,
    binary: PathBuf,
    url: String,
    user: String,
    pat: String,
    client: Client,
    session: Client,
}

fn client(url: &str, token: Option<&str>) -> Client {
    let mut builder = Client::builder(url).timeout(Duration::from_secs(25));
    if let Some(token) = token {
        builder = builder.token(Secret::new(token));
    }
    builder.build().unwrap()
}

async fn register(url: &str, username: &str) -> (Client, String) {
    let payload = json!({
        "username": username,
        "email": format!("{username}@example.invalid"),
        "password": format!("Tmp-Ifg-9!{}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()),
    });
    let response = client(url, None)
        .raw(Method::POST, "users/register", Some(&payload))
        .await
        .expect("register temporary user");
    let registration: Value = serde_json::from_slice(&response).unwrap();
    let user = client(url, registration["token"].as_str());
    let response = user
        .raw(
            Method::POST,
            "users/tokens",
            Some(&json!({"name":"test","scopes":"repo,user"})),
        )
        .await
        .expect("create temporary PAT");
    let pat = serde_json::from_slice::<Value>(&response).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    (user, pat)
}

impl Harness {
    async fn new() -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("temporary loopback server URL required");
        let binary =
            PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("built ifg required"));
        assert!(
            binary.is_absolute() && binary.is_file(),
            "absolute ifg binary required"
        );
        assert!(
            url.starts_with("http://127.0.0.1:")
                && url["http://127.0.0.1:".len()..].parse::<u16>().is_ok(),
            "E2E requires an explicit loopback port"
        );
        assert!(
            std::env::var_os("IFG_E2E_PAT").is_none(),
            "clear IFG_E2E_PAT"
        );
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_micros();
        let user = format!("provenance-{:010}", stamp % 10_000_000_000);
        let (session, pat) = register(&url, &user).await;
        let harness = Self {
            root: TempDir::new().unwrap(),
            binary,
            client: client(&url, Some(&pat)),
            session,
            url,
            user,
            pat,
        };
        harness.check_build().await;
        harness
    }

    async fn check_build(&self) {
        let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("clean server commit required");
        assert_eq!(expected.len(), 40);
        let info = self.session.capabilities().await.unwrap();
        assert_eq!(info["build_commit"], expected);
        assert_eq!(info["build_dirty"], false);
        eprintln!("build_commit={expected} build_dirty=false");
    }

    fn server_container(&self) -> Option<String> {
        let container = std::env::var("IFG_E2E_PROVENANCE_CONTAINER").ok()?;
        let label = Command::new("docker")
            .args([
                "inspect",
                "--format",
                "{{index .Config.Labels \"ifg.test\"}}",
                &container,
            ])
            .output()
            .unwrap();
        assert!(label.status.success());
        assert_eq!(
            String::from_utf8_lossy(&label.stdout).trim(),
            "build-provenance-d"
        );
        let port = self.url.rsplit(':').next().unwrap();
        let binding = Command::new("docker")
            .args(["port", &container, &format!("{port}/tcp")])
            .output()
            .unwrap();
        assert!(binding.status.success());
        assert_eq!(
            String::from_utf8_lossy(&binding.stdout).trim(),
            format!("127.0.0.1:{port}")
        );
        Some(container)
    }

    async fn restart(&self, container: &str) {
        assert!(Command::new("docker")
            .args(["restart", container])
            .stdout(Stdio::null())
            .status()
            .unwrap()
            .success());
        for _ in 0..30 {
            if self.client.health().await.is_ok() {
                self.check_build().await;
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        panic!("isolated container did not restart");
    }

    fn rotate(&self, container: &str, test_key: &str) {
        let mut command = Command::new("docker").args([
            "exec", "-i", container, "sh", "-c",
            r#"set -eu; umask 077; tmp=$(mktemp /data/config/build-key.XXXXXX); cat > "$tmp"; mv "$tmp" "$IRONFORGE_BUILD_PROVENANCE_SIGNING_KEY_FILE""#,
        ]).stdin(Stdio::piped()).spawn().unwrap();
        command
            .stdin
            .take()
            .unwrap()
            .write_all(&std::fs::read(test_key).unwrap())
            .unwrap();
        assert!(command.wait().unwrap().success());
    }

    fn ifg(&self) -> Ifg {
        let mut command = Ifg::new(&self.binary);
        command
            .current_dir(self.root.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &self.pat)
            .env("XDG_CONFIG_HOME", self.root.path())
            .env("IRONFORGE_CONFIG_DIR", self.root.path())
            .args(["--no-input", "--no-color"])
            .timeout(Duration::from_secs(95));
        command
    }

    fn run(&self, args: &[&str]) {
        self.execute(args, false, true);
    }

    fn json(&self, args: &[&str], success: bool) -> Value {
        let result = self.execute(args, true, success);
        serde_json::from_slice(&result.stdout).expect("CLI returned structured report")
    }

    fn execute(&self, args: &[&str], json: bool, success: bool) -> Output {
        let mut command = self.ifg();
        if json {
            command.arg("--json");
        }
        let result = command.args(args).output().expect("ifg is executable");
        assert_eq!(
            result.status.success(),
            success,
            "ifg {args:?}: {}",
            String::from_utf8_lossy(&result.stderr).replace(&self.pat, "[redacted]")
        );
        result
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", self.url),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.pat),
            )
            .env("GIT_AUTHOR_NAME", "ifg-e2e")
            .env("GIT_COMMITTER_NAME", "ifg-e2e")
            .env("GIT_AUTHOR_EMAIL", "ifg-e2e@example.invalid")
            .env("GIT_COMMITTER_EMAIL", "ifg-e2e@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).replace(&self.pat, "[redacted]")
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn seed(&self, name: &str, org: Option<&str>) -> (String, String, PathBuf) {
        let mut args = vec!["repo", "create", name, "--private", "--init"];
        if let Some(org) = org {
            args.extend(["--org", org]);
        }
        self.run(&args);
        let repo = format!("{}/{name}", org.unwrap_or(&self.user));
        let remote = format!("{}/git/{repo}.git", self.url);
        self.git(self.root.path(), &["clone", &remote, name]);
        let checkout = self.root.path().join(name);
        std::fs::create_dir_all(checkout.join(".gitea/workflows")).unwrap();
        std::fs::write(checkout.join(WORKFLOW), WORKFLOW_CONTENT).unwrap();
        std::fs::write(checkout.join("build-provenance.sh"), BUILD_SCRIPT).unwrap();
        std::fs::write(checkout.join("source.txt"), b"ci output\n").unwrap();
        self.git(&checkout, &["add", "."]);
        self.git(&checkout, &["commit", "-m", "Test artifact workflow"]);
        self.git(&checkout, &["tag", "v1"]);
        self.git(&checkout, &["push", "origin", "main", "refs/tags/v1"]);
        let sha = self.git(&checkout, &["rev-parse", "HEAD"]);
        (repo, sha, checkout)
    }

    fn dispatch(&self, repo: &str) -> String {
        self.json(
            &[
                "-R",
                repo,
                "workflow",
                "run",
                WORKFLOW,
                "--ref",
                "refs/heads/main",
            ],
            true,
        )["id"]
            .as_i64()
            .unwrap()
            .to_string()
    }

    fn wait(&self, repo: &str, id: &str, success: bool) {
        self.execute(
            &["-R", repo, "ci", "wait", id, "--timeout", "80"],
            false,
            success,
        );
    }

    fn artifacts(&self, repo: &str, id: &str) -> Vec<Value> {
        self.json(&["-R", repo, "ci", "artifacts", id], true)
            .as_array()
            .unwrap()
            .clone()
    }

    fn verify(&self, repo: &str, trust: &str, success: bool) -> Value {
        self.json(
            &[
                "-R",
                repo,
                "release",
                "verify",
                "--require-provenance",
                "--provenance-trust-file",
                trust,
            ],
            success,
        )
    }
}

#[tokio::test]
#[ignore = "needs the D-group isolated server, signing key and real CI runner"]
async fn real_artifacts_attempts_release_and_verification() {
    let h = Harness::new().await;
    // Start with an inherited organization variable. The retry overrides
    // it at repository scope and must only attest the successful attempt.
    let org = format!("build-{}", h.user);
    h.session
        .raw(
            Method::POST,
            "orgs",
            Some(&json!({"name":org,"visibility":"private"})),
        )
        .await
        .unwrap();
    let (repo, sha, checkout) = h.seed("provenance-source", Some(&org));
    let name = "provenance-source";
    let api = h.client.build_provenance(&org, name);
    let releases = h.client.releases(&org, name);
    let trust =
        std::env::var("IFG_E2E_PROVENANCE_TRUST_FILE").expect("isolated trust file required");
    assert!(api.capability().await.unwrap().signing_enabled);

    h.run(&[
        "variable",
        "set",
        "PROVENANCE_MODE",
        "fail",
        "--org",
        &org,
        "--visibility",
        "private",
    ]);
    let pipeline = h.dispatch(&repo);
    h.wait(&repo, &pipeline, false);
    let failed_run = h.artifacts(&repo, &pipeline);
    assert_eq!(failed_run.len(), 1);
    let failed_id = failed_run[0]["id"].as_i64().unwrap();
    assert_ne!(api.artifact(failed_id).await.unwrap()["status"], "eligible");

    h.run(&["-R", &repo, "variable", "set", "PROVENANCE_MODE", "ok"]);
    h.run(&[
        "-R",
        &repo,
        "ci",
        "retry",
        &pipeline,
        "--job",
        "provenance/build",
    ]);
    h.wait(&repo, &pipeline, true);
    let artifacts = h.artifacts(&repo, &pipeline);
    assert_eq!(artifacts.len(), 2);
    let built = artifacts
        .iter()
        .find(|artifact| artifact["attempt"] == 2)
        .unwrap();
    let artifact_id = built["id"].as_i64().unwrap();
    assert_ne!(artifact_id, failed_id);
    assert_eq!(built["name"], failed_run[0]["name"]);
    let artifact_selector = artifact_id.to_string();
    let source = h.json(
        &[
            "-R",
            &repo,
            "ci",
            "artifact",
            "provenance",
            &artifact_selector,
        ],
        true,
    );
    assert_eq!(source["status"], "eligible");
    let failed_source = api.artifact(failed_id).await.unwrap();
    assert_ne!(failed_source["status"], "eligible");
    assert_ne!(failed_source["sha256"], source["sha256"]);

    let directory = h.root.path().join("downloaded");
    h.run(&[
        "-R",
        &repo,
        "ci",
        "download",
        &pipeline,
        &artifact_selector,
        "--dir",
        directory.to_str().unwrap(),
    ]);
    let downloaded = directory.join("bundle.bin");
    assert_eq!(std::fs::read(&downloaded).unwrap(), CONTENT);
    let release = h.json(
        &[
            "-R",
            &repo,
            "release",
            "create",
            "v1",
            "--verify-tag",
            "--target",
            &sha,
        ],
        true,
    );
    let release_id = release["id"].as_i64().unwrap();
    let different = h.root.path().join("bundle.bin");
    std::fs::write(&different, b"CI OTHER!\n").unwrap();
    let manual = releases
        .upload_file(release_id, &different, "application/octet-stream")
        .await
        .unwrap();
    assert_eq!(
        api.bind(release_id, manual.id, artifact_id)
            .await
            .unwrap_err()
            .status(),
        Some(409)
    );
    releases.delete_asset(manual.id).await.unwrap();
    let asset = releases
        .upload_file(release_id, &downloaded, "application/octet-stream")
        .await
        .unwrap();
    assert_eq!(api.asset(asset.id).await.unwrap().status, "not_attested");
    assert_eq!(
        h.verify(&repo, &trust, false)["build_provenance"]["status"],
        "not_attested"
    );
    assert_eq!(
        api.bind(release_id, asset.id, failed_id)
            .await
            .unwrap_err()
            .status(),
        Some(409)
    );

    let (_, outsider) = register(&h.url, &format!("{}-other", h.user)).await;
    let outsider = client(&h.url, Some(&outsider));
    assert_eq!(
        outsider
            .build_provenance(&org, name)
            .bind(release_id, asset.id, artifact_id)
            .await
            .unwrap_err()
            .status(),
        Some(403)
    );

    // Two requests for the exact same association must return the same proof.
    let (first, second) = tokio::join!(
        api.bind(release_id, asset.id, artifact_id),
        api.bind(release_id, asset.id, artifact_id)
    );
    assert_eq!(first.unwrap(), second.unwrap());
    let asset_selector = asset.id.to_string();
    h.json(
        &[
            "-R",
            &repo,
            "release",
            "bind-provenance",
            "v1",
            "--asset-id",
            &asset_selector,
            "--artifact-id",
            &artifact_selector,
        ],
        true,
    );
    let report = h.verify(&repo, &trust, true);
    let source = &report["build_provenance"]["assets"][0]["source"];
    assert_eq!(source["attempt"], 2);
    assert_eq!(source["workflow_path"], WORKFLOW);
    assert_eq!(source["commit_sha"], sha);
    assert_eq!(source["workflow_commit"], sha);
    assert_eq!(source["artifact_id"], artifact_id);
    if let Ok(expected) = std::env::var("IFG_E2E_PROVENANCE_RUNNER") {
        assert_eq!(
            source["runner_id"].as_i64().is_some(),
            expected == "external"
        );
    }
    assert_eq!(report["publisher_trust"], "unverified");

    let container = h.server_container();
    if let Some(container) = container
        .as_deref()
        .filter(|_| std::env::var("IFG_E2E_PROVENANCE_RUNNER").as_deref() != Ok("external"))
    {
        h.restart(container).await;
        assert_eq!(
            h.verify(&repo, &trust, true)["build_provenance"]["status"],
            "verified"
        );
        if let Ok(key) = std::env::var("IFG_E2E_PROVENANCE_ROTATION_KEY_FILE") {
            let overlap = std::env::var("IFG_E2E_PROVENANCE_OVERLAP_TRUST_FILE")
                .expect("overlapping trust config for both test keys");
            h.rotate(container, &key);
            let rotation = directory.join("second.bin");
            std::fs::copy(&downloaded, &rotation).unwrap();
            let rotated = releases
                .upload_file(release_id, &rotation, "application/octet-stream")
                .await
                .unwrap();
            let original = api.asset(asset.id).await.unwrap().proof.unwrap();
            let fresh = api.bind(release_id, rotated.id, artifact_id).await.unwrap();
            assert_ne!(fresh["proof"]["key_id"], original.key_id);
            assert_eq!(
                h.verify(&repo, &trust, false)["build_provenance"]["status"],
                "untrusted"
            );
            assert_eq!(
                h.verify(&repo, &overlap, true)["build_provenance"]["status"],
                "verified"
            );
            std::fs::write(&rotation, b"replacement bytes").unwrap();
            h.run(&[
                "-R",
                &repo,
                "release",
                "upload",
                "v1",
                "--clobber",
                rotation.to_str().unwrap(),
            ]);
            let replacement = releases
                .assets(release_id)
                .await
                .unwrap()
                .into_iter()
                .find(|asset| asset.filename == "second.bin")
                .unwrap();
            assert_ne!(replacement.id, rotated.id);
            assert_eq!(api.asset(rotated.id).await.unwrap_err().status(), Some(404));
            assert_eq!(
                api.asset(replacement.id).await.unwrap().status,
                "not_attested"
            );
            releases.delete_asset(replacement.id).await.unwrap();
        }
    }

    // A different repository with an identically named artifact stays out of scope.
    let (other, _, _) = h.seed("other-source", None);
    let other_run = h.dispatch(&other);
    h.wait(&other, &other_run, true);
    let other_id = h.artifacts(&other, &other_run)[0]["id"].as_i64().unwrap();
    assert_eq!(
        api.bind(release_id, asset.id, other_id)
            .await
            .unwrap_err()
            .status(),
        Some(404)
    );

    h.run(&["-R", &other, "variable", "set", "PROVENANCE_MODE", "wait"]);
    let canceled = h.dispatch(&other);
    let mut canceled_id = None;
    for _ in 0..40 {
        if let Some(artifact) = h.artifacts(&other, &canceled).first() {
            canceled_id = artifact["id"].as_i64();
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let canceled_id = canceled_id.expect("canceled workflow uploaded its artifact while running");
    h.run(&["-R", &other, "ci", "cancel", &canceled]);
    h.wait(&other, &canceled, false);
    assert_ne!(
        h.client
            .build_provenance(&h.user, "other-source")
            .artifact(canceled_id)
            .await
            .unwrap()["status"],
        "eligible"
    );

    let local = h.root.path().join("release-local.bin");
    h.run(&[
        "-R",
        &repo,
        "release",
        "download",
        "v1",
        "--asset-id",
        &asset_selector,
        "--output",
        local.to_str().unwrap(),
    ]);
    assert_eq!(std::fs::read(&local).unwrap(), CONTENT);
    let verify_local = [
        "-R",
        &repo,
        "release",
        "verify-asset",
        "--tag",
        "v1",
        "--asset-id",
        &asset_selector,
        "--require-provenance",
        "--provenance-trust-file",
        &trust,
        local.to_str().unwrap(),
    ];
    assert_eq!(
        h.json(&verify_local, true)["build_provenance"]["status"],
        "verified"
    );
    std::fs::write(&local, b"CI MODIFIED\n").unwrap();
    assert_eq!(
        h.json(&verify_local, false)["build_provenance"]["status"],
        "content_mismatch"
    );

    // Release bytes intentionally survive normal deletion/expiry of CI artifacts.
    h.run(&[
        "-R",
        &repo,
        "ci",
        "artifact",
        "delete",
        &pipeline,
        &artifact_selector,
        "--yes",
    ]);
    assert_eq!(
        h.verify(&repo, &trust, true)["build_provenance"]["status"],
        "verified"
    );

    if let Some(container) = container {
        h.git(
            &checkout,
            &["tag", "-a", "-f", "v1", "-m", "replacement tag object"],
        );
        h.git(
            &checkout,
            &[
                "push",
                "origin",
                "refs/tags/v1:refs/tags/provenance-fixture",
            ],
        );
        let moved = h.git(&checkout, &["rev-parse", "refs/tags/v1"]);
        // Git transport and the REST API protect attached Release tags.
        // Change this ref only inside the explicitly labeled disposable repo
        // to simulate a historical tag move on the server.
        assert!(Command::new("docker")
            .args([
                "exec",
                &container,
                "git",
                "--git-dir",
                &format!("/data/repos/{repo}.git"),
                "update-ref",
                "refs/tags/v1",
                &moved,
                &sha,
            ])
            .status()
            .unwrap()
            .success());
        assert_eq!(
            h.verify(&repo, &trust, false)["build_provenance"]["status"],
            "stale"
        );
    }
}
