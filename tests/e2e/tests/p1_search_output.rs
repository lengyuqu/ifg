//! P1 C isolated search integration against a disposable IronForge instance.
#![allow(dead_code)]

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

fn run_id(tag: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!(
        "p1a-{tag}-{}{:02}",
        nanos % 100_000_000,
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn anonymous() -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p1a-pr-e2e")
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

fn pat_client(pat: &str) -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p1a-pr-e2e")
        .token(Secret::new(pat))
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

struct User {
    name: String,
    pat: String,
    home: TempDir,
    client: Client,
}

impl User {
    fn ifg(&self) -> IfgCommand {
        let mut cmd = IfgCommand::cargo_bin("ifg").unwrap();
        cmd.env("XDG_CONFIG_HOME", self.home.path())
            .env("IRONFORGE_URL", e2e_url())
            .env("IRONFORGE_PAT", &self.pat)
            .env_remove("IFG_NO_INPUT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .timeout(Duration::from_secs(120));
        cmd
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let output = self.ifg().args(args).output().unwrap();
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        )
    }

    fn run_stdin(&self, args: &[&str], stdin: &str) -> (i32, String, String) {
        let output = self
            .ifg()
            .args(args)
            .write_stdin(stdin.to_string())
            .output()
            .unwrap();
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, stdout, stderr) = self.run(args);
        assert_eq!(code, 0, "ifg {args:?} failed: {stderr}");
        stdout
    }

    fn json(&self, args: &[&str]) -> Value {
        let stdout = self.ok(args);
        serde_json::from_str(&stdout)
            .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {stdout}"))
    }
}

async fn register(tag: &str) -> User {
    let client = anonymous();
    let mut healthy = false;
    for _ in 0..30 {
        if client.health().await.is_ok() {
            healthy = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(healthy, "no IronForge at {}", e2e_url());
    let id = run_id(tag);
    let username = format!("{id}-u");
    let password = "Zq7!Pass-p1a-e2e";
    let registered = client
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
        .expect("register");
    let registered: Value = serde_json::from_slice(&registered).unwrap();
    let jwt = registered["token"].as_str().expect("jwt").to_string();
    let created = pat_client(&jwt)
        .raw(
            Method::POST,
            "users/tokens",
            Some(&json!({"name": format!("{id}-pat"), "scopes": "repo,user"})),
        )
        .await
        .expect("create PAT");
    let created: Value = serde_json::from_slice(&created).unwrap();
    let pat = created["token"].as_str().expect("pat").to_string();
    User {
        name: username,
        client: pat_client(&pat),
        pat,
        home: TempDir::new().unwrap(),
    }
}

fn git(dir: &Path, args: &[&str], pat: &str) -> String {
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
        .env("GIT_CONFIG_VALUE_0", format!("Authorization: Bearer {pat}"))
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

fn clone_repo(user: &User, owner: &str, repo: &str, dir: &Path) {
    let parent = dir.parent().unwrap();
    std::fs::create_dir_all(parent).unwrap();
    let url = format!("{}/git/{owner}/{repo}.git", e2e_url());
    git(
        parent,
        &["clone", "-q", &url, dir.to_str().unwrap()],
        &user.pat,
    );
}

fn write_file(dir: &Path, path: &str, content: &str) {
    let target = dir.join(path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(target, content).unwrap();
}

fn commit_on_branch(dir: &Path, branch: &str, path: &str, content: &str, message: &str, pat: &str) {
    let current = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"], pat);
    if current != branch {
        let exists = git(dir, &["branch", "--list", branch], pat);
        if exists.is_empty() {
            git(dir, &["checkout", "-q", "-b", branch], pat);
        } else {
            git(dir, &["checkout", "-q", branch], pat);
        }
    }
    write_file(dir, path, content);
    git(dir, &["add", "-A"], pat);
    git(dir, &["commit", "-q", "-m", message], pat);
    git(dir, &["push", "-q", "origin", branch], pat);
}

async fn api(user: &User, method: Method, path: &str, body: Option<Value>) -> Value {
    let bytes = user
        .client
        .raw(method, path, body.as_ref())
        .await
        .unwrap_or_else(|error| panic!("{path}: {error}"));
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }
}

async fn api_status(user: &User, method: Method, path: &str, body: Option<Value>) -> u16 {
    match user.client.raw(method, path, body.as_ref()).await {
        Ok(_) => 200,
        Err(error) => error.status().unwrap_or(0),
    }
}

async fn create_repo(user: &User, name: &str, private: bool) -> String {
    let value = api(
        user,
        Method::POST,
        "repos",
        Some(json!({"name": name, "is_private": private, "auto_init": true})),
    )
    .await;
    assert_eq!(value["name"], name, "create repo {name}: {value}");
    format!("{}/{}", user.name, name)
}

async fn create_pr(user: &User, repo: &str, head: &str, base: &str, title: &str) -> i64 {
    let value = user.json(&[
        "-R", repo, "pr", "create", "--head", head, "--base", base, "-t", title, "--json",
    ]);
    value["number"].as_i64().expect("PR number")
}

fn request_count() -> u64 {
    let response = StdCommand::new("curl")
        .args([
            "-q",
            "--fail",
            "--silent",
            "--show-error",
            "--noproxy",
            "*",
            "--max-time",
            "5",
            &format!("{}/metrics", e2e_url()),
        ])
        .output()
        .expect("curl is required for the isolated E2E");
    assert!(response.status.success(), "metrics request failed");
    let metrics = String::from_utf8(response.stdout).unwrap();
    metrics
        .lines()
        .filter(|line| {
            line.starts_with("http_requests_total{") && !line.contains("route=\"/health\"")
        })
        .map(|line| {
            line.split_whitespace()
                .last()
                .unwrap()
                .parse::<u64>()
                .unwrap()
        })
        .sum()
}

fn temp_dir() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("repo");
    (dir, path)
}

#[tokio::test]
#[ignore = "needs a disposable IronForge built from the P1 C server commit"]
async fn search_filters_and_explicit_cross_repository_scope() {
    let user = register("search").await;
    let mut scopes = Vec::new();
    let mut first_number = 0;
    let mut keep = Vec::new();
    for n in 0..2 {
        let name = run_id(&format!("repo{n}"));
        let repo = create_repo(&user, &name, true).await;
        let (temp, dir) = temp_dir();
        clone_repo(&user, &user.name, &name, &dir);
        commit_on_branch(
            &dir,
            "feature",
            "needle.rs",
            "// ifg-p1c-needle\n",
            "ifg-p1c-commit",
            &user.pat,
        );
        std::fs::write(dir.join("binary.dat"), b"\0ifg-p1c-needle\0").unwrap();
        for index in 0..50 {
            std::fs::write(
                dir.join(format!("filler-{index:02}.txt")),
                format!("ordinary fixture {index}\n"),
            )
            .unwrap();
        }
        git(&dir, &["add", "-A"], &user.pat);
        git(&dir, &["commit", "-q", "-m", "binary fixture"], &user.pat);
        git(&dir, &["push", "-q", "origin", "feature"], &user.pat);
        let number = create_pr(&user, &repo, "feature", "main", "P1 search fixture").await;
        if n == 0 {
            first_number = number;
            api(
                &user,
                Method::POST,
                &format!("repos/{repo}/pulls/{number}/assignees"),
                Some(json!({"assignees":[user.name]})),
            )
            .await;
        }
        keep.push(temp);
        scopes.push(repo);
    }
    let capabilities = api(
        &user,
        Method::GET,
        &format!("repos/{}/collaboration/capabilities", scopes[0]),
        None,
    )
    .await;
    if let Ok(expected) = std::env::var("IFG_E2E_EXPECTED_COMMIT") {
        assert_eq!(capabilities["build_commit"], expected);
        assert_eq!(capabilities["build_dirty"], false);
    }
    println!(
        "server provenance: build_commit={}, build_dirty={}",
        capabilities["build_commit"], capabilities["build_dirty"]
    );
    user.ok(&["-R", &scopes[0], "repo", "edit", "--add-topic", "p1csearch"]);
    let repositories = user.json(&[
        "-R",
        &scopes[0],
        "search",
        "repos",
        "--topic",
        "p1csearch",
        "--stars",
        "0",
        "--json",
    ]);
    assert_eq!(repositories["total"], 1, "{repositories}");
    api(
        &user,
        Method::POST,
        &format!("ai/repos/{}/index", scopes[0]),
        Some(json!({})),
    )
    .await;
    let language = user.json(&[
        "-R",
        &scopes[0],
        "search",
        "repos",
        "--language",
        "Markdown",
        "--json",
    ]);
    assert_eq!(language["total"], 1, "{language}");
    api(
        &user,
        Method::POST,
        &format!("repos/{}/archive", scopes[1]),
        None,
    )
    .await;
    let archived = user.json(&[
        "-R",
        &scopes[1],
        "search",
        "repos",
        "--archived=true",
        "--json",
    ]);
    assert_eq!(archived["total"], 1, "{archived}");
    user.ifg()
        .args([
            "-R",
            &scopes[0],
            "search",
            "repos",
            "topic:p1csearch",
            "--topic",
            "another",
            "--json",
        ])
        .assert()
        .failure()
        .stdout("");
    let assigned = user.json(&["search", "prs", "--assignee", "@me", "--json"]);
    assert!(assigned["results"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["number"] == first_number
            && row["repo_name"] == scopes[0].split('/').nth(1).unwrap()));
    let unassigned = user.json(&["-R", &scopes[1], "search", "prs", "--no-assignee", "--json"]);
    assert_eq!(unassigned["total"], 1);
    let agent = api(
        &user,
        Method::POST,
        "agents",
        Some(json!({"name":run_id("bot")})),
    )
    .await;
    let agent_name = agent["username"].as_str().unwrap();
    api(
        &user,
        Method::POST,
        &format!("repos/{}/collaborators", scopes[0]),
        Some(json!({"username":agent_name,"permission":"write"})),
    )
    .await;
    let agent_token = api(
        &user,
        Method::POST,
        &format!("agents/{agent_name}/tokens"),
        Some(json!({"name":"search-review", "scopes":"repo"})),
    )
    .await;
    pat_client(agent_token["token"].as_str().unwrap())
        .raw(
            Method::POST,
            &format!("repos/{}/pulls/{first_number}/reviews", scopes[0]),
            Some(&json!({"action":"request_changes","body":"agent review"})),
        )
        .await
        .expect("agent review");
    let reviewed = user.json(&["search", "prs", "--reviewed-by", agent_name, "--json"]);
    assert_eq!(reviewed["total"], 1);
    let needs_review = user.json(&[
        "search",
        "prs",
        "--review-status",
        "review_required",
        "--json",
    ]);
    assert!(needs_review["results"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["number"] == first_number
            && row["repo_name"] == scopes[0].split('/').nth(1).unwrap()));
    let before_requests = request_count();
    let started = std::time::Instant::now();
    let code = user.json(&[
        "search",
        "code",
        "ifg-p1c-needle",
        "--ref",
        "feature",
        "--scope-repo",
        &scopes[0],
        "--scope-repo",
        &scopes[1],
        "--json",
    ]);
    let elapsed = started.elapsed();
    let observed_requests = request_count()
        .saturating_sub(before_requests)
        .saturating_sub(1);
    println!("cross-repo code fixture: repositories=2, files>=104, requests={observed_requests}, elapsed_ms={}", elapsed.as_millis());
    assert_eq!(observed_requests, 6);
    assert_eq!(code["total"], 2, "{code}");
    assert!(code["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|hit| hit["commit_sha"]
            .as_str()
            .is_some_and(|sha| sha.len() == 40)));
    let jsonl = user.ok(&[
        "search",
        "code",
        "ifg-p1c-needle",
        "--ref",
        "feature",
        "--scope-repo",
        &scopes[0],
        "--scope-repo",
        &scopes[1],
        "--items",
        "--fields",
        "repository,commit_sha",
        "--strict-fields",
        "--jsonl",
    ]);
    assert_eq!(jsonl.lines().count(), 2);
    let jq = user.ok(&[
        "search",
        "code",
        "ifg-p1c-needle",
        "--ref",
        "feature",
        "--scope-repo",
        &scopes[0],
        "--scope-repo",
        &scopes[1],
        "--items",
        "--jq",
        "length",
    ]);
    assert_eq!(jq.trim(), "2");
    let commits = user.json(&[
        "search",
        "commits",
        "ifg-p1c-commit",
        "--ref",
        "feature",
        "--scope-repo",
        &scopes[0],
        "--scope-repo",
        &scopes[1],
        "--items",
        "--json",
    ]);
    assert_eq!(commits.as_array().unwrap().len(), 2, "{commits}");
    assert_ne!(commits[0]["repository"], commits[1]["repository"]);
    let limited = api(
        &user,
        Method::POST,
        "users/tokens",
        Some(json!({"name": run_id("limited"), "scopes":"repo:read", "repos":[scopes[0]]})),
    )
    .await;
    let limited_pat = limited["token"].as_str().unwrap();
    for kind in ["code", "commits"] {
        let needle = if kind == "code" {
            "ifg-p1c-needle"
        } else {
            "ifg-p1c-commit"
        };
        user.ifg()
            .env("IRONFORGE_PAT", limited_pat)
            .args([
                "search",
                kind,
                needle,
                "--ref",
                "feature",
                "--scope-repo",
                &scopes[0],
                "--json",
            ])
            .assert()
            .success();
    }
    user.ifg()
        .env("IRONFORGE_PAT", limited_pat)
        .args([
            "search",
            "code",
            "ifg-p1c-needle",
            "--ref",
            "feature",
            "--scope-repo",
            &scopes[0],
            "--scope-repo",
            &scopes[1],
            "--json",
        ])
        .assert()
        .failure()
        .stdout("");

    let reader = register("reader").await;
    let reader_info = api(&reader, Method::GET, "users/me", None).await;
    let reader_id = reader_info["id"].as_i64().unwrap();
    api(
        &user,
        Method::POST,
        &format!("repos/{}/collaborators", scopes[0]),
        Some(json!({"username":reader.name,"permission":"read"})),
    )
    .await;
    let assignment = api(
        &user,
        Method::POST,
        &format!("repos/{}/pulls/{first_number}/assignees", scopes[0]),
        Some(json!({"assignees":[reader.name]})),
    )
    .await;
    assert_eq!(assignment["assignees"].as_array().unwrap().len(), 2);
    let secondary = user.json(&[
        "-R",
        &scopes[0],
        "search",
        "prs",
        "--assignee",
        &reader.name,
        "--json",
    ]);
    assert_eq!(secondary["total"], 1, "{secondary}");
    api(
        &user,
        Method::POST,
        &format!("repos/{}/pulls/{first_number}/reviewers", scopes[0]),
        Some(json!({"username": reader.name})),
    )
    .await;
    let requested = user.json(&[
        "-R",
        &scopes[0],
        "search",
        "prs",
        "--review-requested",
        &reader.name,
        "--json",
    ]);
    assert_eq!(requested["total"], 1, "{requested}");
    let visible = reader.json(&[
        "search",
        "code",
        "ifg-p1c-needle",
        "--ref",
        "feature",
        "--scope-repo",
        &scopes[0],
        "--json",
    ]);
    assert_eq!(visible["total"], 1);
    api(
        &user,
        Method::DELETE,
        &format!("repos/{}/collaborators/{reader_id}", scopes[0]),
        None,
    )
    .await;
    reader
        .ifg()
        .args([
            "search",
            "code",
            "ifg-p1c-needle",
            "--ref",
            "feature",
            "--scope-repo",
            &scopes[0],
            "--json",
        ])
        .assert()
        .failure()
        .stdout("");
    drop(keep);
}
