//! End-to-end coverage for `ifg workflow` against a live IronForge.
//!
//! These tests drive the real binary and the real server, so they pin the
//! properties that neither a mock nor a unit test can: that the definitions the
//! server reads out of git are the ones the CLI shows, that a disabled workflow
//! really stops running on push, and that a dispatched run reaches the target
//! job with the inputs the caller supplied.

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
        "wf-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    )
}

fn json_of(bytes: Vec<u8>) -> Value {
    serde_json::from_slice(&bytes).expect("JSON response")
}

struct Harness {
    _home: TempDir,
    home_path: std::path::PathBuf,
    user: String,
    pat: String,
}

impl Harness {
    fn ifg(&self) -> IfgCommand {
        let mut ifg = IfgCommand::cargo_bin("ifg").unwrap();
        ifg.env("XDG_CONFIG_HOME", &self.home_path)
            .env("IRONFORGE_URL", e2e_url())
            .env("IRONFORGE_PAT", &self.pat);
        ifg
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let output = self.ifg().args(args).assert().success();
        String::from_utf8(output.get_output().stdout.clone()).expect("utf-8 stdout")
    }

    fn git(&self, dir: &std::path::Path, args: &[&str]) {
        // Keep the PAT out of argv, origin and assertion output. Scope the
        // credential to the test server, including any deployment prefix.
        let status = StdCommand::new("git")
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
            .status()
            .expect("git is installed");
        assert!(status.success(), "git {args:?} failed");
    }
}

async fn harness() -> Harness {
    let client = Client::builder(e2e_url())
        .user_agent("ifg-e2e")
        .build()
        .expect("client");
    let mut healthy = false;
    for _ in 0..30 {
        if client.health().await.is_ok() {
            healthy = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(healthy, "no IronForge at {}", e2e_url());

    let (user, pat) = match std::env::var("IFG_E2E_PAT") {
        Ok(pat) if !pat.is_empty() => {
            let me = Client::builder(e2e_url())
                .user_agent("ifg-e2e")
                .token(Secret::new(pat.clone()))
                .build()
                .expect("client")
                .users()
                .me()
                .await
                .expect("IFG_E2E_PAT works");
            (me.username, pat)
        }
        _ => bootstrap().await,
    };

    let home = TempDir::new().expect("temp dir");
    Harness {
        home_path: home.path().to_path_buf(),
        _home: home,
        user,
        pat,
    }
}

async fn bootstrap() -> (String, String) {
    let id = run_id();
    let client = Client::builder(e2e_url())
        .user_agent("ifg-e2e")
        .build()
        .expect("client");
    let username = format!("{id}-user");
    let password = format!("Zq7!Pass-{}", id.replace('-', ""));
    let registered = json_of(
        client
            .raw(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username": username,
                    "email": format!("{username}@ifg.invalid"),
                    "password": password,
                })),
            )
            .await
            .expect("registration works (open by default; else set IFG_E2E_PAT)"),
    );
    let jwt = registered["token"]
        .as_str()
        .expect("register token")
        .to_string();
    let body = json_of(
        Client::builder(e2e_url())
            .user_agent("ifg-e2e")
            .token(Secret::new(jwt))
            .build()
            .expect("client")
            .raw(
                Method::POST,
                "users/tokens",
                Some(&json!({"name": format!("{id}-pat"), "scopes": "repo,user"})),
            )
            .await
            .expect("PAT creation works"),
    );
    let pat = body["token"].as_str().expect("token").to_string();
    (username, pat)
}

async fn cleanup(harness: &Harness, repos: &[String]) {
    let client = Client::builder(e2e_url())
        .user_agent("ifg-e2e")
        .token(Secret::new(harness.pat.clone()))
        .build()
        .expect("client");
    for repo in repos {
        let path = format!("repos/{}/{}", harness.user, repo);
        if let Err(error) = client.raw(Method::DELETE, &path, None).await {
            eprintln!("cleanup failed for {path}: {error}");
        }
    }
}

/// A repository with the two workflow files these tests exercise.
fn seed_workflows(harness: &Harness, name: &str) -> (String, std::path::PathBuf) {
    let repo = format!("{}/{}", harness.user, name);
    harness.run_ok(&["repo", "create", name, "--init"]);
    let work = harness.home_path.join(format!("{name}-work"));
    std::fs::create_dir_all(&work).unwrap();
    let remote = format!("{}/git/{repo}.git", e2e_url().trim_end_matches('/'));
    harness.git(&work, &["clone", &remote, "clone"]);
    let clone = work.join("clone");
    std::fs::create_dir_all(clone.join(".gitea/workflows")).unwrap();
    std::fs::write(clone.join(".gitea/workflows/release.yml"), RELEASE_WORKFLOW).unwrap();
    std::fs::write(clone.join(".gitea/workflows/build.yml"), BUILD_WORKFLOW).unwrap();
    harness.git(&clone, &["add", "-A"]);
    harness.git(&clone, &["commit", "-m", "add workflows"]);
    harness.git(&clone, &["push", "origin", "main"]);
    (repo, clone)
}

