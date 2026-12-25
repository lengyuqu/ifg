//! Isolated P1 project links E2E plus P2 compatibility regression.
#[path = "p2_projects.rs"]
mod p2_project_regression;

use std::path::Path;
use std::process::Command as StdCommand;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use assert_cmd::Command as IfgCommand;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

fn e2e_url() -> String {
    std::env::var("IFG_E2E_URL").unwrap_or_else(|_| "http://localhost:8080".into())
}

fn run_id(prefix: &str) -> String {
    format!(
        "{prefix}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_secs()
    )
}

fn anonymous() -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p1-project-links-e2e")
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

fn pat_client(pat: &str) -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p1-project-links-e2e")
        .token(Secret::new(pat))
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

struct Account {
    name: String,
    pat: String,
    jwt: String,
}

async fn register(prefix: &str, tag: &str) -> Account {
    let client = anonymous();
    for _ in 0..50 {
        if client.health().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let username = format!("{prefix}-{tag}");
    let raw = client
        .raw(
            Method::POST,
            "users/register",
            Some(&json!({
                "username": username,
                "email": format!("{username}@ifg.invalid"),
                "password": "Zq7!Pass-e2e-p2p",
            })),
        )
        .await
        .expect("register");
    let jwt = serde_json::from_slice::<Value>(&raw).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let raw = pat_client(&jwt)
        .raw(
            Method::POST,
            "users/tokens",
            Some(&json!({"name": format!("{tag}-pat"), "scopes": "repo,user"})),
        )
        .await
        .expect("PAT");
    let pat = serde_json::from_slice::<Value>(&raw).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    Account {
        name: username,
        pat,
        jwt,
    }
}

async fn api(client: &Client, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
    match client
        .raw_response(method.clone(), path, body.as_ref())
        .await
    {
        Ok(response) => {
            let status = response.status().as_u16();
            let bytes = response.bytes().await.unwrap_or_default();
            let value = if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap_or(Value::Null)
            };
            (status, value)
        }
        Err(error) => (error.status().unwrap_or(0), Value::Null),
    }
}

async fn expect_status(
    client: &Client,
    method: Method,
    path: &str,
    body: Option<Value>,
    expected: u16,
) -> Value {
    let (status, value) = api(client, method.clone(), path, body).await;
    assert_eq!(
        status, expected,
        "{method} {path}: expected {expected}, got {status}: {value}"
    );
    value
}

async fn create_repo(client: &Client, name: &str, is_private: bool, org: Option<&str>) -> Value {
    expect_status(
        client,
        Method::POST,
        "repos",
        Some(json!({"name": name, "is_private": is_private, "org": org, "auto_init": true})),
        201,
    )
    .await
}

async fn create_issue_201(client: &Client, owner: &str, repo: &str, title: &str) -> Value {
    let (status, body) = api(
        client,
        Method::POST,
        &format!("repos/{owner}/{repo}/issues"),
        Some(json!({"title": title})),
    )
    .await;
    assert_eq!(status, 201, "create issue in {owner}/{repo}: {body}");
    body
}

