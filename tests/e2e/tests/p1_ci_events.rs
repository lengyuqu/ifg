//! Live P1 C-group flow against an isolated IronForge instance (embedded
//! runner with host execution inside a disposable container): real PR merge +
//! pipeline + release events, environment approval, single-job and whole-run
//! attempts, cancellation, deletion, secret import, workflow YAML source and
//! same-branch multi-SHA isolation.

use std::process::{Command as StdCommand, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use assert_cmd::Command as IfgCommand;
use ifg_client::{Client, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

fn e2e_url() -> String {
    std::env::var("IFG_E2E_URL").unwrap_or_else(|_| "http://localhost:8080".into())
}

fn run_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!("ce-{nanos}")
}

struct Harness {
    _home: TempDir,
    home_path: std::path::PathBuf,
    user: String,
    pat: String,
    user_id: i64,
}

impl Harness {
    fn ifg(&self) -> IfgCommand {
        let mut ifg = IfgCommand::cargo_bin("ifg").unwrap();
        ifg.env("XDG_CONFIG_HOME", &self.home_path)
            .env("IRONFORGE_URL", e2e_url())
            .env("IRONFORGE_PAT", &self.pat)
            .env_remove("IFG_NO_INPUT")
            .timeout(Duration::from_secs(90));
        ifg
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let output = self.ifg().args(args).assert().success();
        String::from_utf8(output.get_output().stdout.clone()).expect("utf-8 stdout")
    }

    fn run_json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run_ok(args)).expect("JSON stdout")
    }

    fn spawn_wait(&self, args: &[&str]) -> std::process::Child {
        let bin = std::env::var("CARGO_BIN_EXE_ifg").unwrap_or_else(|_| "ifg".into());
        let mut cmd = StdCommand::new(bin);
        cmd.env("XDG_CONFIG_HOME", &self.home_path)
            .env("IRONFORGE_URL", e2e_url())
            .env("IRONFORGE_PAT", &self.pat)
            .env_remove("IFG_NO_INPUT")
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.spawn().expect("spawn ifg")
    }

    fn git(&self, dir: &std::path::Path, args: &[&str]) -> String {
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
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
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

    let id = run_id();
    let username = format!("{id}-user");
    let password = format!("Zq7!Pass-{}", id.replace('-', ""));
    let registered: Value = serde_json::from_slice(
        &client
            .raw(
                ifg_client::Method::POST,
                "users/register",
                Some(&json!({
                    "username": username,
                    "email": format!("{username}@ifg.invalid"),
                    "password": password,
                })),
            )
            .await
            .expect("registration works"),
    )
    .expect("registration JSON");
    let jwt = registered["token"].as_str().expect("token").to_string();
    let authed = Client::builder(e2e_url())
        .user_agent("ifg-e2e")
        .token(Secret::new(jwt))
        .build()
        .expect("client");
    let me: Value = serde_json::from_slice(
        &authed
            .raw(ifg_client::Method::GET, "users/me", None)
            .await
            .expect("users/me"),
    )
    .expect("me JSON");
    let pat_body: Value = serde_json::from_slice(
        &authed
            .raw(
                ifg_client::Method::POST,
                "users/tokens",
                Some(&json!({"name": format!("{id}-pat"), "scopes": "repo,user"})),
            )
            .await
            .expect("PAT creation works"),
    )
    .expect("token JSON");
    let home = TempDir::new().expect("temp dir");
    Harness {
        home_path: home.path().to_path_buf(),
        _home: home,
        user: username,
        pat: pat_body["token"].as_str().expect("token").to_string(),
        user_id: me["id"].as_i64().expect("user id"),
    }
}

async fn cleanup(h: &Harness, name: &str) {
    let client = Client::builder(e2e_url())
        .user_agent("ifg-e2e")
        .token(Secret::new(h.pat.clone()))
        .build()
        .expect("client");
    let path = format!("repos/{}/{name}", h.user);
    if let Err(error) = client.raw(ifg_client::Method::DELETE, &path, None).await {
        eprintln!("cleanup failed for {path}: {error}");
    }
}