const RELEASE_WORKFLOW: &str = r#"name: Release
on:
  workflow_dispatch:
    inputs:
      target:
        required: true
        type: string
jobs:
  deploy:
    runs-on: ubuntu-latest
    steps:
      - run: echo "target=$INPUT_TARGET"
"#;

const BUILD_WORKFLOW: &str = r#"name: Build
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: echo build
"#;

fn head_sha(clone: &std::path::Path) -> String {
    let output = StdCommand::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(clone)
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// Poll until a pipeline for this commit reaches a terminal state, so the test
/// does not race the runner.
fn wait_for_pipeline(h: &Harness, repo: &str, sha: &str) -> Value {
    for _ in 0..40 {
        let runs: Value =
            serde_json::from_str(&h.run_ok(&["-R", repo, "--json", "ci", "runs", "--limit", "20"]))
                .unwrap();
        if let Some(run) = runs
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item["commit_sha"].as_str() == Some(sha))
            })
            .cloned()
        {
            if run["status"] != "pending" && run["status"] != "running" {
                return run;
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    panic!("no terminal pipeline for {sha} in {repo}");
}

#[tokio::test]
#[ignore = "needs a disposable IronForge (scripts/e2e-docker.sh --workflows)"]
async fn workflow_definitions_are_listed_viewed_and_dispatched() {
    let h = harness().await;
    let name = format!("{}-workflows", run_id());
    let (repo, clone) = seed_workflows(&h, &name);
    let sha = head_sha(&clone);

    // Definitions, not runs: both files are listed with their stable ids.
    let listed: Value =
        serde_json::from_str(&h.run_ok(&["-R", &repo, "--json", "workflow", "list"])).unwrap();
    assert_eq!(listed["commit_sha"], sha);
    let ids: Vec<&str> = listed["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&".gitea/workflows/release.yml"), "{ids:?}");
    assert!(ids.contains(&".gitea/workflows/build.yml"), "{ids:?}");

    // The dispatchable one declares its input; the push one cannot be run.
    let release: Value = serde_json::from_str(&h.run_ok(&[
        "-R",
        &repo,
        "--json",
        "workflow",
        "view",
        ".gitea/workflows/release.yml",
    ]))
    .unwrap();
    assert_eq!(release["manual"], "dispatch");
    assert_eq!(release["inputs"][0]["name"], "target");
    assert_eq!(release["inputs"][0]["required"], true);
    assert_eq!(release["enabled"], true);

    let build: Value = serde_json::from_str(&h.run_ok(&[
        "-R",
        &repo,
        "--json",
        "workflow",
        "view",
        ".gitea/workflows/build.yml",
    ]))
    .unwrap();
    assert_eq!(build["manual"], "none");

    // A dispatch names one workflow and returns a pipeline number.
    let dispatched: Value = serde_json::from_str(&h.run_ok(&[
        "-R",
        &repo,
        "--json",
        "workflow",
        "run",
        ".gitea/workflows/release.yml",
        "--ref",
        "refs/heads/main",
        "--input",
        "target=staging",
    ]))
    .unwrap();
    let pipeline_id = dispatched["id"].as_i64().expect("pipeline id");
    assert_eq!(dispatched["workflow_id"], ".gitea/workflows/release.yml");

    // The pipeline is traceable through the existing pipeline endpoints, which
    // is what makes `ci wait` work on it.
    let detail: Value = serde_json::from_str(&h.run_ok(&[
        "-R",
        &repo,
        "--json",
        "ci",
        "view",
        &pipeline_id.to_string(),
    ]))
    .unwrap();
    assert_eq!(detail["pipeline"]["trigger_type"], "workflow_dispatch");
    let job_names: Vec<&str> = detail["stages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|stage| stage["jobs"].as_array().unwrap())
        .map(|job| job["name"].as_str().unwrap())
        .collect();
    // Only the dispatched file contributed jobs.
    assert!(
        !job_names.is_empty() && job_names.iter().all(|name| name.starts_with("release/")),
        "{job_names:?}"
    );

    cleanup(&h, &[name]).await;
}

#[tokio::test]
#[ignore = "needs a disposable IronForge (scripts/e2e-docker.sh --workflows)"]
async fn a_disabled_workflow_stops_running_and_enabling_brings_it_back() {
    let h = harness().await;
    let name = format!("{}-toggle", run_id());
    let (repo, clone) = seed_workflows(&h, &name);

    // A push runs the push workflow.
    std::fs::write(clone.join("note.txt"), "one\n").unwrap();
    h.git(&clone, &["add", "note.txt"]);
    h.git(&clone, &["commit", "-m", "first"]);
    h.git(&clone, &["push", "origin", "main"]);
    let first = wait_for_pipeline(&h, &repo, &head_sha(&clone));
    assert_ne!(first["status"], "failed", "{first}");

    // Disable it. `--yes` is required non-interactively.
    let disabled: Value = serde_json::from_str(&h.run_ok(&[
        "-R",
        &repo,
        "--json",
        "workflow",
        "disable",
        ".gitea/workflows/build.yml",
        "--yes",
    ]))
    .unwrap();
    assert_eq!(disabled["enabled"], false);

    // A push now creates no pipeline for the new commit.
    std::fs::write(clone.join("note.txt"), "two\n").unwrap();
    h.git(&clone, &["add", "note.txt"]);
    h.git(&clone, &["commit", "-m", "second"]);
    h.git(&clone, &["push", "origin", "main"]);
    let second_sha = head_sha(&clone);
    std::thread::sleep(Duration::from_secs(3));
    let runs: Value =
        serde_json::from_str(&h.run_ok(&["-R", &repo, "--json", "ci", "runs", "--limit", "20"]))
            .unwrap();
    assert!(
        !runs
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["commit_sha"].as_str() == Some(second_sha.as_str())),
        "a disabled workflow must not run on push"
    );

    // Re-enabling brings it back.
    let enabled: Value = serde_json::from_str(&h.run_ok(&[
        "-R",
        &repo,
        "--json",
        "workflow",
        "enable",
        ".gitea/workflows/build.yml",
    ]))
    .unwrap();
    assert_eq!(enabled["enabled"], true);
    assert_eq!(enabled["version"], 2);

    std::fs::write(clone.join("note.txt"), "three\n").unwrap();
    h.git(&clone, &["add", "note.txt"]);
    h.git(&clone, &["commit", "-m", "third"]);
    h.git(&clone, &["push", "origin", "main"]);
    let third = wait_for_pipeline(&h, &repo, &head_sha(&clone));
    assert_ne!(third["status"], "failed", "{third}");

    cleanup(&h, &[name]).await;
}

#[tokio::test]
#[ignore = "needs a disposable IronForge (scripts/e2e-docker.sh --workflows)"]
async fn piped_workflow_inputs_are_never_replaced_with_defaults() {
    let h = harness().await;
    let name = format!("{}-stdin", run_id());
    let (repo, clone) = seed_workflows(&h, &name);
    let path = ".gitea/workflows/release.yml";
    std::fs::write(
        clone.join(path),
        RELEASE_WORKFLOW.replace("required: true", "default: fallback"),
    )
    .unwrap();
    h.git(&clone, &["add", "-A"]);
    h.git(&clone, &["commit", "-m", "make the input optional"]);
    h.git(&clone, &["push", "origin", "main"]);
    let dispatches = || {
        let rows: Value =
            serde_json::from_str(&h.run_ok(&["-R", &repo, "--json", "ci", "runs"])).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .filter(|r| r["trigger_type"] == "workflow_dispatch")
            .count()
    };
    let args = ["-R", &repo, "--json", "workflow", "run", path];
    let input = r#"{"target":"from-pipe"}"#;
    h.ifg().args(args).write_stdin(input).assert().code(2);
    h.ifg()
        .args(args)
        .args(["--inputs-json", "-"])
        .write_stdin("invalid")
        .assert()
        .code(2);
    assert_eq!(dispatches(), 0);
    let result = h
        .ifg()
        .args(args)
        .args(["--inputs-json", "-"])
        .write_stdin(input)
        .assert()
        .success();
    let response: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    let id = response["id"].as_i64().unwrap().to_string();
    h.run_ok(&["-R", &repo, "ci", "wait", &id, "--timeout", "60"]);
    let log = h.run_ok(&["-R", &repo, "ci", "view", &id, "--log"]);
    assert!(log.contains("target=from-pipe"), "{log}");
    assert_eq!(dispatches(), 1);
    cleanup(&h, &[name]).await;
}
