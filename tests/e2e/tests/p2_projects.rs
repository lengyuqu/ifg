//! P2 A-group real E2E: personal cross-repository projects against an isolated
//! IronForge instance.
//!
//! Run (see docs/p2-projects.md):
//!   env -u IFG_E2E_PAT -u IRONFORGE_PAT \
//!     CARGO_BIN_EXE_ifg=$PWD/target/debug/ifg IFG_E2E_URL=http://127.0.0.1:PORT \
//!     cargo test --locked -p ifg-e2e --test p2_projects -- --ignored --nocapture
//!
//! Uses two accounts, two personal private repositories and one organization,
//! puts same-number issues and pull requests from different repositories into
//! one project, and checks visibility filtering, duplicates, version conflicts,
//! close/reopen, rename/transfer/delete/path reuse, repository-limited tokens,
//! and that `ifg board` / `ifg project` stay identical.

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
        .user_agent("ifg-p2-projects-e2e")
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

fn pat_client(pat: &str) -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p2-projects-e2e")
        .token(Secret::new(pat))
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

struct Account {
    name: String,
    pat: String,
    jwt: String,
    id: i64,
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
    let raw = pat_client(&pat)
        .raw(Method::GET, "users/me", None)
        .await
        .expect("users/me");
    let me: Value = serde_json::from_slice(&raw).unwrap();
    Account {
        name: username,
        pat,
        jwt,
        id: me["id"].as_i64().expect("user id"),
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
#[ignore = "needs a live IronForge with P2 projects support"]
async fn cross_repo_projects_visibility_versions_and_legacy_board_parity() {
    let tag = run_id("e");
    let alice = register("pa", &tag).await;
    let bob = register("pb", &tag).await;
    let alice_api = pat_client(&alice.pat);
    let alice_cli = Harness::new(&alice.pat);
    let bob_cli = Harness::new(&bob.pat);

    // The server advertises the projects capability (probe for old servers).
    // The capability document is readable with the login session JWT (a
    // repository-scoped PAT would be refused by the PAT scope table).
    let (status, caps) = api(
        &pat_client(&alice.jwt),
        Method::GET,
        "collaboration/capabilities",
        None,
    )
    .await;
    assert_eq!(status, 200, "capabilities endpoint: {caps}");
    assert!(
        caps["api_capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.as_str() == Some("projects.v1")),
        "server must advertise projects.v1: {caps}"
    );
    if let Ok(expected) = std::env::var("IFG_E2E_EXPECT_BUILD_COMMIT") {
        if !expected.is_empty() {
            assert_eq!(
                caps["build_commit"],
                expected.as_str(),
                "capabilities build SHA"
            );
        }
    }

    let org = format!("org-{tag}");
    let alpha = format!("alpha-{tag}");
    let beta = format!("beta-{tag}");
    let gamma = format!("gamma-{tag}");
    let alpha_path = format!("{}/{}", alice.name, alpha);
    let beta_path = format!("{}/{}", alice.name, beta);
    let gamma_path = format!("{org}/{gamma}");

    // ── Setup: org + bob member; two personal private repos + org private repo ──
    expect_status(
        &alice_api,
        Method::POST,
        "orgs",
        Some(json!({"name": org, "display_name": "P2 Org"})),
        201,
    )
    .await;
    expect_status(
        &alice_api,
        Method::POST,
        &format!("orgs/{org}/members"),
        Some(json!({"user_id": bob.id, "role": "member"})),
        201,
    )
    .await;
    let alpha_repo = create_repo(&alice_api, &alpha, true, None).await;
    let beta_repo = create_repo(&alice_api, &beta, true, None).await;
    let gamma_repo = create_repo(&alice_api, &gamma, true, Some(&org)).await;

    let alpha_issue = create_issue_201(&alice_api, &alice.name, &alpha, "Alpha issue one").await;
    let beta_issue = create_issue_201(&alice_api, &alice.name, &beta, "Beta issue one").await;
    let gamma_issue = create_issue_201(&alice_api, &org, &gamma, "Gamma issue one").await;
    assert_eq!(alpha_issue["number"], 1);
    assert_eq!(beta_issue["number"], 1);
    assert_eq!(gamma_issue["number"], 1);
    let alpha_pr =
        seed_pr_number_one(&alice_api, &alice.pat, &alice.name, &alpha, "Alpha PR one").await;
    let beta_pr =
        seed_pr_number_one(&alice_api, &alice.pat, &alice.name, &beta, "Beta PR one").await;

    // ── Create a project without a checkout / -R, add same-number objects ──
    let project = alice_cli.json(&[
        "projects",
        "create",
        "P2 Roadmap",
        "--description",
        "cross repo",
        "--json",
    ]);
    let project_id = project["id"].as_i64().expect("project id");
    assert_eq!(project["state"], "open");
    assert_eq!(project["version"], 1);
    assert_eq!(project["item_count"], 0);

    let mut item_ids = Vec::new();
    for (repo, kind, number, expected_repo_id, expected_object_id) in [
        (
            &alpha_path,
            "issue",
            1,
            alpha_repo["id"].as_i64().unwrap(),
            alpha_issue["id"].as_i64().unwrap(),
        ),
        (
            &alpha_path,
            "pr",
            1,
            alpha_repo["id"].as_i64().unwrap(),
            alpha_pr["id"].as_i64().unwrap(),
        ),
        (
            &beta_path,
            "issue",
            1,
            beta_repo["id"].as_i64().unwrap(),
            beta_issue["id"].as_i64().unwrap(),
        ),
        (
            &beta_path,
            "pr",
            1,
            beta_repo["id"].as_i64().unwrap(),
            beta_pr["id"].as_i64().unwrap(),
        ),
        (
            &gamma_path,
            "issue",
            1,
            gamma_repo["id"].as_i64().unwrap(),
            gamma_issue["id"].as_i64().unwrap(),
        ),
    ] {
        let added = alice_cli.json(&[
            "projects",
            "item",
            "add",
            &project_id.to_string(),
            repo,
            "--type",
            kind,
            "--number",
            &number.to_string(),
            "--json",
        ]);
        assert_eq!(added["number"], 1);
        assert_eq!(added["source_repo_id"], expected_repo_id);
        assert_eq!(added["object_id"], expected_object_id);
        assert_eq!(added["status"], "todo");
        item_ids.push(added["id"].as_i64().unwrap());
    }

    // Duplicate add (same stable association) is refused.
    let duplicate = alice_cli.fail(
        &[
            "projects",
            "item",
            "add",
            &project_id.to_string(),
            &alpha_path,
            "--type",
            "issue",
            "--number",
            "1",
        ],
        1,
    );
    assert!(duplicate.contains("already in the project"), "{duplicate}");
    assert!(duplicate.contains("hint:"), "{duplicate}");

    // List + JSONL + pagination + filters + post-visibility statistics.
    let listing = alice_cli.json(&[
        "projects",
        "item",
        "list",
        &project_id.to_string(),
        "--json",
    ]);
    assert_eq!(listing["item_count"], 5);
    assert_eq!(
        listing["status_counts"],
        json!({"todo": 5, "in_progress": 0, "done": 0})
    );
    assert_eq!(listing["pagination"]["total"], 5);
    let jsonl = alice_cli.ok(&[
        "projects",
        "item",
        "list",
        &project_id.to_string(),
        "--jsonl",
    ]);
    assert_eq!(jsonl.lines().count(), 5, "{jsonl}");
    let page1 = alice_cli.json(&[
        "projects",
        "item",
        "list",
        &project_id.to_string(),
        "--limit",
        "2",
        "--page",
        "1",
        "--json",
    ]);
    let page3 = alice_cli.json(&[
        "projects",
        "item",
        "list",
        &project_id.to_string(),
        "--limit",
        "2",
        "--page",
        "3",
        "--json",
    ]);
    assert_eq!(page1["pagination"]["total"], 5);
    assert_eq!(page1["pagination"]["total_pages"], 3);
    assert_eq!(page1["data"].as_array().unwrap().len(), 2);
    assert_eq!(page3["data"].as_array().unwrap().len(), 1);
    assert_eq!(page1["item_count"], 5, "stats are not narrowed by paging");
    let all_items = alice_cli.json(&[
        "projects",
        "item",
        "list",
        &project_id.to_string(),
        "--all",
        "--json",
    ]);
    assert_eq!(all_items.as_array().unwrap().len(), 5);
    let issues_only = alice_cli.json(&[
        "projects",
        "item",
        "list",
        &project_id.to_string(),
        "--type",
        "issue",
        "--json",
    ]);
    assert_eq!(issues_only["pagination"]["total"], 3);
    assert_eq!(issues_only["item_count"], 5);
    let beta_only = alice_cli.json(&[
        "projects",
        "item",
        "list",
        &project_id.to_string(),
        "--source-repo",
        &beta_path,
        "--json",
    ]);
    assert_eq!(beta_only["pagination"]["total"], 2);

    // ── Status flow + optimistic version conflict ──
    let moved = alice_cli.json(&[
        "projects",
        "item",
        "edit",
        &project_id.to_string(),
        &item_ids[0].to_string(),
        "--status",
        "in_progress",
        "--json",
    ]);
    assert_eq!(moved["status"], "in_progress");
    assert_eq!(moved["version"], 2);
    let stale = alice_cli.fail(
        &[
            "projects",
            "item",
            "edit",
            &project_id.to_string(),
            &item_ids[0].to_string(),
            "--status",
            "done",
            "--expected-version",
            "1",
        ],
        1,
    );
    assert!(stale.contains("current version: 2"), "{stale}");
    assert!(stale.contains("hint: re-read"), "{stale}");
    let view = alice_cli.json(&["projects", "view", &project_id.to_string(), "--json"]);
    assert_eq!(
        view["status_counts"],
        json!({"todo": 4, "in_progress": 1, "done": 0})
    );

    // ── Close rejects item writes; reopen restores; remove needs --yes ──
    let beta_issue_two = create_issue_201(&alice_api, &alice.name, &beta, "Beta issue two").await;
    let closed = alice_cli.json(&["projects", "close", &project_id.to_string(), "--json"]);
    assert_eq!(closed["state"], "closed");
    assert_eq!(closed["version"], 2);
    let blocked = alice_cli.fail(
        &[
            "projects",
            "item",
            "add",
            &project_id.to_string(),
            &beta_path,
            "--type",
            "issue",
            "--number",
            &beta_issue_two["number"].to_string(),
        ],
        1,
    );
    assert!(blocked.contains("project is closed"), "{blocked}");
    let blocked_edit = alice_cli.fail(
        &[
            "projects",
            "item",
            "edit",
            &project_id.to_string(),
            &item_ids[0].to_string(),
            "--status",
            "done",
        ],
        1,
    );
    assert!(blocked_edit.contains("project is closed"), "{blocked_edit}");
    let reopened = alice_cli.json(&["projects", "reopen", &project_id.to_string(), "--json"]);
    assert_eq!(reopened["state"], "open");
    let added_two = alice_cli.json(&[
        "projects",
        "item",
        "add",
        &project_id.to_string(),
        &beta_path,
        "--type",
        "issue",
        "--number",
        &beta_issue_two["number"].to_string(),
        "--json",
    ]);
    let added_two_id = added_two["id"].as_i64().unwrap();
    alice_cli.fail(
        &[
            "projects",
            "item",
            "remove",
            &project_id.to_string(),
            &added_two_id.to_string(),
            "--no-input",
        ],
        2,
    );
    let removed = alice_cli.json(&[
        "projects",
        "item",
        "remove",
        &project_id.to_string(),
        &added_two_id.to_string(),
        "--yes",
        "--json",
    ]);
    assert_eq!(removed["removed"], true);

    // ── Account isolation: bob cannot read or touch alice's project ──
    let denied = bob_cli.fail(&["projects", "view", &project_id.to_string()], 4);
    assert!(denied.contains("access"), "{denied}");
    let bob_projects = bob_cli.json(&["projects", "list", "--json"]);
    assert!(bob_projects["data"]
        .as_array()
        .unwrap()
        .iter()
        .all(|project| project["id"] != project_id));
    bob_cli.fail(
        &[
            "projects",
            "item",
            "list",
            &project_id.to_string(),
            "--json",
        ],
        4,
    );

    // ── Org membership revocation hides the source object and its counts ──
    let bob_project = bob_cli.json(&["projects", "create", "Bob plan", "--json"]);
    let bob_project_id = bob_project["id"].as_i64().unwrap();
    let bob_gamma_item = bob_cli.json(&[
        "projects",
        "item",
        "add",
        &bob_project_id.to_string(),
        &gamma_path,
        "--type",
        "issue",
        "--number",
        "1",
        "--json",
    ]);
    let bob_gamma_item_id = bob_gamma_item["id"].as_i64().unwrap();
    assert_eq!(
        bob_cli.json(&["projects", "view", &bob_project_id.to_string(), "--json"])["item_count"],
        1
    );
    expect_status(
        &alice_api,
        Method::DELETE,
        &format!("orgs/{org}/members/{}", bob.id),
        None,
        200,
    )
    .await;
    let bob_view = bob_cli.json(&["projects", "view", &bob_project_id.to_string(), "--json"]);
    assert_eq!(
        bob_view["item_count"], 0,
        "revoked org member sees no count: {bob_view}"
    );
    assert_eq!(
        bob_view["status_counts"],
        json!({"todo": 0, "in_progress": 0, "done": 0})
    );
    let bob_items = bob_cli.json(&[
        "projects",
        "item",
        "list",
        &bob_project_id.to_string(),
        "--json",
    ]);
    assert_eq!(bob_items["pagination"]["total"], 0);
    assert!(bob_items["data"].as_array().unwrap().is_empty());
    bob_cli.fail(
        &[
            "projects",
            "item",
            "edit",
            &bob_project_id.to_string(),
            &bob_gamma_item_id.to_string(),
            "--status",
            "done",
        ],
        8,
    );
    let regrant_denied = bob_cli.fail(
        &[
            "projects",
            "item",
            "add",
            &bob_project_id.to_string(),
            &gamma_path,
            "--type",
            "issue",
            "--number",
            "1",
        ],
        4,
    );
    assert!(regrant_denied.contains("HTTP 403"), "{regrant_denied}");

    // ── Collaborator grant → rename keeps association; removal hides it ──
    expect_status(
        &alice_api,
        Method::POST,
        &format!("repos/{alpha_path}/collaborators"),
        Some(json!({"user_id": bob.id, "permission": "read"})),
        201,
    )
    .await;
    let bob_alpha_item = bob_cli.json(&[
        "projects",
        "item",
        "add",
        &bob_project_id.to_string(),
        &alpha_path,
        "--type",
        "issue",
        "--number",
        "1",
        "--json",
    ]);
    let bob_alpha_item_id = bob_alpha_item["id"].as_i64().unwrap();
    let repo_view = expect_status(
        &alice_api,
        Method::GET,
        &format!("repos/{alpha_path}"),
        None,
        200,
    )
    .await;
    let settings_version = repo_view["settings_version"].as_str().unwrap().to_string();
    let alpha_renamed = format!("{}-renamed", alpha);
    let alpha_renamed_path = format!("{}/{}", alice.name, alpha_renamed);
    expect_status(
        &alice_api,
        Method::POST,
        &format!("repos/{alpha_path}/rename"),
        Some(json!({"new_name": alpha_renamed, "expected_version": settings_version})),
        200,
    )
    .await;
    let bob_items = bob_cli.json(&[
        "projects",
        "item",
        "list",
        &bob_project_id.to_string(),
        "--json",
    ]);
    assert_eq!(
        bob_items["pagination"]["total"], 1,
        "rename keeps visibility: {bob_items}"
    );
    let row = &bob_items["data"][0];
    assert_eq!(row["id"], bob_alpha_item_id);
    assert_eq!(row["repo_name"], alpha_renamed);
    assert_eq!(row["repo_owner"], alice.name);
    assert_eq!(row["source_repo_id"], alpha_repo["id"]);
    assert_eq!(row["object_id"], alpha_issue["id"]);
    // Alice's project reports the renamed path too, without duplicating items.
    let alice_after_rename = alice_cli.json(&[
        "projects",
        "item",
        "list",
        &project_id.to_string(),
        "--json",
    ]);
    assert_eq!(
        alice_after_rename["status_counts"],
        json!({"todo": 4, "in_progress": 1, "done": 0})
    );
    let alpha_row = alice_after_rename["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == item_ids[0])
        .unwrap();
    assert_eq!(alpha_row["repo_name"], alpha_renamed);
    assert_eq!(alpha_row["source_repo_id"], alpha_repo["id"]);

    expect_status(
        &alice_api,
        Method::DELETE,
        &format!("repos/{alpha_renamed_path}/collaborators/{}", bob.id),
        None,
        204,
    )
    .await;
    let bob_items = bob_cli.json(&[
        "projects",
        "item",
        "list",
        &bob_project_id.to_string(),
        "--json",
    ]);
    assert_eq!(bob_items["pagination"]["total"], 0);
    bob_cli.fail(
        &[
            "projects",
            "item",
            "edit",
            &bob_project_id.to_string(),
            &bob_alpha_item_id.to_string(),
            "--status",
            "done",
        ],
        8,
    );

    // ── Repository transfer keeps the item attached to the same repository id ──
    expect_status(
        &alice_api,
        Method::POST,
        &format!("repos/{beta_path}/transfer"),
        Some(json!({"new_owner": org})),
        200,
    )
    .await;
    let transferred = alice_cli.json(&[
        "projects",
        "item",
        "list",
        &project_id.to_string(),
        "--source-repo",
        &format!("{org}/{beta}"),
        "--json",
    ]);
    assert_eq!(transferred["pagination"]["total"], 2, "{transferred}");
    assert!(transferred["data"]
        .as_array()
        .unwrap()
        .iter()
        .all(
            |item| item["repo_owner"] == org.as_str() && item["source_repo_id"] == beta_repo["id"]
        ));

    // ── Delete + path reuse: old items stay hidden, new repo is a new identity ──
    expect_status(
        &alice_api,
        Method::DELETE,
        &format!("repos/{alpha_renamed_path}"),
        None,
        200,
    )
    .await;
    let after_delete = alice_cli.json(&["projects", "view", &project_id.to_string(), "--json"]);
    assert_eq!(
        after_delete["item_count"], 3,
        "deleted source items hidden: {after_delete}"
    );
    assert_eq!(
        after_delete["status_counts"],
        json!({"todo": 3, "in_progress": 0, "done": 0})
    );
    alice_cli.fail(
        &[
            "projects",
            "item",
            "edit",
            &project_id.to_string(),
            &item_ids[0].to_string(),
            "--status",
            "done",
        ],
        8,
    );
    let recreated = create_repo(&alice_api, &alpha_renamed, true, None).await;
    assert_ne!(
        recreated["id"], alpha_repo["id"],
        "path reuse creates a new repo id"
    );
    let fresh_issue =
        create_issue_201(&alice_api, &alice.name, &alpha_renamed, "Fresh issue").await;
    let still_hidden = alice_cli.json(&["projects", "view", &project_id.to_string(), "--json"]);
    assert_eq!(
        still_hidden["item_count"], 3,
        "old items stay hidden after path reuse"
    );
    let fresh_item = alice_cli.json(&[
        "projects",
        "item",
        "add",
        &project_id.to_string(),
        &alpha_renamed_path,
        "--type",
        "issue",
        "--number",
        "1",
        "--json",
    ]);
    assert_eq!(fresh_item["source_repo_id"], recreated["id"]);
    assert_eq!(fresh_item["object_id"], fresh_issue["id"]);
    let fresh_item_id = fresh_item["id"].as_i64().unwrap();
    let after_reuse = alice_cli.json(&[
        "projects",
        "item",
        "list",
        &project_id.to_string(),
        "--json",
    ]);
    assert_eq!(after_reuse["item_count"], 4);
    assert_eq!(after_reuse["pagination"]["total"], 4);
    assert!(after_reuse["data"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["title"] != "Alpha issue one" && item["title"] != "Alpha PR one"));

    // ── Repository-limited PAT: per-item filtering and write denials ──
    let limited = expect_status(
        &alice_api,
        Method::POST,
        "users/tokens",
        Some(json!({
            "name": format!("{tag}-limited"),
            "scopes": "repo:write",
            "repos": [alpha_renamed_path],
        })),
        201,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let limited_cli = Harness::new(&limited);
    let limited_items = limited_cli.json(&[
        "projects",
        "item",
        "list",
        &project_id.to_string(),
        "--json",
    ]);
    assert_eq!(limited_items["pagination"]["total"], 1, "{limited_items}");
    assert_eq!(limited_items["item_count"], 1);
    assert_eq!(
        limited_items["status_counts"],
        json!({"todo": 1, "in_progress": 0, "done": 0})
    );
    assert_eq!(limited_items["data"][0]["id"], fresh_item_id);
    limited_cli.fail(
        &[
            "projects",
            "item",
            "edit",
            &project_id.to_string(),
            &item_ids[1].to_string(),
            "--status",
            "done",
        ],
        8,
    );
    limited_cli.fail(
        &[
            "projects",
            "item",
            "add",
            &project_id.to_string(),
            &format!("{org}/{beta}"),
            "--type",
            "issue",
            "--number",
            "1",
        ],
        4,
    );

    // A token limited to the old path no longer matches after the rename.
    let old_path_token = expect_status(
        &alice_api,
        Method::POST,
        "users/tokens",
        Some(json!({
            "name": format!("{tag}-old-path"),
            "scopes": "repo:write",
            "repos": [alpha_path],
        })),
        201,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let old_cli = Harness::new(&old_path_token);
    let old_list = old_cli.json(&[
        "projects",
        "item",
        "list",
        &project_id.to_string(),
        "--json",
    ]);
    assert_eq!(old_list["pagination"]["total"], 0);
    assert_eq!(old_list["item_count"], 0);

    // ── Existing repository boards stay identical for `ifg board` and `ifg project` ──
    let board = alice_cli.json(&[
        "board",
        "create",
        "Legacy Board",
        "-R",
        &alpha_renamed_path,
        "--json",
    ]);
    let board_id = board["id"].as_i64().unwrap().to_string();
    let board_list = alice_cli.ok(&["board", "list", "-R", &alpha_renamed_path, "--json"]);
    let project_list = alice_cli.ok(&["project", "list", "-R", &alpha_renamed_path, "--json"]);
    assert_eq!(
        board_list, project_list,
        "ifg project list must equal ifg board list"
    );
    let board_view = alice_cli.ok(&[
        "board",
        "view",
        &board_id,
        "-R",
        &alpha_renamed_path,
        "--json",
    ]);
    let project_view = alice_cli.ok(&[
        "project",
        "view",
        &board_id,
        "-R",
        &alpha_renamed_path,
        "--json",
    ]);
    assert_eq!(
        board_view, project_view,
        "ifg project view must equal ifg board view"
    );
    let parsed: Value = serde_json::from_str(&board_view).unwrap();
    assert_eq!(parsed["columns"].as_array().unwrap().len(), 3);
    assert_eq!(parsed["board"]["repo_id"], recreated["id"]);
    // The legacy board does not appear as a project and vice versa.
    let projects_after = alice_cli.json(&["projects", "list", "--json"]);
    assert!(projects_after["data"]
        .as_array()
        .unwrap()
        .iter()
        .all(|project| project["name"] != "Legacy Board"));
}
