//! P1 D E2E: cross-repository pagination and non-interactive structured output
//! against a live IronForge. Every test is ignored unless run via scripts/e2e.sh.

use std::path::PathBuf;
use std::time::Duration;

use assert_cmd::Command as IfgCommand;
use ifg_client::{Client, CreateIssueOptions, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

fn e2e_url() -> String {
    std::env::var("IFG_E2E_URL").unwrap_or_else(|_| "http://localhost:8080".into())
}

fn run_id() -> String {
    format!(
        "p1d-e2e-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs()
    )
}

fn json_of(bytes: Vec<u8>) -> Value {
    serde_json::from_slice(&bytes).expect("JSON response")
}

fn anonymous_client() -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-e2e-p1d")
        .timeout(Duration::from_secs(10))
        .build()
        .expect("client builds")
}

fn pat_client(pat: &str) -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-e2e-p1d")
        .token(Secret::new(pat.to_string()))
        .timeout(Duration::from_secs(10))
        .build()
        .expect("client builds")
}

fn ifg(pat: &str, cwd: &std::path::Path, args: &[&str]) -> IfgCommand {
    let mut cmd = IfgCommand::cargo_bin("ifg").unwrap();
    cmd.current_dir(cwd)
        .env("IRONFORGE_URL", e2e_url())
        .env("IRONFORGE_PAT", pat)
        .env_remove("IFG_NO_INPUT")
        .env("XDG_CONFIG_HOME", cwd)
        .args(args);
    cmd
}

async fn wait_health() {
    let probe = anonymous_client();
    let mut last = String::new();
    for _ in 0..30 {
        match probe.health().await {
            Ok(_) => return,
            Err(error) => last = error.to_string(),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    panic!("no IronForge at {} ({last})", e2e_url());
}

async fn mint_user(label: &str) -> (String, String) {
    let username = format!("{}-{}", run_id(), label);
    let password = "Zq7!Pass-p1d-e2e";
    let body = json_of(
        anonymous_client()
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
            .expect("register"),
    );
    let jwt = body["token"].as_str().expect("register token").to_string();
    let body = json_of(
        pat_client(&jwt)
            .raw(
                Method::POST,
                "users/tokens",
                Some(&json!({"name": format!("{username}-pat"), "scopes": "repo,user"})),
            )
            .await
            .expect("pat"),
    );
    (username, body["token"].as_str().expect("token").to_string())
}

#[tokio::test]
#[ignore = "needs a live IronForge (scripts/e2e.sh)"]
async fn cross_repo_pagination_and_non_interactive_scripts() {
    wait_health().await;
    let (owner, owner_pat) = mint_user("owner").await;
    let (reviewer, reviewer_pat) = mint_user("reader").await;
    let owner_client = pat_client(&owner_pat);
    let rid = run_id();
    let first = format!("{rid}-busy");
    let second = format!("{rid}-other");
    for repo in [&first, &second] {
        let repo_body: Value = owner_client
            .send(Method::POST, "repos", Some(&json!({"name": repo})))
            .await
            .expect("create repo");
        assert!(repo_body["id"].as_i64().is_some());
    }
    let repos = [first.clone(), second.clone()];
    // 105 assigned issues in the first repo (> the old 100 candidate cap and
    // > the 8 item dashboard preview), plus 3 in a second repository.
    for i in 1..=105 {
        owner_client
            .issues(&owner, &first)
            .create(&CreateIssueOptions {
                title: format!("Busy issue {i}"),
                assignees: Some(vec![reviewer.clone()]),
                ..Default::default()
            })
            .await
            .expect("create issue");
    }
    for i in 1..=3 {
        owner_client
            .issues(&owner, &second)
            .create(&CreateIssueOptions {
                title: format!("Other issue {i}"),
                assignees: Some(vec![reviewer.clone()]),
                ..Default::default()
            })
            .await
            .expect("create issue");
    }

    // No git worktree; reviewer runs the built ifg non-interactively.
    let work = TempDir::new().unwrap();
    let cwd: PathBuf = work.path().to_path_buf();
    let out = ifg(&reviewer_pat, &cwd, &["issue", "status", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["complete"], true, "{value}");
    assert_eq!(value["sections"]["assigned_issues"]["status"], "ok");
    assert_eq!(
        value["sections"]["assigned_issues"]["items"]
            .as_array()
            .unwrap()
            .len(),
        108,
        "all pages must be collected: {value}"
    );
    assert_eq!(value["repositories"].as_array().unwrap().len(), 2);

    // Non-interactive script: jq over the aggregate object and JSONL over a
    // repository-scoped list, one projected object per line.
    let out = ifg(
        &reviewer_pat,
        &cwd,
        &[
            "issue",
            "status",
            "--jq",
            ".sections.assigned_issues.items | length",
        ],
    )
    .assert()
    .success();
    assert_eq!(
        String::from_utf8_lossy(&out.get_output().stdout).trim(),
        "108"
    );
    let out = ifg(
        &reviewer_pat,
        &cwd,
        &[
            "issue",
            "list",
            "-R",
            &format!("{owner}/{first}"),
            "--limit",
            "105",
            "--jsonl",
            "--fields",
            "number,title",
        ],
    )
    .assert()
    .success();
    let lines: Vec<Value> = String::from_utf8_lossy(&out.get_output().stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 105);
    assert!(lines
        .iter()
        .all(|line| line.get("number").is_some() && line.get("title").is_some()));

    // Org/owner filter is applied before paging; both repositories share the
    // owner namespace, so all 108 assigned issues remain visible.
    let out = ifg(
        &reviewer_pat,
        &cwd,
        &["issue", "status", "--org", &owner, "--json"],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["scope"], "org");
    assert_eq!(
        value["sections"]["assigned_issues"]["items"]
            .as_array()
            .unwrap()
            .len(),
        108
    );

    for repo in &repos {
        let _ = owner_client
            .raw(Method::DELETE, &format!("repos/{owner}/{repo}"), None)
            .await;
    }
}
