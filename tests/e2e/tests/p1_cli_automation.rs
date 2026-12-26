//! Exercise automation commands with the real ifg binary and a disposable
//! IronForge server. Run the suite with both embedded and external runners.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Fixture {
    root: TempDir,
    ifg: PathBuf,
    url: String,
    repo: String,
    token: Secret,
    client: Client,
}

impl Fixture {
    async fn new() -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("isolated loopback instance");
        let port = url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|port| port.parse::<u16>().ok())
            .expect("explicit loopback port");
        assert_ne!(port, 0);
        assert!(std::env::var_os("IFG_E2E_PAT").is_none());
        let ifg = PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("built ifg binary"));
        assert!(ifg.is_absolute() && ifg.is_file());
        let anonymous = Client::builder(&url).build().unwrap();
        let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("clean server commit");
        assert_eq!(expected.len(), 40);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let username = format!("automation-{nonce:x}");
        let registration: Value = anonymous
            .send(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username": username,
                    "email": format!("{username}@ifg.invalid"),
                    "password": format!("Zq7!Disposable-{:x}", nonce.rotate_left(41)),
                })),
            )
            .await
            .expect("register temporary user");
        let session = Client::builder(&url)
            .token(Secret::new(
                registration["token"].as_str().unwrap().to_owned(),
            ))
            .build()
            .unwrap();
        let capabilities = session.capabilities().await.unwrap();
        assert_eq!(capabilities["build_commit"], expected);
        assert_eq!(capabilities["build_dirty"], false);
        eprintln!("build_commit={expected} build_dirty=false");
        let issued: Value = session
            .send(
                Method::POST,
                "users/tokens",
                Some(&json!({"name": "automation", "scopes": "repo,user"})),
            )
            .await
            .expect("create temporary PAT");
        let token = Secret::new(issued["token"].as_str().unwrap().to_owned());
        let client = Client::builder(&url).token(token.clone()).build().unwrap();
        let fixture = Self {
            root: TempDir::new().unwrap(),
            ifg,
            url,
            repo: format!("{username}/automation"),
            token,
            client,
        };
        fixture.run(
            &[
                "repo",
                "create",
                "automation",
                "--private",
                "--init",
                "--default-branch",
                "main",
            ],
            None,
            0,
        );
        fixture.git(
            false,
            &[
                "clone",
                "-q",
                &format!("{}/git/{}.git", fixture.url, fixture.repo),
                "repo",
            ],
        );
        fixture
    }

    fn isolated(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(self.root.path())
            .env_clear()
            .env("HOME", self.root.path())
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
        command
    }

    fn run(&self, args: &[&str], stdin: Option<&str>, expected: i32) -> Output {
        let mut child = self
            .isolated(&self.ifg)
            .env("IRONFORGE_CONFIG_DIR", self.root.path().join("config"))
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", self.token.expose())
            .args(["--no-input", "-R", &self.repo])
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("execute the worktree ifg");
        if let Some(stdin) = stdin {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(stdin.as_bytes())
                .unwrap();
        }
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).replace(self.token.expose(), "***");
        assert_eq!(
            output.status.code(),
            Some(expected),
            "ifg {args:?}: {stderr}"
        );
        output
    }

    fn json(&self, args: &[&str], stdin: Option<&str>, expected: i32) -> Value {
        let output = self.run(&[&["--json"][..], args].concat(), stdin, expected);
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn git(&self, in_repo: bool, args: &[&str]) -> String {
        let mut command = self.isolated("git");
        if in_repo {
            command.current_dir(self.root.path().join("repo"));
        }
        let output = command
            .args(args)
            .envs([
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_AUTHOR_NAME", "ifg-e2e"),
                ("GIT_AUTHOR_EMAIL", "ifg-e2e@ifg.invalid"),
                ("GIT_COMMITTER_NAME", "ifg-e2e"),
                ("GIT_COMMITTER_EMAIL", "ifg-e2e@ifg.invalid"),
            ])
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", self.url),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.token.expose()),
            )
            .output()
            .expect("git");
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn push(&self, file: &str, content: &str) -> String {
        let path = self.root.path().join("repo").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
        self.git(true, &["add", file]);
        self.git(true, &["commit", "-m", "Test automation"]);
        self.git(true, &["push", "-q", "origin", "main"]);
        self.git(true, &["rev-parse", "HEAD"])
    }

    async fn find_run(&self, commit: &str) -> String {
        for _ in 0..80 {
            let runs = self.json(&["ci", "runs", "--commit", commit], None, 0);
            if let Some(id) = runs[0]["id"].as_i64() {
                return id.to_string();
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("pushed commit did not schedule a run");
    }

    async fn cleanup(&self) {
        self.client
            .raw(Method::DELETE, &format!("repos/{}", self.repo), None)
            .await
            .unwrap();
    }
}

fn job<'a>(detail: &'a Value, name: &str) -> &'a Value {
    detail["stages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|stage| stage["jobs"].as_array().unwrap())
        .find(|job| job["name"] == name)
        .unwrap()
}

fn token_and_secret_are_masked(detail: &Value, runner: &str, secret: &str) {
    let log = job(detail, "inspect")["log"].as_str().unwrap();
    assert!(log.contains(&format!("[ifg-debug] runner={runner} executor=shell")));
    assert!(log.contains("outcome=exited exit_code=7"));
    assert!(log.contains("secret=***"));
    assert!(log.contains("job-token=***"));
    assert!(!log.contains(secret));
    assert!(!log.contains("eyJ"));
    assert!(!log.contains("AUTOMATION_SECRET"));
}

#[tokio::test]
#[ignore = "requires a disposable build-identified IronForge with an executing runner"]
async fn debug_attempts_script_status_and_cache_inventory() {
    let fixture = Fixture::new().await;
    let runner = std::env::var("IFG_E2E_DEBUG_RUNNER").expect("embedded, external or legacy");
    assert!(matches!(
        runner.as_str(),
        "embedded" | "external" | "legacy"
    ));
    let report = fixture.json(
        &["variable", "set", "--env-file", "-"],
        Some("BATCH_MARKER=ok\nEXPORT_TEXT='value with spaces'\n"),
        0,
    );
    assert_eq!(report["complete"], true);
    let refused = fixture.run(
        &["variable", "set", "--env-file", "-"],
        Some("UNEXPECTED=present\nUNEXPECTED=duplicate\n"),
        2,
    );
    assert!(refused.stdout.is_empty());
    fixture.run(&["variable", "get", "UNEXPECTED"], None, 8);
    let runtime_secret = format!("automation-mask-{}", fixture.repo.replace('/', "-"));
    fixture.run(
        &["secret", "set", "AUTOMATION_SECRET", "--stdin"],
        Some(&runtime_secret),
        0,
    );
    let commit = fixture.push(
        ".ironforge-ci.yml",
        r#"
stages: [cache, test]
small:
  stage: cache
  cache: { key: tiny, paths: [tiny.bin] }
  script: ["printf small > tiny.bin"]
large:
  stage: cache
  cache: { key: large, paths: [large.bin] }
  script: ["head -c 8192 /dev/urandom > large.bin"]
inspect:
  stage: test
  script:
    - set -eu
    - test "$BATCH_MARKER" = ok
    - test "$EXPORT_TEXT" = 'value with spaces'
    - 'printf "secret=%s\n" "$AUTOMATION_SECRET"'
    - 'printf "job-token=%s\n" "$CI_JOB_TOKEN"'
    - exit 7
slow:
  stage: test
  timeout_seconds: 1
  script: ["sleep 5"]
"#,
    );
    let original = fixture.find_run(&commit).await;
    fixture.run(&["ci", "wait", &original, "--timeout", "75"], None, 1);
    let selected = fixture.json(
        &["ci", "view", &original, "--job", "inspect", "--exit-status"],
        None,
        1,
    );
    assert!(selected["pipeline"].is_object());
    assert_eq!(job(&selected, "inspect")["exit_code"], 7);
    assert!(!selected.to_string().contains("[ifg-debug]"));
    let omitted = fixture.run(
        &["ci", "view", &original, "--job", "missing", "--exit-status"],
        None,
        2,
    );
    assert!(omitted.stdout.is_empty());
    fixture.run(
        &["ci", "view", &original, "--job", "small", "--exit-status"],
        None,
        0,
    );
    let inventory = fixture.json(
        &[
            "cache",
            "list",
            "--ref",
            "main",
            "--min-size",
            "1024",
            "--sort",
            "size_in_bytes",
            "--order",
            "desc",
            "--limit",
            "1",
        ],
        None,
        0,
    );
    assert_eq!(inventory.as_array().unwrap().len(), 1);
    assert_eq!(inventory[0]["ref_scope"], "exclusive");
    assert!(inventory[0]["size"].as_i64().unwrap() > 8192);

    if runner == "legacy" {
        let before = fixture.json(&["ci", "runs", "--commit", &commit], None, 0);
        let refused = fixture.run(&["ci", "retry", &original, "--debug"], None, 2);
        assert!(String::from_utf8_lossy(&refused.stderr).contains("not supported"));
        let after = fixture.json(&["ci", "runs", "--commit", &commit], None, 0);
        assert_eq!(before, after);
        fixture.cleanup().await;
        return;
    }

    let anonymous = Client::builder(&fixture.url).build().unwrap();
    let run_path = format!("repos/{}/pipelines/{original}", fixture.repo);
    let inspect_id = job(&selected, "inspect")["id"].as_i64().unwrap();
    let small_id = job(&selected, "small")["id"].as_i64().unwrap();
    for route in [
        format!("{run_path}/retry-debug"),
        format!("{run_path}/jobs/{inspect_id}/rerun-debug"),
    ] {
        let error = anonymous.raw(Method::POST, &route, None).await.unwrap_err();
        assert_eq!(error.status(), Some(401));
    }
    let error = fixture
        .client
        .raw(
            Method::POST,
            &format!("{run_path}/jobs/{small_id}/rerun-debug"),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(400));
    let unchanged = fixture.json(&["ci", "view", &original], None, 0);
    assert_eq!(unchanged["pipeline"]["attempt"], 1);

    let debug = fixture.json(&["ci", "retry", &original, "--debug"], None, 0);
    let fresh = debug["id"].as_i64().unwrap().to_string();
    assert_ne!(original, fresh);
    assert_eq!(debug["debug"], true);
    fixture.run(&["ci", "wait", &fresh, "--timeout", "75"], None, 1);
    let new = fixture.json(&["ci", "view", &fresh, "--exit-status"], None, 1);
    assert_eq!(new["pipeline"]["attempt"], 2);
    assert_eq!(new["pipeline"]["attempt_source"]["debug"], true);
    token_and_secret_are_masked(&new, &runner, &runtime_secret);
    assert!(new.to_string().contains("outcome=timed_out"));
    let old = fixture.json(&["ci", "view", &fresh, "--attempt", "1"], None, 0);
    assert_eq!(old["pipeline"]["id"], selected["pipeline"]["id"]);
    assert!(!old.to_string().contains("[ifg-debug]"));

    let single = fixture.json(
        &["ci", "retry", &original, "--job", "inspect", "--debug"],
        None,
        0,
    );
    assert_eq!(single["debug"], true);
    fixture.run(&["ci", "wait", &original, "--timeout", "75"], None, 1);
    let rerun = fixture.json(&["ci", "view", &original], None, 0);
    assert_eq!(rerun["pipeline"]["attempt_source"]["kind"], "job_rerun");
    token_and_secret_are_masked(&rerun, &runner, &runtime_secret);
    let batch = fixture.json(&["ci", "retry", &original, "--failed", "--debug"], None, 0);
    assert_eq!(batch["complete"], true);
    assert_eq!(batch["succeeded"].as_array().unwrap().len(), 2);
    fixture.run(&["ci", "wait", &original, "--timeout", "75"], None, 1);
    let after_batch = fixture.json(&["ci", "view", &original], None, 0);
    assert_eq!(after_batch["pipeline"]["attempt"], 4);
    token_and_secret_are_masked(&after_batch, &runner, &runtime_secret);
    fixture.run(&["ci", "retry", &original, "--job", "inspect"], None, 0);
    fixture.run(&["ci", "wait", &original, "--timeout", "75"], None, 1);
    let ordinary = fixture.json(&["ci", "view", &original], None, 0);
    assert_ne!(ordinary["pipeline"]["attempt_source"]["debug"], true);
    assert!(!job(&ordinary, "inspect")["log"]
        .as_str()
        .unwrap()
        .contains("[ifg-debug]"));
    fixture.cleanup().await;
}

#[tokio::test]
#[ignore = "requires a disposable build-identified IronForge with an executing runner"]
async fn literal_artifact_bytes_label_order_browse_and_alias_import() {
    let fixture = Fixture::new().await;
    let alias_report = fixture.json(
        &["alias", "import", "-"],
        Some("inspect-labels: label list --search fixture --sort name --order asc --limit 1\n"),
        0,
    );
    assert_eq!(alias_report["imported"], 1);
    for label in ["fixture-last", "fixture-first"] {
        fixture.run(&["label", "create", label, "--color", "334455"], None, 0);
    }
    let exported = fixture.json(&["alias", "list"], None, 0);
    assert_eq!(
        exported["inspect-labels"],
        "label list --search fixture --sort name --order asc --limit 1"
    );
    let labels = fixture.json(
        &[
            "label", "list", "--search", "fixture", "--sort", "name", "--order", "asc", "--limit",
            "1",
        ],
        None,
        0,
    );
    assert_eq!(labels.as_array().unwrap().len(), 1);
    assert_eq!(labels[0]["name"], "fixture-first");
    for (flag, route) in [
        ("--settings", "settings"),
        ("--wiki", "wiki"),
        ("--actions", "pipelines"),
    ] {
        let output = fixture.run(&["browse", flag, "--no-browser"], None, 0);
        let destination = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            destination.trim(),
            format!("{}/{}/{route}", fixture.url, fixture.repo),
        );
        let response = fixture
            .isolated("curl")
            .args(["--fail", "--silent", "--show-error", destination.trim()])
            .output()
            .expect("curl: check the real Web route");
        assert!(response.status.success());
    }
    let blame = fixture.run(
        &[
            "browse",
            "--file",
            "file with space",
            "--ref",
            "feature/spec",
            "--blame",
            "--no-browser",
        ],
        None,
        0,
    );
    assert!(String::from_utf8(blame.stdout)
        .unwrap()
        .trim()
        .ends_with("/blob/file%20with%20space?ref=feature%2Fspec&blame=1"));
    let workflow = ".gitea/workflows/artifact.yml";
    fixture.push(workflow, r#"
name: Test artifact
on: workflow_dispatch
jobs:
  upload:
    runs-on: ubuntu-latest
    steps:
      - run: |
          set -eu
          printf '%s' "$ARTIFACT_CONTENT" > payload.bin
          upload_token=$(curl -fsS --oauth2-bearer "$CI_JOB_TOKEN" "$CI_OIDC_TOKEN_URL?audience=ironforge:artifact-upload:v1" | sed -n 's/.*"value":"\([^"]*\)".*/\1/p')
          test -n "$upload_token"
          curl -fsS --oauth2-bearer "$upload_token" -H 'X-Artifact-Name: 123' --data-binary @payload.bin "${CI_OIDC_TOKEN_URL%/oidc/token}/provenance/artifacts"
          exit 7
"#);
    fixture.run(
        &["variable", "set", "ARTIFACT_CONTENT", "attempt-one"],
        None,
        0,
    );
    let result = fixture.json(
        &["workflow", "run", workflow, "--ref", "refs/heads/main"],
        None,
        0,
    );
    let id = result["id"].as_i64().unwrap().to_string();
    fixture.run(&["ci", "wait", &id, "--timeout", "75"], None, 1);
    fixture.run(
        &["ci", "download", &id, "--name", "123", "--dir", "first"],
        None,
        0,
    );
    let first = fixture.root.path().join("first/123");
    assert_eq!(std::fs::read(&first).unwrap(), b"attempt-one");
    fixture.run(
        &["ci", "download", &id, "--name", "123", "--dir", "first"],
        None,
        1,
    );
    assert_eq!(std::fs::read(&first).unwrap(), b"attempt-one");
    fixture.run(
        &["variable", "set", "ARTIFACT_CONTENT", "attempt-two"],
        None,
        0,
    );
    let mut retry = vec!["ci", "retry", &id, "--job", "artifact/upload"];
    if std::env::var("IFG_E2E_DEBUG_RUNNER").as_deref() != Ok("legacy") {
        retry.push("--debug");
    }
    fixture.run(&retry, None, 0);
    fixture.run(&["ci", "wait", &id, "--timeout", "75"], None, 1);
    let ambiguous = fixture.run(
        &["ci", "download", &id, "--name", "123", "--dir", "duplicate"],
        None,
        2,
    );
    assert!(ambiguous.stdout.is_empty());
    assert!(!fixture.root.path().join("duplicate/123").exists());
    let artifacts = fixture.json(&["ci", "artifacts", &id], None, 0);
    for (attempt, content) in [(1, b"attempt-one"), (2, b"attempt-two")] {
        let artifact = artifacts
            .as_array()
            .unwrap()
            .iter()
            .find(|artifact| artifact["attempt"] == attempt)
            .unwrap();
        fixture.run(
            &[
                "ci",
                "download",
                &id,
                &artifact["id"].as_i64().unwrap().to_string(),
                "--dir",
                "first",
                "--clobber",
            ],
            None,
            0,
        );
        assert_eq!(std::fs::read(&first).unwrap(), content);
    }
    fixture.cleanup().await;
}