fn git(dir: &Path, args: &[&str], pat: &str) -> String {
    let output = StdCommand::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", dir.join(".ifg-e2e-no-global-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .env_remove("SSH_AUTH_SOCK")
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

/// Clone `owner/repo`, push a `feature` commit and open PR #1 via the API.
async fn seed_pr_number_one(
    client: &Client,
    pat: &str,
    owner: &str,
    repo: &str,
    title: &str,
) -> Value {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("work");
    let url = format!("{}/git/{owner}/{repo}.git", e2e_url());
    git(
        tmp.path(),
        &["clone", "-q", &url, dir.to_str().unwrap()],
        pat,
    );
    git(&dir, &["checkout", "-q", "-b", "feature"], pat);
    std::fs::write(dir.join("feature.txt"), "feature\n").unwrap();
    git(&dir, &["add", "-A"], pat);
    git(&dir, &["commit", "-q", "-m", "feature work"], pat);
    git(&dir, &["push", "-q", "origin", "feature"], pat);
    let (status, body) = api(
        client,
        Method::POST,
        &format!("repos/{owner}/{repo}/pulls"),
        Some(json!({"title": title, "head": "feature", "base": "main"})),
    )
    .await;
    assert_eq!(status, 201, "create PR in {owner}/{repo}: {body}");
    assert_eq!(body["number"], 1, "expected PR #1: {body}");
    body
}

struct Harness {
    home: TempDir,
    pat: String,
}

impl Harness {
    fn new(pat: &str) -> Self {
        Self {
            home: TempDir::new().unwrap(),
            pat: pat.to_string(),
        }
    }

    fn ifg_with_pat(&self, pat: &str, args: &[&str]) -> assert_cmd::assert::Assert {
        let mut command = IfgCommand::cargo_bin("ifg").unwrap();
        command
            .current_dir(self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path())
            .env("HOME", self.home.path())
            .env("IRONFORGE_URL", e2e_url())
            .env("IRONFORGE_PAT", pat)
            .env_remove("IFG_NO_INPUT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .env_remove("IFG_E2E_PAT")
            .env("GIT_TERMINAL_PROMPT", "0")
            .timeout(Duration::from_secs(90))
            .args(args);
        command.assert()
    }

    fn ok(&self, args: &[&str]) -> String {
        let assert = self.ifg_with_pat(&self.pat, args).success();
        String::from_utf8_lossy(&assert.get_output().stdout).into_owned()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).expect("JSON stdout")
    }

    fn fail(&self, args: &[&str], code: i32) -> String {
        let assert = self.ifg_with_pat(&self.pat, args).code(code);
        String::from_utf8_lossy(&assert.get_output().stderr).into_owned()
    }
}

#[tokio::test]
#[ignore = "needs an isolated IronForge instance"]
async fn selectors_item_view_and_issue_membership() {
    let tag = run_id("links");
    let alice = register("pl", &tag).await;
    let (status, capabilities) = api(
        &pat_client(&alice.jwt),
        Method::GET,
        "collaboration/capabilities",
        None,
    )
    .await;
    assert_eq!(status, 200);
    if let Ok(expected) = std::env::var("IFG_E2E_EXPECT_BUILD_COMMIT") {
        assert_eq!(
            capabilities["build_commit"].as_str(),
            Some(expected.as_str())
        );
        assert_eq!(capabilities["build_dirty"], false);
        eprintln!("build_commit={expected} build_dirty=false");
    }
    let api = pat_client(&alice.pat);
    let cli = Harness::new(&alice.pat);
    let repo_name = format!("r-{tag}");
    let repo_path = format!("{}/{repo_name}", alice.name);
    create_repo(&api, &repo_name, true, None).await;
    create_issue_201(&api, &alice.name, &repo_name, "Linked issue").await;
    let first = cli.json(&["projects", "create", "Plan", "--json"]);
    let id = first["id"].as_i64().unwrap().to_string();
    let second = cli.json(&["projects", "create", &id, "--json"]);
    let other_id = second["id"].as_i64().unwrap();
    assert_ne!(first["id"], second["id"]);
    let explicit = format!("name:{id}");
    assert_eq!(
        cli.json(&["projects", "view", &explicit, "--json"])["id"],
        other_id
    );
    assert_eq!(
        cli.json(&["projects", "view", &id, "--json"])["id"],
        first["id"]
    );
    let item = cli.json(&[
        "projects", "item", "add", &explicit, &repo_path, "--type", "issue", "--number", "1",
        "--json",
    ]);
    let item_id = item["id"].as_i64().unwrap().to_string();
    assert_eq!(
        cli.json(&["projects", "item", "view", &explicit, &item_id, "--json"])["id"],
        item["id"]
    );
    let issue = cli.json(&[
        "issue",
        "view",
        "1",
        "-R",
        &repo_path,
        "--projects",
        "--json",
    ]);
    assert_eq!(issue["projects"][0]["item_id"], item["id"]);

    let archived = cli.json(&["projects", "item", "archive", &explicit, &item_id, "--json"]);
    assert_eq!(archived["archived"], true);
    if let Ok(container) = std::env::var("IFG_E2E_CONTAINER") {
        assert!(
            container.starts_with("ifg-p1-project-links-e2e-"),
            "restart is restricted to this test's disposable container"
        );
        let status = StdCommand::new("docker")
            .args(["restart", &container])
            .status()
            .expect("restart disposable server");
        assert!(status.success());
        let mut ready = false;
        for _ in 0..100 {
            if anonymous().health().await.is_ok() {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(ready, "disposable server did not restart");
        let after_restart = cli.json(&["projects", "item", "view", &explicit, &item_id, "--json"]);
        assert_eq!(after_restart["archived"], true);
        assert_eq!(after_restart["version"], archived["version"]);
    }
    let page = cli.json(&[
        "projects",
        "item",
        "list",
        &explicit,
        "--archived",
        "true",
        "--object-state",
        "open",
        "--json",
    ]);
    assert_eq!(page["pagination"]["total"], 1);
    assert_eq!(
        cli.json(&["projects", "item", "restore", &explicit, &item_id, "--json"])["archived"],
        false
    );

    let first_selector = format!("id:{id}");
    let created = cli.json(&[
        "issue",
        "create",
        "-R",
        &repo_path,
        "-t",
        "New linked issue",
        "--project",
        &first_selector,
        "--json",
    ]);
    let new_number = created["number"].as_i64().unwrap().to_string();
    let links = cli.json(&[
        "issue",
        "view",
        &new_number,
        "-R",
        &repo_path,
        "--projects",
        "--json",
    ]);
    assert_eq!(links["projects"][0]["project_id"], first["id"]);
    cli.json(&[
        "issue",
        "edit",
        &new_number,
        "-R",
        &repo_path,
        "--add-project",
        &explicit,
        "--title",
        "Updated linked issue",
        "--json",
    ]);
    let links = cli.json(&[
        "issue",
        "view",
        &new_number,
        "-R",
        &repo_path,
        "--projects",
        "--json",
    ]);
    assert_eq!(links["projects"].as_array().unwrap().len(), 2);
    cli.json(&[
        "issue",
        "edit",
        &new_number,
        "-R",
        &repo_path,
        "--remove-project",
        &explicit,
        "--json",
    ]);

    cli.json(&["projects", "close", &first_selector, "--json"]);
    let closed_error = cli.fail(
        &[
            "issue",
            "edit",
            "1",
            "-R",
            &repo_path,
            "--add-project",
            &first_selector,
        ],
        2,
    );
    assert!(closed_error.contains("closed"));
    cli.json(&["projects", "reopen", &first_selector, "--json"]);

    seed_pr_number_one(&api, &alice.pat, &alice.name, &repo_name, "Linked PR").await;
    cli.json(&[
        "pr",
        "edit",
        "1",
        "-R",
        &repo_path,
        "--title",
        "Updated PR",
        "--add-project",
        &first_selector,
        "--json",
    ]);
    let pr = cli.json(&["pr", "view", "1", "-R", &repo_path, "--projects", "--json"]);
    assert_eq!(pr["projects"][0]["project_id"], first["id"]);
    cli.json(&[
        "pr",
        "edit",
        "1",
        "-R",
        &repo_path,
        "--remove-project",
        &first_selector,
        "--json",
    ]);
    let pr = cli.json(&["pr", "view", "1", "-R", &repo_path, "--projects", "--json"]);
    assert!(pr["projects"].as_array().unwrap().is_empty());
    cli.json(&[
        "pr",
        "edit",
        "1",
        "-R",
        &repo_path,
        "--add-project",
        &first_selector,
        "--json",
    ]);

    let target_name = format!("target-{tag}");
    let target_path = format!("{}/{target_name}", alice.name);
    create_repo(&api, &target_name, true, None).await;
    create_issue_201(&api, &alice.name, &target_name, "Same number in target").await;
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    let git_url = format!("{}/git/{target_path}.git", e2e_url());
    git(
        tmp.path(),
        &["clone", "-q", &git_url, work.to_str().unwrap()],
        &alice.pat,
    );
    git(&work, &["checkout", "-q", "-b", "feature"], &alice.pat);
    std::fs::write(work.join("feature.txt"), "feature\n").unwrap();
    git(&work, &["add", "-A"], &alice.pat);
    git(&work, &["commit", "-q", "-m", "feature"], &alice.pat);
    git(&work, &["push", "-q", "origin", "feature"], &alice.pat);
    let new_pr = cli.json(&[
        "pr",
        "create",
        "-R",
        &target_path,
        "--head",
        "feature",
        "--base",
        "main",
        "-t",
        "Created linked PR",
        "--project",
        &first_selector,
        "--json",
    ]);
    let pr_number = new_pr["number"].as_i64().unwrap().to_string();
    let pr_view = cli.json(&[
        "pr",
        "view",
        &pr_number,
        "-R",
        &target_path,
        "--projects",
        "--json",
    ]);
    assert_eq!(pr_view["projects"][0]["project_id"], first["id"]);
    let moved = cli.json(&[
        "issue",
        "transfer",
        "1",
        &target_path,
        "-R",
        &repo_path,
        "--yes",
        "--json",
    ]);
    let moved_number = moved["number"].as_i64().unwrap().to_string();
    let destination = cli.json(&[
        "issue",
        "view",
        &moved_number,
        "-R",
        &target_path,
        "--projects",
        "--json",
    ]);
    assert_eq!(destination["id"], issue["id"]);
    assert_eq!(destination["projects"][0]["item_id"], item["id"]);
    let returned = cli.json(&[
        "issue",
        "transfer",
        &moved_number,
        &repo_path,
        "-R",
        &target_path,
        "--yes",
        "--json",
    ]);
    let returned_number = returned["number"].as_i64().unwrap().to_string();
    let final_view = cli.json(&[
        "issue",
        "view",
        &returned_number,
        "-R",
        &repo_path,
        "--projects",
        "--json",
    ]);
    assert_eq!(final_view["id"], issue["id"]);
    assert_eq!(final_view["projects"][0]["item_id"], item["id"]);
}