fn head_sha(clone: &std::path::Path) -> String {
    let output = StdCommand::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(clone)
        .output()
        .expect("git");
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn wait_for_pipeline_by_commit(h: &Harness, repo: &str, sha: &str, acceptable: &[&str]) -> Value {
    for _ in 0..120 {
        let runs = h.run_json(&["-R", repo, "--json", "ci", "runs", "--commit", sha]);
        if let Some(run) = runs.as_array().and_then(|items| {
            items
                .iter()
                .filter(|item| item["commit_sha"].as_str() == Some(sha))
                .filter(|item| acceptable.contains(&item["status"].as_str().unwrap_or_default()))
                .max_by_key(|item| item["id"].as_i64().unwrap_or_default())
        }) {
            return run.clone();
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    panic!("no pipeline for {sha} reached {acceptable:?}");
}

fn wait_for_pipeline_status(h: &Harness, repo: &str, id: i64, acceptable: &[&str]) -> Value {
    let mut last = Value::Null;
    for _ in 0..120 {
        let detail = h.run_json(&["-R", repo, "--json", "ci", "view", &id.to_string()]);
        let status = detail["pipeline"]["status"].as_str().unwrap_or_default();
        if acceptable.contains(&status) {
            return detail;
        }
        last = detail;
        std::thread::sleep(Duration::from_millis(500));
    }
    panic!("pipeline {id} did not reach {acceptable:?}; last: {last}");
}

fn job_by_name<'a>(detail: &'a Value, name: &str) -> &'a Value {
    detail["stages"]
        .as_array()
        .expect("stages")
        .iter()
        .flat_map(|stage| stage["jobs"].as_array().expect("jobs"))
        .find(|job| job["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("job {name} missing: {detail}"))
}

fn log_text(job: &Value) -> String {
    job["log"].as_str().unwrap_or_default().to_string()
}

fn wait_child(mut child: std::process::Child) -> (std::process::ExitStatus, String, String) {
    let status = child.wait().expect("wait child");
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = std::io::Read::read_to_string(&mut pipe, &mut stdout);
    }
    if let Some(mut pipe) = child.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut pipe, &mut stderr);
    }
    (status, stdout, stderr)
}

