//! Live CI triage flow against an isolated IronForge instance (embedded runner
//! with host execution inside a disposable container):
//! multi-job pipeline, failure summaries/full logs, per-job batch rerun,
//! manual gate + play, workflow/commit/event filters, same-branch different-SHA
//! runs, secret masking, and PR checks counting only the PR head commit.

use std::process::Command as StdCommand;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use assert_cmd::Command as IfgCommand;
use ifg_client::{Client, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

fn e2e_url() -> String {
    std::env::var("IFG_E2E_URL").unwrap_or_else(|_| "http://localhost:8080".into())
}

fn run_id() -> String {
    format!(
        "tr-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    )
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
            .env("IRONFORGE_PAT", &self.pat)
            .timeout(Duration::from_secs(90));
        ifg
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let output = self.ifg().args(args).assert().success();
        String::from_utf8(output.get_output().stdout.clone()).expect("utf-8 stdout")
    }

    fn run_json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run_ok(args)).expect("JSON output")
    }

    fn git(&self, dir: &std::path::Path, args: &[&str]) {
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
    let body: Value = serde_json::from_slice(
        &Client::builder(e2e_url())
            .user_agent("ifg-e2e")
            .token(Secret::new(jwt))
            .build()
            .expect("client")
            .raw(
                ifg_client::Method::POST,
                "users/tokens",
                Some(&json!({"name": format!("{id}-pat"), "scopes": "repo,user"})),
            )
            .await
            .expect("PAT creation works"),
    )
    .expect("token JSON");
    (username, body["token"].as_str().expect("token").to_string())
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
    for _ in 0..90 {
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
    for _ in 0..90 {
        let detail = h.run_json(&["-R", repo, "--json", "ci", "view", &id.to_string()]);
        let status = detail["pipeline"]["status"].as_str().unwrap_or_default();
        if acceptable.contains(&status) {
            return detail;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    panic!("pipeline {id} did not reach {acceptable:?}");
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

const CONFIG_V1: &str = r#"stages:
  - test
  - release
good:
  stage: test
  script:
    - echo "good-run-once"
secret_check:
  stage: test
  script:
    - echo "secret=$TRIAGE_SECRET"
broken:
  stage: test
  script:
    - 'if [ -f /tmp/ifg-triage-once-MARKER ]; then echo "broken fixed"; exit 0; fi'
    - 'touch /tmp/ifg-triage-once-MARKER'
    - 'echo "ERROR: deliberate failure"'
    - exit 1
deploy:
  stage: release
  script:
    - echo "manual-deploy-ran"
  when: manual
"#;

const CONFIG_V2: &str = r#"stages:
  - test
bad_v2:
  stage: test
  script:
    - echo "v2 failing"
    - exit 1
"#;

const DISPATCH_WORKFLOW: &str = r#"name: Release Dispatch
on:
  workflow_dispatch:
jobs:
  release_job:
    runs-on: ubuntu-latest
    steps:
      - run: echo "released"
"#;

#[tokio::test]
#[ignore = "needs a disposable IronForge (scripts/e2e-docker.sh --ci-triage)"]
async fn ci_triage_rerun_manual_gate_filters_and_pr_checks() {
    let h = harness().await;
    let id = run_id();
    let name = format!("{id}-repo");
    let repo = format!("{}/{}", h.user, name);
    h.run_ok(&["repo", "create", &name, "--init"]);

    // Write the secret before the first push so the job log can prove masking.
    let secret_value = format!("triage-secret-{id}");
    let secret_file = h.home_path.join("triage-secret.txt");
    std::fs::write(&secret_file, &secret_value).unwrap();
    h.run_ok(&[
        "-R",
        &repo,
        "secret",
        "set",
        "TRIAGE_SECRET",
        "--file",
        secret_file.to_str().unwrap(),
    ]);

    let work = h.home_path.join("ci-work");
    std::fs::create_dir_all(&work).unwrap();
    let remote = format!("{}/git/{repo}.git", e2e_url().trim_end_matches('/'));
    h.git(&work, &["clone", &remote, "clone"]);
    let clone = work.join("clone");

    // Commit M0: multi-job config + a dispatch-only workflow.
    std::fs::create_dir_all(clone.join(".gitea/workflows")).unwrap();
    std::fs::write(
        clone.join(".ironforge-ci.yml"),
        CONFIG_V1.replace("MARKER", &id),
    )
    .unwrap();
    std::fs::write(
        clone.join(".gitea/workflows/release.yml"),
        DISPATCH_WORKFLOW,
    )
    .unwrap();
    h.git(&clone, &["add", "-A"]);
    h.git(&clone, &["commit", "-m", "ci triage config"]);
    let sha_m0 = head_sha(&clone);
    h.git(&clone, &["push", "origin", "main"]);

    // The push creates pipeline P0 on M0; it fails on `broken`.
    let run0 = wait_for_pipeline_by_commit(&h, &repo, &sha_m0, &["failed"]);
    let pipeline0 = run0["id"].as_i64().expect("pipeline id");
    let detail0 = wait_for_pipeline_status(&h, &repo, pipeline0, &["failed"]);
    let good = job_by_name(&detail0, "good").clone();
    let secret_job = job_by_name(&detail0, "secret_check").clone();
    let broken = job_by_name(&detail0, "broken").clone();
    let deploy = job_by_name(&detail0, "deploy").clone();
    assert_eq!(good["status"], "success");
    assert_eq!(secret_job["status"], "success");
    assert_eq!(broken["status"], "failed");
    assert!(log_text(&good).contains("good-run-once"));
    assert!(
        log_text(&secret_job).contains("secret=***"),
        "{}",
        log_text(&secret_job)
    );
    assert!(!log_text(&secret_job).contains(&secret_value));
    assert!(broken["failure_summary"].is_object(), "{broken}");
    assert!(log_text(&broken).contains("ERROR: deliberate failure"));
    let good_log = log_text(&good);
    let secret_log = log_text(&secret_job);
    let good_finished = good["finished_at"].clone();

    for (job, code) in [(None, 1), (Some("good"), 0), (Some("broken"), 1)] {
        let mut cli = h.ifg();
        cli.args([
            "-R",
            &repo,
            "ci",
            "view",
            &pipeline0.to_string(),
            "--json",
            "--exit-status",
        ]);
        if let Some(job) = job {
            cli.args(["--job", job]);
        }
        let result = cli.assert().code(code);
        let payload: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(payload["pipeline"]["status"], "failed");
    }

    // `ci view --log-failed` shows the bounded summary; `ci logs --failed`
    // streams the complete failed job log. Neither reruns or exposes secrets.
    let view = h.run_ok(&[
        "-R",
        &repo,
        "ci",
        "view",
        &pipeline0.to_string(),
        "--log-failed",
    ]);
    assert!(
        view.contains(&format!("job {}", broken["id"].as_i64().unwrap())),
        "{view}"
    );
    assert!(view.contains("ERROR: deliberate failure"), "{view}");
    assert!(!view.contains("good-run-once"), "{view}");
    let logs = h
        .ifg()
        .args([
            "-R",
            &repo,
            "ci",
            "logs",
            &pipeline0.to_string(),
            "--failed",
        ])
        .assert()
        .success();
    let logs_out = String::from_utf8_lossy(&logs.get_output().stdout).into_owned();
    let logs_err = String::from_utf8_lossy(&logs.get_output().stderr).into_owned();
    assert!(logs_out.contains("ERROR: deliberate failure"), "{logs_out}");
    assert!(!logs_out.contains("good-run-once"), "{logs_out}");
    assert!(
        logs_err.contains(&format!("job {} (broken): failed, exit 1", broken["id"])),
        "{logs_err}"
    );
    assert!(!logs_out.contains(&secret_value) && !logs_err.contains(&secret_value));

    // Batch rerun of failed jobs only: broken fails once then succeeds; the
    // unselected successful jobs must keep their exact logs/timestamps.
    let retried = h.run_json(&[
        "-R",
        &repo,
        "--json",
        "ci",
        "retry",
        &pipeline0.to_string(),
        "--failed",
    ]);
    assert_eq!(retried["complete"], true, "{retried}");
    assert_eq!(retried["partial"], false, "{retried}");
    assert_eq!(retried["requested"], 1);
    assert_eq!(retried["succeeded"][0]["job_id"], broken["id"]);
    let after_retry = wait_for_pipeline_status(&h, &repo, pipeline0, &["manual", "success"]);
    assert_eq!(job_by_name(&after_retry, "broken")["status"], "success");
    assert!(log_text(job_by_name(&after_retry, "broken")).contains("broken fixed"));
    assert_eq!(log_text(job_by_name(&after_retry, "good")), good_log);
    assert_eq!(
        job_by_name(&after_retry, "good")["finished_at"],
        good_finished
    );
    assert_eq!(
        log_text(job_by_name(&after_retry, "secret_check")),
        secret_log
    );
    assert_eq!(job_by_name(&after_retry, "deploy")["status"], "manual");

    // `watch --compact` reports the manual gate on stderr with the play hint,
    // emits final pipeline JSON on stdout, and omits successful jobs.
    let watched = h
        .ifg()
        .args([
            "-R",
            &repo,
            "--json",
            "ci",
            "watch",
            &pipeline0.to_string(),
            "--compact",
            "--timeout",
            "10",
        ])
        .assert()
        .code(1);
    let watch_json: Value =
        serde_json::from_slice(&watched.get_output().stdout).expect("watch JSON");
    assert_eq!(watch_json["pipeline"]["status"], "manual");
    let watch_err = String::from_utf8_lossy(&watched.get_output().stderr).into_owned();
    assert!(
        watch_err.contains(&format!("job {} (deploy): manual", deploy["id"])),
        "{watch_err}"
    );
    assert!(
        watch_err.contains(&format!("ifg ci play {pipeline0} {}", deploy["id"])),
        "{watch_err}"
    );
    assert!(
        !watch_err.contains("(good)") && !watch_err.contains("(broken)"),
        "{watch_err}"
    );
    assert!(
        !watch_err.contains('\u{1b}') && !watch_err.contains('\r'),
        "{watch_err:?}"
    );

    // `ci play` releases the manual job (not an approval), then watch exits 0.
    h.run_ok(&["-R", &repo, "ci", "play", &pipeline0.to_string(), "deploy"]);
    let finished = h
        .ifg()
        .args([
            "-R",
            &repo,
            "--json",
            "ci",
            "watch",
            &pipeline0.to_string(),
            "--timeout",
            "30",
        ])
        .assert()
        .success();
    let finished_json: Value =
        serde_json::from_slice(&finished.get_output().stdout).expect("watch success JSON");
    assert_eq!(finished_json["pipeline"]["status"], "success");
    let final_detail = h.run_json(&["-R", &repo, "--json", "ci", "view", &pipeline0.to_string()]);
    assert!(log_text(job_by_name(&final_detail, "deploy")).contains("manual-deploy-ran"));
    assert_eq!(log_text(job_by_name(&final_detail, "good")), good_log);
    assert_eq!(
        log_text(job_by_name(&final_detail, "secret_check")),
        secret_log
    );

    // Commit M1 on the same branch with a failing config: separate run P1.
    std::fs::write(clone.join(".ironforge-ci.yml"), CONFIG_V2).unwrap();
    h.git(&clone, &["add", "-A"]);
    h.git(&clone, &["commit", "-m", "v2 config"]);
    let sha_m1 = head_sha(&clone);
    assert_ne!(sha_m0, sha_m1);
    h.git(&clone, &["push", "origin", "main"]);
    let run1 = wait_for_pipeline_by_commit(&h, &repo, &sha_m1, &["failed"]);
    let pipeline1 = run1["id"].as_i64().expect("pipeline id");

    // Exact commit filter separates two same-branch SHAs.
    let runs_m0 = h.run_json(&["-R", &repo, "--json", "ci", "runs", "--commit", &sha_m0]);
    assert!(
        runs_m0
            .as_array()
            .unwrap()
            .iter()
            .all(|run| run["commit_sha"] == sha_m0),
        "{runs_m0}"
    );
    assert!(
        runs_m0
            .as_array()
            .unwrap()
            .iter()
            .any(|run| run["id"] == pipeline0),
        "{runs_m0}"
    );
    assert!(!runs_m0
        .as_array()
        .unwrap()
        .iter()
        .any(|run| run["id"] == pipeline1));
    let runs_m1 = h.run_json(&["-R", &repo, "--json", "ci", "runs", "--commit", &sha_m1]);
    assert!(
        runs_m1
            .as_array()
            .unwrap()
            .iter()
            .all(|run| run["commit_sha"] == sha_m1),
        "{runs_m1}"
    );
    assert!(runs_m1
        .as_array()
        .unwrap()
        .iter()
        .any(|run| run["id"] == pipeline1));
    assert!(!runs_m1
        .as_array()
        .unwrap()
        .iter()
        .any(|run| run["id"] == pipeline0));

    // Dispatch a workflow at M1: it is attributable to the stable workflow id.
    let dispatched = h.run_json(&[
        "-R",
        &repo,
        "--json",
        "workflow",
        "run",
        ".gitea/workflows/release.yml",
        "--ref",
        "refs/heads/main",
    ]);
    let workflow_pipeline = dispatched["id"].as_i64().expect("dispatch id");
    wait_for_pipeline_status(&h, &repo, workflow_pipeline, &["success"]);
    let by_workflow = h.run_json(&[
        "-R",
        &repo,
        "--json",
        "ci",
        "runs",
        "--workflow",
        "Release Dispatch",
    ]);
    let ids: Vec<i64> = by_workflow
        .as_array()
        .unwrap()
        .iter()
        .map(|run| run["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, vec![workflow_pipeline], "{by_workflow}");
    assert!(by_workflow
        .as_array()
        .unwrap()
        .iter()
        .all(|run| run["workflow_id"] == ".gitea/workflows/release.yml"));
    let by_event = h.run_json(&[
        "-R",
        &repo,
        "--json",
        "ci",
        "runs",
        "--event",
        "workflow_dispatch",
        "--commit",
        &sha_m1,
    ]);
    assert_eq!(by_event.as_array().unwrap().len(), 1);
    assert_eq!(by_event[0]["id"], workflow_pipeline);

    // PR head points at M0 (successful run), while main's newer M1 pipeline
    // failed: `pr checks` must only consider the PR's exact head commit.
    let feature_work = h.home_path.join("feature-work");
    std::fs::create_dir_all(&feature_work).unwrap();
    h.git(&feature_work, &["clone", &remote, "clone"]);
    let feature_clone = feature_work.join("clone");
    h.git(&feature_clone, &["branch", "feature", &sha_m0]);
    h.git(&feature_clone, &["push", "origin", "feature"]);
    // Pushing feature at M0 creates another pipeline on that commit; its
    // `broken` job now passes and it pauses at the manual gate. Release it so
    // the latest M0 run is successful.
    let mut latest_m0 = None;
    for _ in 0..90 {
        let runs = h.run_json(&["-R", &repo, "--json", "ci", "runs", "--commit", &sha_m0]);
        if let Some(run) = runs.as_array().and_then(|items| {
            items
                .iter()
                .filter(|item| item["id"].as_i64() != Some(pipeline0))
                .max_by_key(|item| item["id"].as_i64().unwrap_or_default())
                .cloned()
        }) {
            if run["status"] == "manual" {
                let feature_pipeline = run["id"].as_i64().unwrap();
                let feature_detail =
                    wait_for_pipeline_status(&h, &repo, feature_pipeline, &["manual"]);
                let feature_deploy = job_by_name(&feature_detail, "deploy");
                h.run_ok(&[
                    "-R",
                    &repo,
                    "ci",
                    "play",
                    &feature_pipeline.to_string(),
                    &feature_deploy["id"].as_i64().unwrap().to_string(),
                ]);
                latest_m0 = Some(feature_pipeline);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    // Even without a fresh second run, P0 itself is successful on M0.
    let head_pipeline = latest_m0.unwrap_or(pipeline0);
    wait_for_pipeline_status(&h, &repo, head_pipeline, &["success"]);

    let pr = h.run_json(&[
        "-R",
        &repo,
        "--json",
        "pr",
        "create",
        "--head",
        "feature",
        "--base",
        "main",
        "-t",
        "CI triage PR",
        "-b",
        "checks must use PR head commit only",
    ]);
    let number = pr["number"].as_i64().expect("PR number");
    let checks = h.run_json(&["-R", &repo, "--json", "pr", "checks", &number.to_string()]);
    assert_eq!(checks["head_sha"], sha_m0);
    assert_eq!(checks["status"]["state"], "success", "{checks}");
    let descriptions: Vec<String> = checks["status"]["statuses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["description"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(
        descriptions
            .iter()
            .any(|d| d.contains(&format!("#{head_pipeline} success"))),
        "{descriptions:?}"
    );
    assert!(
        !descriptions
            .iter()
            .any(|d| d.contains(&format!("#{pipeline1}"))),
        "{descriptions:?}"
    );

    cleanup(&h, &name).await;
}
