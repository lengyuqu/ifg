//! Isolated P1 B acceptance; requires a disposable server built from this branch.
use assert_cmd::Command;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

#[tokio::test]
#[ignore = "requires a disposable IronForge with P1 B support"]
async fn issue_close_pr_lock_and_branch_cleanup() {
    let url = std::env::var("IFG_E2E_URL").expect("IFG_E2E_URL is required");
    assert!(
        std::env::var_os("IFG_E2E_PAT").is_none(),
        "external PAT must be cleared"
    );
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 100_000_000;
    let user = format!("p1b-{suffix}");
    let anonymous = Client::builder(&url)
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    let registration = anonymous.raw(Method::POST, "users/register", Some(&json!({"username":user,"email":format!("{user}@example.invalid"),"password":"temporary-P1b-48!"}))).await.unwrap();
    let jwt = serde_json::from_slice::<Value>(&registration).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let logged_in = Client::builder(&url)
        .token(Secret::new(jwt))
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    let token = logged_in
        .raw(
            Method::POST,
            "users/tokens",
            Some(&json!({"name":"p1b", "scopes":"repo,user"})),
        )
        .await
        .unwrap();
    let pat = serde_json::from_slice::<Value>(&token).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let client = Client::builder(&url)
        .token(Secret::new(pat.clone()))
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    let capabilities = logged_in
        .raw(Method::GET, "collaboration/capabilities", None)
        .await
        .unwrap();
    let capabilities: Value = serde_json::from_slice(&capabilities).unwrap();
    let expected_build =
        std::env::var("IFG_E2E_BUILD_COMMIT").expect("IFG_E2E_BUILD_COMMIT is required");
    assert_eq!(capabilities["build_commit"], expected_build);
    assert_eq!(capabilities["build_dirty"], false);
    eprintln!("isolated server build_commit={expected_build} build_dirty=false");
    let home = TempDir::new().unwrap();
    let run = |args: &[&str]| -> Value {
        let mut command = Command::cargo_bin("ifg").unwrap();
        let result = command
            .env("IRONFORGE_URL", &url)
            .env("IRONFORGE_PAT", &pat)
            .env("XDG_CONFIG_HOME", home.path())
            .env_remove("IFG_E2E_PAT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .args(["--no-input", "--json"])
            .args(args)
            .assert()
            .success();
        serde_json::from_slice(&result.get_output().stdout).unwrap()
    };
    let repo_name = format!("repo-{suffix}");
    let repo = format!("{user}/{repo_name}");
    run(&["repo", "create", &repo_name, "--private", "--init"]);
    // A + B: closing, retrying and reopening must update project filters
    // without replacing the project item, even across a server restart.
    let project = run(&["projects", "create", &format!("Review-{suffix}")]);
    let selector = format!("id:{}", project["id"]);
    let first = run(&[
        "-R",
        &repo,
        "issue",
        "create",
        "-t",
        "first",
        "--project",
        &selector,
    ]);
    let first_id = first["id"].clone();
    let filtered = |state: &str| {
        run(&[
            "projects",
            "item",
            "list",
            &selector,
            "--object-state",
            state,
        ])
    };
    let original = filtered("open")["data"][0].clone();
    assert_eq!(original["object_id"], first_id);
    let second = run(&["-R", &repo, "issue", "create", "-t", "second"]);
    let first = first["number"].as_i64().unwrap().to_string();
    let second = second["number"].as_i64().unwrap().to_string();
    let closed = run(&[
        "-R",
        &repo,
        "issue",
        "close",
        &first,
        "--duplicate-of",
        &second,
        "--comment",
        "duplicate",
    ]);
    assert_eq!(closed["close_reason"], "duplicate");
    let container = std::env::var("IFG_E2E_CONTAINER").expect("IFG_E2E_CONTAINER is required");
    assert!(
        container.starts_with("ifg-p1-issue-pr-actions-e2e-"),
        "refusing to restart an unrelated container"
    );
    let restarted = std::process::Command::new("docker")
        .args(["restart", &container])
        .output()
        .unwrap();
    assert!(restarted.status.success(), "isolated server restart failed");
    let mut healthy = false;
    for _ in 0..60 {
        if anonymous.health().await.is_ok() {
            healthy = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(
        healthy,
        "isolated server did not become healthy after restart"
    );
    let retried = run(&[
        "-R",
        &repo,
        "issue",
        "close",
        &first,
        "--duplicate-of",
        &second,
        "--comment",
        "duplicate",
    ]);
    assert_eq!(retried["close_reason"], "duplicate");
    let comments = client
        .raw(
            Method::GET,
            &format!("repos/{repo}/issues/{first}/comments"),
            None,
        )
        .await
        .unwrap();
    let comments: Value = serde_json::from_slice(&comments).unwrap();
    assert_eq!(
        comments["data"]
            .as_array()
            .map(Vec::len)
            .or_else(|| comments.as_array().map(Vec::len)),
        Some(1)
    );
    let closed_items = filtered("closed");
    assert_eq!(closed_items["pagination"]["total"], 1);
    assert_eq!(closed_items["data"][0]["id"], original["id"]);
    assert_eq!(filtered("open")["pagination"]["total"], 0);
    run(&["-R", &repo, "issue", "reopen", &first]);
    assert_eq!(filtered("closed")["pagination"]["total"], 0);
    assert_eq!(filtered("open")["data"][0]["id"], original["id"]);
    let content_path = format!("repos/{repo}/contents/a.txt");
    client
        .raw(
            Method::POST,
            &content_path,
            Some(&json!({"content":"YQ==","message":"a","branch":"feature"})),
        )
        .await
        .unwrap();
    let pr = client
        .raw(
            Method::POST,
            &format!("repos/{repo}/pulls"),
            Some(&json!({"title":"test","head":"feature","base":"main"})),
        )
        .await
        .unwrap();
    let pr = serde_json::from_slice::<Value>(&pr).unwrap()["number"]
        .as_i64()
        .unwrap()
        .to_string();
    run(&[
        "-R",
        &repo,
        "tag",
        "create",
        "feature",
        "--from",
        "refs/heads/feature",
    ]);
    let ls_remote = |repository: &str, reference: &str| {
        let remote = format!("{}/git/{repository}.git", url.trim_end_matches('/'));
        let output = std::process::Command::new("git")
            .args(["ls-remote", "--refs", &remote, reference])
            .env("GIT_TERMINAL_PROMPT", "0")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_ASKPASS")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", url.trim_end_matches('/')),
            )
            .env("GIT_CONFIG_VALUE_0", format!("Authorization: Bearer {pat}"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git ls-remote failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(!ls_remote(&repo, "refs/heads/feature").is_empty());
    assert!(!ls_remote(&repo, "refs/tags/feature").is_empty());
    let reviewer = format!("p1br-{suffix}");
    let registration = anonymous.raw(Method::POST, "users/register", Some(&json!({"username":reviewer,"email":format!("{reviewer}@example.invalid"),"password":"temporary-P1b-48!"}))).await.unwrap();
    let reviewer_jwt = serde_json::from_slice::<Value>(&registration).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let reviewer_session = Client::builder(&url)
        .token(Secret::new(reviewer_jwt))
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    let reviewer_token = reviewer_session
        .raw(
            Method::POST,
            "users/tokens",
            Some(&json!({"name":"p1b-reviewer", "scopes":"repo,user"})),
        )
        .await
        .unwrap();
    let reviewer_token = serde_json::from_slice::<Value>(&reviewer_token).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let reviewer_client = Client::builder(&url)
        .token(Secret::new(reviewer_token))
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    client
        .raw(
            Method::POST,
            &format!("repos/{repo}/collaborators"),
            Some(&json!({"username":reviewer,"permission":"read"})),
        )
        .await
        .unwrap();
    client
        .raw(
            Method::POST,
            &format!("repos/{repo}/pulls/{pr}/reviewers"),
            Some(&json!({"username":reviewer})),
        )
        .await
        .unwrap();
    // B + C + D: a rejected review must leave neither a searchable vote
    // nor an event. A committed approval should be visible exactly once.
    let cursor = run(&["-R", &repo, "events", "list"])["next_cursor"]
        .as_i64()
        .unwrap()
        .to_string();
    let review_events = || {
        run(&[
            "-R",
            &repo,
            "events",
            "list",
            "--since",
            &cursor,
            "--kind",
            "pull_request.review",
        ])
    };
    let approved = || {
        run(&[
            "-R",
            &repo,
            "search",
            "prs",
            "--reviewed-by",
            &reviewer,
            "--review-status",
            "approved",
        ])
    };
    run(&["-R", &repo, "pr", "lock", &pr]);
    let denied = reviewer_client
        .raw(
            Method::POST,
            &format!("repos/{repo}/pulls/{pr}/reviews"),
            Some(&json!({"action":"approve","body":"review"})),
        )
        .await
        .unwrap_err();
    assert_eq!(denied.status(), Some(403));
    assert_eq!(review_events()["events"], json!([]));
    assert_eq!(approved()["total"], 0);
    run(&["-R", &repo, "pr", "unlock", &pr]);
    reviewer_client
        .raw(
            Method::POST,
            &format!("repos/{repo}/pulls/{pr}/reviews"),
            Some(&json!({"action":"approve","body":"review"})),
        )
        .await
        .unwrap();
    let recorded = review_events();
    assert_eq!(recorded["events"].as_array().unwrap().len(), 1);
    assert_eq!(recorded["events"][0]["payload"]["action"], "approve");
    assert_eq!(approved()["total"], 1);
    let result = run(&[
        "-R",
        &repo,
        "pr",
        "close",
        &pr,
        "--comment",
        "done",
        "--delete-branch",
        "--yes",
    ]);
    assert_eq!(result["pull_request"]["state"], "closed");
    assert_eq!(result["branch_deletion"]["ok"], true);
    assert!(ls_remote(&repo, "refs/heads/feature").is_empty());
    assert!(!ls_remote(&repo, "refs/tags/feature").is_empty());

    // A fork and its target can have the same branch name. The target owner's
    // first attempt is refused until the fork owner grants source write access.
    client
        .raw(
            Method::POST,
            &format!("repos/{repo}/contents/shared.txt"),
            Some(&json!({"content":"YQ==", "message":"shared", "branch":"shared"})),
        )
        .await
        .unwrap();
    reviewer_client
        .raw(Method::POST, &format!("repos/{repo}/fork"), None)
        .await
        .unwrap();
    let fork = format!("{reviewer}/{repo_name}");
    reviewer_client
        .raw(
            Method::POST,
            &format!("repos/{fork}/contents/fork.txt"),
            Some(&json!({"content":"Yg==", "message":"fork", "branch":"shared"})),
        )
        .await
        .unwrap();
    let fork_pr = reviewer_client
        .raw(
            Method::POST,
            &format!("repos/{repo}/pulls"),
            Some(&json!({"title":"fork", "head":format!("{reviewer}:shared"), "base":"main"})),
        )
        .await
        .unwrap();
    let fork_pr = serde_json::from_slice::<Value>(&fork_pr).unwrap()["number"]
        .as_i64()
        .unwrap()
        .to_string();
    let mut denied = Command::cargo_bin("ifg").unwrap();
    denied
        .env("IRONFORGE_URL", &url)
        .env("IRONFORGE_PAT", &pat)
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_E2E_PAT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args([
            "--no-input",
            "-R",
            &repo,
            "pr",
            "close",
            &fork_pr,
            "--delete-branch",
            "--yes",
        ])
        .assert()
        .failure();
    let still_open = client
        .raw(Method::GET, &format!("repos/{repo}/pulls/{fork_pr}"), None)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&still_open).unwrap()["state"],
        "open"
    );
    reviewer_client
        .raw(
            Method::POST,
            &format!("repos/{fork}/collaborators"),
            Some(&json!({"username":user, "permission":"write"})),
        )
        .await
        .unwrap();
    assert!(!ls_remote(&repo, "refs/heads/shared").is_empty());
    assert!(!ls_remote(&fork, "refs/heads/shared").is_empty());
    let closed_fork = run(&[
        "-R",
        &repo,
        "pr",
        "close",
        &fork_pr,
        "--delete-branch",
        "--yes",
    ]);
    assert_eq!(closed_fork["branch_deletion"]["ok"], true);
    assert!(ls_remote(&fork, "refs/heads/shared").is_empty());
    assert!(!ls_remote(&repo, "refs/heads/shared").is_empty());
}
