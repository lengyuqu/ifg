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
    let capabilities: Value = serde_json::from_slice(
        &auth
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

#[tokio::test]
#[ignore = "needs an isolated IronForge with host execution confined to its container"]
async fn ref_scoped_cache_keeps_shared_entries() {
    use std::time::Duration;
    let url = std::env::var("IFG_E2E_URL").unwrap();
    let bin = std::env::var("CARGO_BIN_EXE_ifg").unwrap();
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let user = format!("cache{id}");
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
                Some(&json!({"name":"cache", "scopes":"repo,user"})),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let pat = token["token"].as_str().unwrap();
    let temp = TempDir::new().unwrap();
    let repo = format!("{user}/demo");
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
    let created = invoke(&[
        "--no-input",
        "repo",
        "create",
        "demo",
        "--init",
        "--private",
    ]);
    assert!(created.status.success(), "create failed");
    let source = temp.path().join("source");
    let remote = format!("{url}/git/{repo}.git");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", format!("http.{url}/git/.extraheader"))
            .env("GIT_CONFIG_VALUE_0", format!("Authorization: Bearer {pat}"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "ifg-e2e")
            .env("GIT_AUTHOR_EMAIL", "ifg-e2e@example.invalid")
            .env("GIT_COMMITTER_NAME", "ifg-e2e")
            .env("GIT_COMMITTER_EMAIL", "ifg-e2e@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["clone", &remote, source.to_str().unwrap()]);
    let config = |key: &str| {
        format!("build:\n  script:\n    - mkdir -p cache && echo data > cache/file\n  cache:\n    key: {key}\n    paths: [cache]\n")
    };
    std::fs::write(source.join(".ironforge-ci.yml"), config("shared")).unwrap();
    let path = source.to_str().unwrap();
    git(&["-C", path, "add", "-A"]);
    git(&["-C", path, "commit", "-m", "cache config"]);
    git(&["-C", path, "push", "origin", "main"]);
    async fn wait_for(mut f: impl FnMut() -> Option<Value>) -> Value {
        for _ in 0..120 {
            if let Some(value) = f() {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("cache did not reach expected state");
    }
    let preview = || -> Option<Value> {
        let out = invoke(&[
            "--no-input",
            "--json",
            "-R",
            &repo,
            "cache",
            "delete",
            "--ref",
            "main",
            "--dry-run",
        ]);
        if !out.status.success() {
            return None;
        }
        serde_json::from_slice(&out.stdout).ok()
    };
    let exclusive =
        wait_for(|| preview().filter(|v| v["planned"].as_array().is_some_and(|a| !a.is_empty())))
            .await;
    let shared_id = exclusive["planned"][0].as_i64().unwrap();
    git(&["-C", path, "checkout", "-b", "feature"]);
    git(&["-C", path, "push", "origin", "feature"]);
    wait_for(|| {
        preview().filter(|v| {
            v["shared"]
                .as_array()
                .is_some_and(|a| a.contains(&json!(shared_id)))
        })
    })
    .await;
    git(&["-C", path, "checkout", "main"]);
    std::fs::write(source.join(".ironforge-ci.yml"), config("exclusive")).unwrap();
    git(&["-C", path, "add", "-A"]);
    git(&["-C", path, "commit", "-m", "exclusive cache"]);
    git(&["-C", path, "push", "origin", "main"]);
    let ready =
        wait_for(|| preview().filter(|v| v["planned"].as_array().is_some_and(|a| !a.is_empty())))
            .await;
    let exclusive_id = ready["planned"][0].as_i64().unwrap();
    assert_ne!(shared_id, exclusive_id);
    let list = |flag: &str| {
        let result = invoke(&[
            "--no-input",
            "--json",
            "-R",
            &repo,
            "cache",
            "list",
            flag,
            "main",
        ]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice::<Vec<Value>>(&result.stdout).unwrap()
    };
    let listed = list("--ref");
    assert!(listed
        .iter()
        .any(|e| e["id"] == exclusive_id && e["ref_scope"] == "exclusive"));
    assert!(listed
        .iter()
        .any(|e| e["id"] == shared_id && e["ref_scope"] == "shared"));
    let deleted = invoke(&[
        "--no-input",
        "--json",
        "-R",
        &repo,
        "cache",
        "delete",
        "--ref",
        "main",
        "--yes",
    ]);
    assert!(
        deleted.status.success(),
        "conditional deletion failed: {}",
        String::from_utf8_lossy(&deleted.stderr)
    );
    let result: Value = serde_json::from_slice(&deleted.stdout).unwrap();
    assert_eq!(result["deleted"], json!([exclusive_id]));
    assert_eq!(result["shared"], json!([shared_id]));
    let remaining = list("--branch");
    assert!(!remaining.iter().any(|e| e["id"] == exclusive_id));
    assert!(remaining.iter().any(|e| e["id"] == shared_id));
    let after = preview().unwrap();
    assert_eq!(after["shared"], json!([shared_id]));
    let authed = Client::builder(&url)
        .token(Secret::new(pat.to_owned()))
        .build()
        .unwrap();
    authed
        .raw(Method::DELETE, &format!("repos/{repo}"), None)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs an isolated IronForge instance"]
async fn cross_repo_subscription_resumes_and_stops_after_revocation() {
    let url = std::env::var("IFG_E2E_URL").unwrap();
    let bin = std::env::var("CARGO_BIN_EXE_ifg").unwrap();
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let user = format!("events{id}");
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
                Some(&json!({"name":"events","scopes":"repo,user"})),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let pat = token["token"].as_str().unwrap();
    let temp = TempDir::new().unwrap();
    let repo_a = format!("{user}/a");
    let repo_b = format!("{user}/b");
    let invoke = |credential: &str, args: &[&str]| {
        Command::new(&bin)
            .args(args)
            .env("IRONFORGE_URL", &url)
            .env("IRONFORGE_PAT", credential)
            .env("IRONFORGE_CONFIG_DIR", temp.path())
            .env_remove("IFG_E2E_PAT")
            .output()
            .unwrap()
    };
    for name in ["a", "b"] {
        let created = invoke(
            pat,
            &["--no-input", "repo", "create", name, "--init", "--private"],
        );
        assert!(
            created.status.success(),
            "repository create failed: {}",
            String::from_utf8_lossy(&created.stderr)
        );
    }
    let created = invoke(
        pat,
        &[
            "--no-input",
            "events",
            "subscription",
            "create",
            "two",
            "--repository",
            &repo_a,
            "--repository",
            &repo_b,
            "--kind",
            "issue.opened",
        ],
    );
    assert!(
        created.status.success(),
        "subscription create failed: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    for repo in [&repo_a, &repo_b] {
        let output = invoke(
            pat,
            &[
                "--no-input",
                "--json",
                "-R",
                repo,
                "issue",
                "create",
                "--title",
                "same number",
            ],
        );
        assert!(
            output.status.success(),
            "issue create failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let issue: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(issue["number"], 1);
    }
    let mut seen = Vec::new();
    for _ in 0..2 {
        let mut child = Command::new(&bin)
            .args([
                "--no-input",
                "--jsonl",
                "events",
                "subscription",
                "run",
                "two",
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
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                panic!("subscription did not resume within 30 seconds");
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "subscription failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let event: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(event["event"]["payload"]["issue"]["number"], 1);
        seen.push(event["repository_id"].as_i64().unwrap());
    }
    assert_ne!(seen[0], seen[1]);
    let limited: Value = serde_json::from_slice(
        &auth
            .raw(
                Method::POST,
                "users/tokens",
                Some(&json!({"name":"revoke","scopes":"repo,user"})),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let limited_pat = limited["token"].as_str().unwrap();
    let made = invoke(
        limited_pat,
        &[
            "--no-input",
            "events",
            "subscription",
            "create",
            "revoked",
            "--repository",
            &repo_a,
        ],
    );
    assert!(made.status.success());
    let token_id = limited["id"].as_i64().unwrap();
    auth.raw(Method::DELETE, &format!("users/tokens/{token_id}"), None)
        .await
        .unwrap();
    let stopped = invoke(
        limited_pat,
        &["--no-input", "events", "subscription", "run", "revoked"],
    );
    assert_eq!(stopped.status.code(), Some(4));
    assert!(stopped.stdout.is_empty());
    let authed = Client::builder(&url)
        .token(Secret::new(pat.to_owned()))
        .build()
        .unwrap();
    for repo in [&repo_a, &repo_b] {
        authed
            .raw(Method::DELETE, &format!("repos/{repo}"), None)
            .await
            .unwrap();
    }
}

#[tokio::test]
#[ignore = "needs the disposable Docker instance and P1_E2E_CONTAINER_ID"]
async fn large_cache_inventory_and_partial_failure_are_reported() {
    let url = std::env::var("IFG_E2E_URL").unwrap();
    let bin = std::env::var("CARGO_BIN_EXE_ifg").unwrap();
    let container = std::env::var("P1_E2E_CONTAINER_ID").expect("disposable instance id");
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let user = format!("pages{id}");
    let client = Client::builder(&url).build().unwrap();
    let registered: Value = serde_json::from_slice(&client.raw(Method::POST,"users/register",Some(&json!({"username":user,"email":format!("{user}@ifg.invalid"),"password":format!("T9!pw{id}")}))).await.unwrap()).unwrap();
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
                Some(&json!({"name":"pages","scopes":"repo,user"})),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let pat = token["token"].as_str().unwrap();
    let temp = TempDir::new().unwrap();
    let repo = format!("{user}/demo");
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
    let created = invoke(&[
        "--no-input",
        "--json",
        "repo",
        "create",
        "demo",
        "--init",
        "--private",
    ]);
    assert!(
        created.status.success(),
        "repo create failed: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let created: Value = serde_json::from_slice(&created.stdout).unwrap();
    let repo_id = created["id"].as_i64().unwrap();
    // The instance is disposable and has no host mounts. Insert more than two
    // standard page sizes; a tampered path makes the second deletion fail.
    let seed = r#"import datetime,pathlib,sqlite3,sys
repo=int(sys.argv[1]); root=pathlib.Path('/data/repos/_ci_cache')/str(repo); root.mkdir(parents=True,exist_ok=True)
now=datetime.datetime.now(datetime.timezone.utc); created=now.isoformat(); expires=(now+datetime.timedelta(days=7)).isoformat()
db=sqlite3.connect('/data/ironforge.db',timeout=30)
for i in range(205):
 key=f'{i:064x}'; path=root/(key+'.tar'); path.write_bytes(b'x')
 stored='/not-managed' if i==203 else str(path)
 db.execute('INSERT INTO ci_cache_entries(repo_id,key_hash,file_path,size,created_at,last_accessed_at,expires_at) VALUES(?,?,?,?,?,?,?)',(repo,key,stored,1,created,created,expires))
db.commit()
"#;
    let seeded = Command::new("docker")
        .args([
            "exec",
            &container,
            "python3",
            "-c",
            seed,
            &repo_id.to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        seeded.status.success(),
        "temporary cache setup failed: {}",
        String::from_utf8_lossy(&seeded.stderr)
    );
    let preview = invoke(&[
        "--no-input",
        "--json",
        "-R",
        &repo,
        "cache",
        "delete",
        "--all",
        "--dry-run",
    ]);
    assert!(
        preview.status.success(),
        "preview failed: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview: Value = serde_json::from_slice(&preview.stdout).unwrap();
    let planned = preview["planned"].as_array().unwrap();
    assert_eq!(planned.len(), 205);
    let unique: std::collections::HashSet<_> =
        planned.iter().map(|v| v.as_i64().unwrap()).collect();
    assert_eq!(unique.len(), 205);
    let deleted = invoke(&[
        "--no-input",
        "--json",
        "-R",
        &repo,
        "cache",
        "delete",
        "--all",
        "--yes",
    ]);
    assert!(!deleted.status.success(), "tampered path must fail");
    let result: Value = serde_json::from_slice(&deleted.stdout).unwrap();
    assert_eq!(result["deleted"].as_array().unwrap().len(), 1);
    assert_eq!(result["failed"].as_array().unwrap().len(), 1);
    assert_eq!(result["unattempted"].as_array().unwrap().len(), 203);
    assert_eq!(result["planned"], preview["planned"]);
    let authed = Client::builder(&url)
        .token(Secret::new(pat.to_owned()))
        .build()
        .unwrap();
    authed
        .raw(Method::DELETE, &format!("repos/{repo}"), None)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs the disposable Docker instance and P1_E2E_CONTAINER_ID"]
async fn retention_cleanup_continues_for_consumed_and_stops_for_missed_events() {
    let url = std::env::var("IFG_E2E_URL").unwrap();
    let bin = std::env::var("CARGO_BIN_EXE_ifg").unwrap();
    let container = std::env::var("P1_E2E_CONTAINER_ID").expect("disposable instance id");
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let user = format!("retention{id}");
    let client = Client::builder(&url).build().unwrap();
    let registered: Value = serde_json::from_slice(&client.raw(Method::POST,"users/register",Some(&json!({"username":user,"email":format!("{user}@ifg.invalid"),"password":format!("T9!pw{id}")}))).await.unwrap()).unwrap();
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
                Some(&json!({"name":"retention","scopes":"repo,user"})),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let pat = token["token"].as_str().unwrap();
    let temp = TempDir::new().unwrap();
    let repo = format!("{user}/demo");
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
    let created = invoke(&[
        "--no-input",
        "repo",
        "create",
        "demo",
        "--init",
        "--private",
    ]);
    assert!(created.status.success());
    let sub = invoke(&[
        "--no-input",
        "events",
        "subscription",
        "create",
        "retention",
        "--repository",
        &repo,
        "--kind",
        "issue.opened",
    ]);
    assert!(
        sub.status.success(),
        "subscription create failed: {}",
        String::from_utf8_lossy(&sub.stderr)
    );
    for title in ["first", "second"] {
        let created = invoke(&[
            "--no-input",
            "-R",
            &repo,
            "issue",
            "create",
            "--title",
            title,
        ]);
        assert!(created.status.success());
    }
    async fn read_one(bin: &str, url: &str, pat: &str, config: &std::path::Path) -> Value {
        let mut child = Command::new(bin)
            .args([
                "--no-input",
                "--jsonl",
                "events",
                "subscription",
                "run",
                "retention",
                "--interval",
                "1",
                "--max-events",
                "1",
            ])
            .env("IRONFORGE_URL", url)
            .env("IRONFORGE_PAT", pat)
            .env("IRONFORGE_CONFIG_DIR", config)
            .env_remove("IFG_E2E_PAT")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                panic!("subscription did not emit within 30 seconds");
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "subscription failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
    let first = read_one(&bin, &url, pat, temp.path()).await;
    let first_id = first["event"]["id"].as_i64().unwrap();
    let delete_event = |event_id: i64| {
        let script = "import sqlite3,sys; db=sqlite3.connect('/data/ironforge.db',timeout=30); cur=db.execute('DELETE FROM repo_events WHERE id=?',(int(sys.argv[1]),)); assert cur.rowcount==1; db.commit()";
        let result = Command::new("docker")
            .args([
                "exec",
                &container,
                "python3",
                "-c",
                script,
                &event_id.to_string(),
            ])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "temporary event cleanup failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    delete_event(first_id);
    let second = read_one(&bin, &url, pat, temp.path()).await;
    let second_id = second["event"]["id"].as_i64().unwrap();
    assert!(second_id > first_id);
    assert!(invoke(&[
        "--no-input",
        "-R",
        &repo,
        "issue",
        "create",
        "--title",
        "third"
    ])
    .status
    .success());
    let events = invoke(&[
        "--no-input",
        "--json",
        "-R",
        &repo,
        "events",
        "list",
        "--since",
        &second_id.to_string(),
        "--kind",
        "issue.opened",
    ]);
    assert!(events.status.success());
    let events: Value = serde_json::from_slice(&events.stdout).unwrap();
    let third_id = events["events"][0]["id"].as_i64().unwrap();
    delete_event(third_id);
    let sub_path = temp.path().join("event-subscriptions/retention.json");
    let before = std::fs::read(&sub_path).unwrap();
    let stopped = invoke(&[
        "--no-input",
        "--jsonl",
        "events",
        "subscription",
        "run",
        "retention",
        "--interval",
        "1",
        "--max-events",
        "1",
    ]);
    assert!(!stopped.status.success());
    assert!(stopped.stdout.is_empty());
    assert!(String::from_utf8_lossy(&stopped.stderr).contains("expired"));
    assert_eq!(std::fs::read(sub_path).unwrap(), before);
    let authed = Client::builder(&url)
        .token(Secret::new(pat.to_owned()))
        .build()
        .unwrap();
    authed
        .raw(Method::DELETE, &format!("repos/{repo}"), None)
        .await
        .unwrap();
}
