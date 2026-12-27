//! Requires an isolated IronForge and its exact IFG_E2E_BUILD_COMMIT.
//! Set CARGO_BIN_EXE_ifg to the absolute path of the CLI built from this worktree.

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

async fn api(client: &Client, method: Method, path: &str, body: Option<&Value>) -> Value {
    let bytes = client.raw(method, path, body).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn git(path: &Path, url: &str, pat: &str, args: &[&str]) -> String {
    let result = std::process::Command::new("git")
        .current_dir(path)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", format!("http.{url}/git/.extraHeader"))
        .env("GIT_CONFIG_VALUE_0", format!("Authorization: Bearer {pat}"))
        .env("GIT_AUTHOR_NAME", "Merge Policy E2E")
        .env("GIT_AUTHOR_EMAIL", "merge-policy@example.invalid")
        .env("GIT_COMMITTER_NAME", "Merge Policy E2E")
        .env("GIT_COMMITTER_EMAIL", "merge-policy@example.invalid")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

#[tokio::test]
#[ignore = "requires an isolated server built from the repository merge policy branch"]
async fn repository_policy_drives_real_merges_and_guarded_cleanup() {
    let url = std::env::var("IFG_E2E_URL").expect("IFG_E2E_URL is required");
    let url = url.trim_end_matches('/');
    let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("IFG_E2E_BUILD_COMMIT is required");
    let client = |token: Option<&str>| {
        let mut builder = Client::builder(url).timeout(Duration::from_secs(15));
        if let Some(token) = token {
            builder = builder.token(Secret::new(token.to_string()));
        }
        builder.build().unwrap()
    };
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 100_000_000;
    let owner = format!("merge-policy-{suffix}");
    let registration = api(
        &client(None),
        Method::POST,
        "users/register",
        Some(&json!({
            "username": owner, "email": format!("{owner}@example.invalid"),
            "password": "Q7!Temporary-policy-E2E"
        })),
    )
    .await;
    let authenticated = client(registration["token"].as_str());
    let capability = api(
        &authenticated,
        Method::GET,
        "collaboration/capabilities",
        None,
    )
    .await;
    assert_eq!(capability["build_commit"], expected);
    assert_eq!(capability["build_dirty"], false);
    eprintln!("Isolated build_commit={expected} build_dirty=false");

    let token = api(
        &authenticated,
        Method::POST,
        "users/tokens",
        Some(&json!({
            "name": "merge-policy-test", "scopes": "repo,user"
        })),
    )
    .await;
    let pat = token["token"].as_str().unwrap();
    let ifg = std::path::PathBuf::from(
        std::env::var_os("CARGO_BIN_EXE_ifg").expect("worktree ifg binary is required"),
    );
    assert!(
        ifg.is_absolute() && ifg.is_file(),
        "use the absolute path to the built ifg binary"
    );
    let home = TempDir::new().unwrap();
    let name = "merge-policy";
    let repo = format!("{owner}/{name}");
    let command = |args: &[&str]| {
        let mut cmd = Command::new(&ifg);
        cmd.env("IRONFORGE_URL", url)
            .env("IRONFORGE_PAT", pat)
            .env("XDG_CONFIG_HOME", home.path())
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .args(["--no-input", "-R", &repo])
            .args(args);
        cmd
    };
    let run = |args: &[&str]| -> Value {
        let output = command(args).arg("--json").output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };
    run(&["repo", "create", name, "--private", "--init"]);
    let baseline = run(&["repo", "view"]);
    assert_eq!(baseline["merge_policy"]["default_merge_method"], "merge");
    assert_eq!(baseline["merge_policy"]["delete_branch_on_merge"], false);
    run(&[
        "repo",
        "edit",
        "--default-merge-method",
        "squash",
        "--allow-merge=false",
        "--delete-branch-on-merge",
    ]);
    assert_eq!(run(&["repo", "view"])["merge_policy"]["allow_merge"], false);

    let remote = format!("{url}/git/{repo}.git");
    let work = TempDir::new().unwrap();
    git(work.path(), url, pat, &["clone", &remote, "."]);
    let start_branch = |branch: &str| {
        git(work.path(), url, pat, &["fetch", "origin", "main"]);
        git(
            work.path(),
            url,
            pat,
            &["switch", "-c", branch, "origin/main"],
        );
        std::fs::write(
            work.path().join(format!("{branch}.txt")),
            format!("{branch}\n"),
        )
        .unwrap();
        git(work.path(), url, pat, &["add", "."]);
        git(work.path(), url, pat, &["commit", "-m", branch]);
        git(work.path(), url, pat, &["push", "origin", branch]);
    };
    let remote_branch = |branch: &str| {
        git(
            work.path(),
            url,
            pat,
            &["ls-remote", "--heads", "origin", branch],
        )
    };
    let open_pr = |branch: &str| {
        run(&[
            "pr",
            "create",
            "--base",
            "main",
            "--head",
            branch,
            "--title",
            branch,
            "--body",
            "Merge policy exercise",
        ])["number"]
            .to_string()
    };

    start_branch("immediate");
    let pr = open_pr("immediate");
    assert_eq!(run(&["pr", "readiness", &pr])["strategy"], "squash");
    assert_eq!(
        run(&["pr", "readiness", &pr, "--strategy", "merge"])["ready"],
        false
    );
    let refused = command(&["pr", "merge", &pr, "--merge"]).output().unwrap();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("repository merge policy disables merge")
    );
    assert!(!remote_branch("immediate").is_empty());
    let merged = run(&[
        "pr",
        "merge",
        &pr,
        "--subject",
        "The default selected squash",
    ]);
    assert_eq!(merged["strategy"], "squash");
    assert_eq!(merged["branch_cleanup"]["status"], "deleted");
    assert!(remote_branch("immediate").is_empty());
    git(work.path(), url, pat, &["fetch", "origin", "main"]);
    assert_eq!(
        git(
            work.path(),
            url,
            pat,
            &["show", "-s", "--format=%s", "FETCH_HEAD"]
        )
        .trim(),
        "The default selected squash"
    );

    start_branch("automatic");
    let pr = open_pr("automatic");
    let merged = run(&["pr", "merge", &pr, "--auto"]);
    assert_eq!(merged["merge"]["strategy"], "squash");
    assert_eq!(merged["merge"]["branch_cleanup"]["status"], "deleted");
    assert!(remote_branch("automatic").is_empty());

    start_branch("auto-output");
    let pr = open_pr("auto-output");
    let result = command(&["pr", "merge", &pr, "--auto"]).output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let human = String::from_utf8_lossy(&result.stdout);
    assert!(
        human.contains(&format!("Merged {repo}#{pr} (squash)")),
        "{human}"
    );
    assert!(human.contains("Deleted the merged source branch auto-output."));
    assert!(!human.contains("enabled") && !human.contains('{'));
    assert!(remote_branch("auto-output").is_empty());

    start_branch("queued");
    let pr = open_pr("queued");
    let queued = run(&["pr", "queue", "add", &pr]);
    assert_eq!(queued["entry"]["strategy"], "squash");
    assert_eq!(queued["process"]["merged"].as_array().unwrap().len(), 1);
    assert!(remote_branch("queued").is_empty());

    run(&["repo", "edit", "--delete-branch-on-merge=false"]);
    start_branch("kept");
    let pr = open_pr("kept");
    let merged = run(&["pr", "merge", &pr]);
    assert_eq!(merged["strategy"], "squash");
    assert!(merged["branch_cleanup"].is_null());
    assert!(!remote_branch("kept").is_empty());
}