#[tokio::test]
#[ignore = "needs a disposable IronForge (scripts/e2e-docker.sh --ci-events)"]
async fn p1_ci_events_live_flow() {
    let h = harness().await;
    let id = run_id();
    let name = format!("{id}-repo");
    let repo = format!("{}/{}", h.user, name);
    h.run_ok(&["repo", "create", &name, "--init"]);

    // Clone the initial repo for the PR-merge and CI commits.
    let work = h.home_path.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let remote = format!("{}/git/{repo}.git", e2e_url().trim_end_matches('/'));
    h.git(&work, &["clone", &remote, "clone"]);
    let clone = work.join("clone");

    // ── PR merge event wait (real merge) ────────────────────────────────
    h.git(&clone, &["checkout", "-b", &format!("feature-{id}")]);
    std::fs::write(clone.join("feature.txt"), "feature\n").unwrap();
    h.git(&clone, &["add", "-A"]);
    h.git(&clone, &["commit", "-m", "feature commit"]);
    h.git(&clone, &["push", "-q", "origin", &format!("feature-{id}")]);
    let created_pr = h.run_ok(&[
        "-R",
        &repo,
        "pr",
        "create",
        "-t",
        &format!("p1c PR {id}"),
        "--head",
        &format!("feature-{id}"),
        "--base",
        "main",
    ]);
    let pr_number: i64 = created_pr
        .split('#')
        .nth(1)
        .and_then(|rest| {
            rest.chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect::<String>()
                .parse()
                .ok()
        })
        .unwrap_or_else(|| panic!("no PR number in {created_pr}"));
    let pr_wait = h.spawn_wait(&[
        "-R",
        &repo,
        "--json",
        "events",
        "wait",
        "--pr",
        &pr_number.to_string(),
        "--timeout",
        "60",
    ]);
    std::thread::sleep(Duration::from_millis(700));
    h.run_ok(&[
        "-R",
        &repo,
        "pr",
        "merge",
        &pr_number.to_string(),
        "--squash",
    ]);
    let (pr_status, pr_stdout, pr_stderr) = wait_child(pr_wait);
    assert!(pr_status.success(), "events wait --pr failed: {pr_stderr}");
    let pr_result: Value = serde_json::from_str(&pr_stdout).expect("pr wait JSON");
    assert_eq!(pr_result["state"], "merged");
    assert_eq!(pr_result["matched"], true);
    assert_eq!(pr_result["resource"]["number"], pr_number);

    // ── Environment, secret import, workflow YAML ───────────────────────
    let env = h.run_json(&[
        "-R",
        &repo,
        "--json",
        "ci",
        "environment",
        "create",
        "staging",
        "--protected",
        "--required-approvals",
        "1",
        "--approver",
        &h.user_id.to_string(),
    ]);
    assert_eq!(env["name"], "staging");
    assert_eq!(env["protected"], true);
    let envs = h.run_json(&["-R", &repo, "--json", "ci", "environment", "list"]);
    assert!(envs
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["name"] == "staging"));

    let secret_one = format!("batch-secret-{id}-one");
    let secret_two = format!("batch-secret-{id}-two");
    let secret_file = h.home_path.join("batch.env");
    std::fs::write(
        &secret_file,
        format!("BATCH_ONE=\"{secret_one}\"\nBATCH_TWO='{secret_two}'\n"),
    )
    .unwrap();
    let imported = h.run_json(&[
        "-R",
        &repo,
        "--json",
        "secret",
        "import",
        "--file",
        secret_file.to_str().unwrap(),
    ]);
    assert_eq!(imported["complete"], true);
    assert_eq!(imported["requested"], 2);
    let imported_text = imported.to_string();
    assert!(!imported_text.contains(&secret_one) && !imported_text.contains(&secret_two));

    // Advance main and lay down two workflows with the same display name.
    h.git(&clone, &["checkout", "main"]);
    h.git(&clone, &["pull", "-q", "origin", "main"]);
    std::fs::create_dir_all(clone.join(".gitea/workflows")).unwrap();
    let workflow_a = "name: Shared\non:\n  workflow_dispatch:\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo a\n";
    let workflow_b = "name: Shared\non:\n  workflow_dispatch:\njobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo b\n";
    std::fs::write(clone.join(".gitea/workflows/a.yml"), workflow_a).unwrap();
    std::fs::write(clone.join(".gitea/workflows/b.yml"), workflow_b).unwrap();
    let config_v1 = format!(
        r#"stages:
  - test
  - gated
good:
  stage: test
  script:
    - echo "good-v1-{id}"
    - echo "token=$BATCH_ONE"
gated:
  stage: gated
  environment: staging
  script:
    - echo "gated-ran-{id}"
"#
    );
    std::fs::write(clone.join(".ironforge-ci.yml"), &config_v1).unwrap();
    h.git(&clone, &["add", "-A"]);
    h.git(&clone, &["commit", "-m", "v1 config"]);
    let sha_m0 = head_sha(&clone);
    h.git(&clone, &["push", "-q", "origin", "main"]);

    // workflow view --yaml refuses duplicate names and returns exact source.
    let ambiguous = h
        .ifg()
        .args(["-R", &repo, "workflow", "view", "Shared", "--yaml"])
        .assert()
        .code(2);
    assert!(String::from_utf8_lossy(&ambiguous.get_output().stderr).contains("ambiguous"));
    let yaml = h
        .ifg()
        .args([
            "-R",
            &repo,
            "workflow",
            "view",
            ".gitea/workflows/a.yml",
            "--ref",
            &sha_m0,
            "--yaml",
        ])
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&yaml.get_output().stdout),
        workflow_a
    );

    let run0 = wait_for_pipeline_by_commit(
        &h,
        &repo,
        &sha_m0,
        &["waiting_approval", "manual", "success"],
    );
    let pipeline0 = run0["id"].as_i64().expect("pipeline0 id");
    let detail0 = wait_for_pipeline_status(&h, &repo, pipeline0, &["waiting_approval"]);
    let good0 = job_by_name(&detail0, "good").clone();
    let gated0 = job_by_name(&detail0, "gated").clone();
    assert_eq!(good0["status"], "success");
    assert_eq!(gated0["status"], "waiting_approval");
    assert!(log_text(&good0).contains(&format!("good-v1-{id}")));
    assert!(log_text(&good0).contains("token=***"));
    assert!(!log_text(&good0).contains(&secret_one));

    // ci view --job/--log mirrors ci logs' stdout/stderr split and masking.
    let view_log = h
        .ifg()
        .args([
            "-R",
            &repo,
            "ci",
            "view",
            &pipeline0.to_string(),
            "--job",
            "good",
            "--log",
        ])
        .assert()
        .success();
    let view_out = String::from_utf8_lossy(&view_log.get_output().stdout).into_owned();
    let view_err = String::from_utf8_lossy(&view_log.get_output().stderr).into_owned();
    assert!(view_out.contains(&format!("good-v1-{id}")), "{view_out}");
    assert!(!view_out.contains(&secret_one));
    assert!(
        view_err.contains("==> job") && view_err.contains("(good): success"),
        "{view_err}"
    );

    // Wait on the real pipeline while approving its environment gate.
    let run_wait = h.spawn_wait(&[
        "-R",
        &repo,
        "--json",
        "events",
        "wait",
        "--run",
        &pipeline0.to_string(),
        "--timeout",
        "90",
    ]);
    std::thread::sleep(Duration::from_millis(700));
    h.run_ok(&[
        "-R",
        &repo,
        "ci",
        "approve",
        &pipeline0.to_string(),
        "gated",
    ]);
    let (run_status, run_stdout, run_stderr) = wait_child(run_wait);
    assert!(
        run_status.success(),
        "events wait --run failed: {run_stderr}"
    );
    let run_result: Value = serde_json::from_str(&run_stdout).expect("run wait JSON");
    assert_eq!(run_result["state"], "success");
    assert_eq!(run_result["matched"], true);
    assert_eq!(run_result["resource"]["kind"], "run");
    assert_eq!(run_result["types"], json!(["pipeline.completed"]));
    let final0 = wait_for_pipeline_status(&h, &repo, pipeline0, &["success"]);
    assert!(log_text(job_by_name(&final0, "gated")).contains(&format!("gated-ran-{id}")));

    // Release published event wakes a real wait.
    let release_tag = format!("rel-{id}");
    let release_wait = h.spawn_wait(&[
        "-R",
        &repo,
        "--json",
        "events",
        "wait",
        "--release",
        &release_tag,
        "--timeout",
        "60",
    ]);
    std::thread::sleep(Duration::from_millis(700));
    h.run_ok(&[
        "-R",
        &repo,
        "release",
        "create",
        &release_tag,
        "-t",
        "P1C release",
        "--target",
        &sha_m0,
    ]);
    let (release_status, release_stdout, release_stderr) = wait_child(release_wait);
    assert!(
        release_status.success(),
        "events wait --release failed: {release_stderr}"
    );
    let release_result: Value = serde_json::from_str(&release_stdout).expect("release JSON");
    assert_eq!(release_result["state"], "published");

    // ── Same-branch second SHA: failure, single-job rerun, attempts ─────
    let config_v2 = format!(
        r#"stages:
  - test
good:
  stage: test
  script:
    - echo "good-v2-{id}"
broken:
  stage: test
  script:
    - 'if [ -f /tmp/ifg-p1c-{id} ]; then echo "broken-fixed-{id}"; exit 0; fi'
    - 'touch /tmp/ifg-p1c-{id}'
    - 'echo "V2-BROKEN-ERROR-{id}"'
    - exit 1
"#
    );
    std::fs::write(clone.join(".ironforge-ci.yml"), config_v2).unwrap();
    h.git(&clone, &["add", "-A"]);
    h.git(&clone, &["commit", "-m", "v2 config"]);
    let sha_m1 = head_sha(&clone);
    assert_ne!(sha_m0, sha_m1);
    h.git(&clone, &["push", "-q", "origin", "main"]);

    let run1 = wait_for_pipeline_by_commit(&h, &repo, &sha_m1, &["failed"]);
    let pipeline1 = run1["id"].as_i64().expect("pipeline1 id");
    assert_ne!(pipeline0, pipeline1);
    // Same branch, different SHAs: exact commit and merged filters separate them.
    let m0_runs = h.run_json(&["-R", &repo, "--json", "ci", "runs", "--commit", &sha_m0]);
    assert!(m0_runs
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["commit_sha"] == sha_m0));
    assert!(!m0_runs
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["id"] == pipeline1));
    let m1_runs = h.run_json(&["-R", &repo, "--json", "ci", "runs", "--commit", &sha_m1]);
    assert!(m1_runs
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["commit_sha"] == sha_m1));
    let filtered = h.run_json(&[
        "-R",
        &repo,
        "--json",
        "ci",
        "runs",
        "--user",
        &h.user,
        "--created",
        ">=2000-01-01",
        "--branch",
        "main",
    ]);
    assert!(filtered
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["id"] == pipeline1));
    assert!(filtered
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["triggered_by_username"] == h.user));
    let none = h.run_json(&[
        "-R",
        &repo,
        "--json",
        "ci",
        "runs",
        "--created",
        ">2999-01-01",
    ]);
    assert!(none.as_array().unwrap().is_empty());

    let detail1 = wait_for_pipeline_status(&h, &repo, pipeline1, &["failed"]);
    assert!(log_text(job_by_name(&detail1, "good")).contains(&format!("good-v2-{id}")));
    assert!(log_text(job_by_name(&detail1, "broken")).contains(&format!("V2-BROKEN-ERROR-{id}")));

    // Whole-pipeline retry first (while pipeline1 is still failed) creates a
    // new pipeline whose history carries the frozen attempt 1.
    let whole = h.run_json(&["-R", &repo, "--json", "ci", "retry", &pipeline1.to_string()]);
    let pipeline2 = whole["id"].as_i64().expect("retry id");
    let detail2 = wait_for_pipeline_status(&h, &repo, pipeline2, &["success"]);
    assert_eq!(
        detail2["pipeline"]["attempt_source"]["kind"],
        "pipeline_retry"
    );
    assert_eq!(detail2["pipeline"]["attempt_count"], 2, "{detail2}");
    let attempt1 = h.run_json(&[
        "-R",
        &repo,
        "--json",
        "ci",
        "view",
        &pipeline2.to_string(),
        "--attempt",
        "1",
    ]);
    assert_eq!(attempt1["historical"], true);
    assert_eq!(attempt1["pipeline"]["attempt"], 1);
    assert!(
        attempt1["stages"][0]["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| log_text(job).contains(&format!("V2-BROKEN-ERROR-{id}"))),
        "{attempt1}"
    );
    assert!(!attempt1.to_string().contains(&format!("good-v1-{id}")));

    // Single-job rerun on pipeline1 keeps attempt 1 frozen and records the
    // job_rerun source without mixing the new log into the old attempt.
    h.run_ok(&[
        "-R",
        &repo,
        "ci",
        "retry",
        &pipeline1.to_string(),
        "--job",
        "broken",
    ]);
    let after_job_rerun = wait_for_pipeline_status(&h, &repo, pipeline1, &["success"]);
    assert_eq!(after_job_rerun["pipeline"]["attempt_count"], 2);
    assert_eq!(
        after_job_rerun["pipeline"]["attempt_source"]["kind"],
        "job_rerun"
    );
    let old_log = h.run_ok(&[
        "-R",
        &repo,
        "ci",
        "view",
        &pipeline1.to_string(),
        "--attempt",
        "1",
        "--job",
        "broken",
        "--log",
    ]);
    assert!(
        old_log.contains(&format!("V2-BROKEN-ERROR-{id}")),
        "{old_log}"
    );
    assert!(
        !old_log.contains(&format!("broken-fixed-{id}")),
        "{old_log}"
    );
    let new_log = h.run_ok(&[
        "-R",
        &repo,
        "ci",
        "view",
        &pipeline1.to_string(),
        "--job",
        "broken",
        "--log",
    ]);
    assert!(new_log.contains(&format!("broken-fixed-{id}")), "{new_log}");
    assert!(
        !new_log.contains(&format!("V2-BROKEN-ERROR-{id}")),
        "{new_log}"
    );

    // ── Cancellation, active-delete guard and real delete ──────────────
    let config_slow = format!(
        r#"stages:
  - test
slow:
  stage: test
  script:
    - echo "slow-start-{id}"
    - sleep 30
"#
    );
    std::fs::write(clone.join(".ironforge-ci.yml"), &config_slow).unwrap();
    h.git(&clone, &["add", "-A"]);
    h.git(&clone, &["commit", "-m", "slow config"]);
    let sha_m2 = head_sha(&clone);
    h.git(&clone, &["push", "-q", "origin", "main"]);
    let run2 = wait_for_pipeline_by_commit(&h, &repo, &sha_m2, &["running", "pending"]);
    let pipeline_slow = run2["id"].as_i64().expect("slow id");

    let blocked_delete = h
        .ifg()
        .args([
            "-R",
            &repo,
            "ci",
            "delete",
            &pipeline_slow.to_string(),
            "--yes",
        ])
        .assert()
        .code(1);
    assert!(
        String::from_utf8_lossy(&blocked_delete.get_output().stderr).contains("active"),
        "{}",
        String::from_utf8_lossy(&blocked_delete.get_output().stderr)
    );
    h.run_ok(&["-R", &repo, "ci", "cancel", &pipeline_slow.to_string()]);
    wait_for_pipeline_status(&h, &repo, pipeline_slow, &["canceled"]);
    let deleted = h.run_json(&[
        "-R",
        &repo,
        "--json",
        "ci",
        "delete",
        &pipeline_slow.to_string(),
        "--yes",
    ]);
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["id"], pipeline_slow);
    let gone = h
        .ifg()
        .args(["-R", &repo, "ci", "view", &pipeline_slow.to_string()])
        .assert()
        .code(8);
    assert!(!gone.get_output().stderr.is_empty());

    // Retention preview is read-only and admin-only.
    let preview = h.run_json(&["-R", &repo, "--json", "ci", "retention", "preview"]);
    assert!(
        preview["artifact_count"].is_u64() || preview["artifact_count"].is_i64(),
        "{preview}"
    );

    cleanup(&h, &name).await;
}
