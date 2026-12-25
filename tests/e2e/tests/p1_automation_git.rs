//! Isolated IronForge clone and unsupported debug retry acceptance.
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

#[tokio::test]
#[ignore = "needs an isolated IronForge instance"]
async fn clone_and_debug_retry() {
    let url = std::env::var("IFG_E2E_URL").expect("isolated URL");
    let bin = std::env::var("CARGO_BIN_EXE_ifg").expect("worktree ifg binary");
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let user = format!("auto{id}");
    let client = Client::builder(&url).build().unwrap();
    let registered: Value = serde_json::from_slice(&client.raw(Method::POST, "users/register", Some(&json!({"username":user,"email":format!("{user}@ifg.invalid"),"password":format!("T9!pw{id}")}))).await.unwrap()).unwrap();
    let auth = Client::builder(&url)
        .token(Secret::new(
            registered["token"].as_str().unwrap().to_owned(),
        ))
        .build()
        .unwrap();
    let token: Value = serde_json::from_slice(
        &auth
            .raw(
                Method::POST,
                "users/tokens",
                Some(&json!({"name":"automation", "scopes":"repo,user"})),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let pat = token["token"].as_str().unwrap();
    let authenticated = Client::builder(&url)
        .token(Secret::new(pat.to_owned()))
        .build()
        .unwrap();
    let capabilities: Value = serde_json::from_slice(
        &authenticated
            .raw(Method::GET, "collaboration/capabilities", None)
            .await
            .unwrap(),
    )
    .unwrap();
    if let Ok(expected) = std::env::var("IFG_E2E_BUILD_COMMIT") {
        assert_eq!(capabilities["build_commit"], expected);
        assert_eq!(capabilities["build_dirty"], false);
    }
    eprintln!(
        "server build_commit={} build_dirty={}",
        capabilities["build_commit"], capabilities["build_dirty"]
    );
    let temp = TempDir::new().unwrap();
    let target = format!("{user}/demo");
    let invoke = |args: &[&str]| {
        Command::new(&bin)
            .args(args)
            .env("IRONFORGE_URL", &url)
            .env("IRONFORGE_PAT", pat)
            .env("IRONFORGE_CONFIG_DIR", temp.path())
            .env_remove("IFG_E2E_PAT")
            .output()
            .unwrap()
    };
    let create = invoke(&[
        "--no-input",
        "repo",
        "create",
        "demo",
        "--init",
        "--private",
    ]);
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let subscription = invoke(&[
        "--no-input",
        "events",
        "subscription",
        "create",
        "watch",
        "--repository",
        &target,
        "--kind",
        "push",
    ]);
    assert!(
        subscription.status.success(),
        "subscription: {}",
        String::from_utf8_lossy(&subscription.stderr)
    );
    let source = temp.path().join("source");
    let remote = format!("{url}/git/{target}.git");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", format!("http.{url}/git/.extraheader"))
            .env("GIT_CONFIG_VALUE_0", format!("Authorization: Bearer {pat}"))
            .env("GIT_AUTHOR_NAME", "ifg-e2e")
            .env("GIT_AUTHOR_EMAIL", "ifg-e2e@example.invalid")
            .env("GIT_COMMITTER_NAME", "ifg-e2e")
            .env("GIT_COMMITTER_EMAIL", "ifg-e2e@example.invalid")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["clone", &remote, source.to_str().unwrap()]);
    std::fs::write(source.join("second"), "second commit").unwrap();
    git(&["-C", source.to_str().unwrap(), "add", "second"]);
    git(&["-C", source.to_str().unwrap(), "commit", "-m", "second"]);
    git(&["-C", source.to_str().unwrap(), "push", "origin", "main"]);
    let mut event_process = Command::new(&bin)
        .args([
            "--no-input",
            "--jsonl",
            "events",
            "subscription",
            "run",
            "watch",
            "--interval",
            "1",
            "--max-events",
            "1",
        ])
        .env("IRONFORGE_URL", &url)
        .env("IRONFORGE_PAT", pat)
        .env("IRONFORGE_CONFIG_DIR", temp.path())
        .env_remove("IFG_E2E_PAT")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while event_process.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            event_process.kill().unwrap();
            panic!("subscription did not emit within 30 seconds");
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let event = event_process.wait_with_output().unwrap();
    assert!(
        event.status.success(),
        "subscription run: {}",
        String::from_utf8_lossy(&event.stderr)
    );
    let event: Value = serde_json::from_slice(&event.stdout).unwrap();
    assert_eq!(event["repository"], target);
    assert_eq!(event["event"]["type"], "push");
    let cache = invoke(&[
        "--no-input",
        "--json",
        "-R",
        &target,
        "cache",
        "delete",
        "--all",
        "--dry-run",
    ]);
    assert!(
        cache.status.success(),
        "cache preview: {}",
        String::from_utf8_lossy(&cache.stderr)
    );
    let cache: Value = serde_json::from_slice(&cache.stdout).unwrap();
    assert_eq!(cache["planned"], json!([]));
    let cloned = temp.path().join("clone");
    let clone = Command::new(&bin)
        .args([
            "--no-input",
            "repo",
            "clone",
            &target,
            cloned.to_str().unwrap(),
            "--depth",
            "1",
            "--branch",
            "main",
        ])
        .env("IRONFORGE_URL", &url)
        .env("IRONFORGE_PAT", pat)
        .env("IRONFORGE_CONFIG_DIR", temp.path())
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", format!("http.{url}/git/.extraheader"))
        .env("GIT_CONFIG_VALUE_0", format!("Authorization: Bearer {pat}"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env_remove("IFG_E2E_PAT")
        .output()
        .unwrap();
    let debug = invoke(&["--no-input", "-R", &target, "ci", "retry", "1", "--debug"]);
    let authed = Client::builder(&url)
        .token(Secret::new(pat.to_owned()))
        .build()
        .unwrap();
    authed
        .raw(Method::DELETE, &format!("repos/{target}"), None)
        .await
        .unwrap();
    assert_eq!(debug.status.code(), Some(2));
    assert!(
        clone.status.success(),
        "clone: {}",
        String::from_utf8_lossy(&clone.stderr)
    );
    let shallow = Command::new("git")
        .args([
            "-C",
            cloned.to_str().unwrap(),
            "rev-parse",
            "--is-shallow-repository",
        ])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&shallow.stdout).trim(), "true");
}
