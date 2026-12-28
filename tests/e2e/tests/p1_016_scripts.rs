//! Exercise strict script migration against a disposable IronForge build.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

async fn request(client: &Client, method: Method, path: &str, body: &Value) -> Value {
    let bytes = client.raw(method, path, Some(body)).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn register(url: &str, username: &str) -> Client {
    let directory = TempDir::new().unwrap();
    let unique = directory.path().file_name().unwrap().to_string_lossy();
    let anonymous = Client::builder(url)
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let session = request(
        &anonymous,
        Method::POST,
        "users/register",
        &json!({
            "username":username,
            "email":format!("{username}@example.invalid"),
            "password":format!("Q7!{unique}-K2?")
        }),
    )
    .await;
    Client::builder(url)
        .timeout(Duration::from_secs(10))
        .token(Secret::new(session["token"].as_str().unwrap().to_owned()))
        .build()
        .unwrap()
}

fn git_state(checkout: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("git")
        .current_dir(checkout)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

#[tokio::test]
#[ignore = "requires a disposable IronForge instance and worktree CLI"]
async fn migration_checks_preserve_the_repository_and_allow_corrected_scripts() {
    assert!(std::env::var_os("IFG_E2E_PAT").is_none());
    let url = std::env::var("IFG_E2E_URL").unwrap();
    assert!(url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|port| port.parse::<u16>().ok())
        .is_some_and(|port| port > 0));
    let expected = std::env::var("IFG_E2E_BUILD_COMMIT").unwrap();
    let binary = PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").unwrap());
    assert!(binary.is_absolute() && binary.is_file());
    let home = TempDir::new().unwrap();
    let checkout = home.path().join("local");
    let config = home.path().join("ifg-config");

    let admin = register(&url, "strict-e2e-admin").await;
    let capabilities = admin.capabilities().await.unwrap();
    assert_eq!(capabilities["build_commit"], expected);
    assert_eq!(capabilities["build_dirty"], false);
    eprintln!("build_commit={expected} build_dirty=false");
    let owner = "strict-e2e-owner";
    let session = register(&url, owner).await;
    let owner_pat = request(
        &session,
        Method::POST,
        "users/tokens",
        &json!({"name":"strict-gh-e2e","scopes":"repo,user"}),
    )
    .await;
    let pat = owner_pat["token"].as_str().unwrap();
    let repo = format!("{owner}/migration");
    let endpoint = format!("repos/{repo}/issues");

    let cli = |cwd: &Path| {
        let mut command = Command::new(&binary);
        command
            .current_dir(cwd)
            .env("IRONFORGE_URL", &url)
            .env("IRONFORGE_PAT", pat)
            .env("IRONFORGE_CONFIG_DIR", &config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .env_remove("IFG_NO_INPUT")
            .arg("--no-color");
        command
    };
    let run = |cwd: &Path, args: &[&str]| {
        let result = cli(cwd).args(args).output().unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr).replace(pat, "[redacted]");
        assert!(result.status.success(), "{args:?}: {stderr}");
        (String::from_utf8(result.stdout).unwrap(), stderr)
    };
    run(
        home.path(),
        &[
            "--no-input",
            "repo",
            "create",
            "migration",
            "--private",
            "--init",
        ],
    );
    run(
        home.path(),
        &["--no-input", "repo", "clone", &repo, "local"],
    );
    let repository_state = || {
        (
            git_state(&checkout, &["status", "--porcelain"]),
            git_state(&checkout, &["show-ref"]),
            git_state(&checkout, &["rev-parse", "HEAD"]),
        )
    };
    let before = repository_state();

    let text = |args: &[&str]| {
        let (stdout, stderr) = run(&checkout, args);
        assert!(stderr.is_empty(), "{args:?}: {stderr}");
        stdout
    };
    let all_issues = || {
        serde_json::from_str::<Value>(&text(&["issue", "list", "--state", "all", "--json"]))
            .unwrap()
    };
    let before_issues = all_issues();
    assert_eq!(before_issues, json!([]));
    let trace = home.path().join("git.trace");
    let editor_marker = home.path().join("editor-called");
    for (args, hint) in [
        (
            &[
                "--strict-gh",
                "issue",
                "create",
                "--editor",
                "-q",
                ".private_field",
            ][..],
            "--jq",
        ),
        (
            &[
                "--strict-gh",
                "issue",
                "create",
                "--body-file",
                "private_file",
                "-q",
                ".private_field",
            ],
            "--jq",
        ),
        (
            &["--strict-gh", "pr", "checkout", "1", "-q", ".private_field"],
            "--jq",
        ),
        (
            &[
                "api",
                &endpoint,
                "--strict-gh",
                "--typed-field",
                "title=@private_file",
            ],
            "-X GET",
        ),
        (
            &["issue", "list", "--json", "private_field,title"],
            "--fields",
        ),
        (
            &["--strict-gh", "issue", "list", "-S", "author:private_user"],
            "--query",
        ),
    ] {
        let result = cli(&checkout)
            .env("GIT_TRACE", &trace)
            .env(
                "VISUAL",
                format!(
                    "sh -c 'touch \"$1\"' editor \"{}\"",
                    editor_marker.display()
                ),
            )
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr).replace(pat, "[redacted]");
        assert_eq!(result.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(result.stdout.is_empty());
        assert!(stderr.contains(hint), "{stderr}");
        assert!(!stderr.contains("private_"), "{stderr}");
    }
    assert!(!trace.exists());
    assert!(!editor_marker.exists());
    assert!(!config.exists());
    assert_eq!(repository_state(), before);
    assert_eq!(all_issues(), before_issues);

    let issue: Value = serde_json::from_str(&text(&[
        "--strict-gh",
        "api",
        &endpoint,
        "-X",
        "POST",
        "--raw-field",
        "title=is:closed regression fixture",
        "--field",
        "body=created explicitly",
    ]))
    .unwrap();
    let issue_number = issue["number"].as_i64().unwrap().to_string();
    assert_eq!(issue["body"], "created explicitly");
    assert_eq!(
        text(&["issue", "view", &issue_number, "-q", ".number"]),
        ".number\n"
    );
    assert_eq!(
        text(&[
            "--strict-gh",
            "issue",
            "view",
            &issue_number,
            "-q",
            "{{.number}}"
        ])
        .trim(),
        issue_number
    );
    assert_eq!(
        text(&[
            "--strict-gh",
            "issue",
            "view",
            &issue_number,
            "--jq",
            ".number"
        ])
        .trim(),
        issue_number
    );

    let closed_number = text(&[
        "--strict-gh",
        "issue",
        "create",
        "-t",
        "Closed fixture",
        "-q",
        "{{.number}}",
    ]);
    let closed_number = closed_number.trim();
    text(&["--no-input", "issue", "close", closed_number]);
    let literal: Value = serde_json::from_str(&text(&[
        "issue",
        "list",
        "-S",
        "is:closed",
        "--fields",
        "number,title",
    ]))
    .unwrap();
    assert_eq!(
        literal,
        json!([{"number":issue["number"],"title":issue["title"]}])
    );
    let query: Value = serde_json::from_str(&text(&[
        "issue",
        "list",
        "--strict-gh",
        "--query",
        "is:closed",
        "--fields",
        "number,title",
    ]))
    .unwrap();
    assert_eq!(
        query,
        json!([{"number":closed_number.parse::<i64>().unwrap(),"title":"Closed fixture"}])
    );

    let get: Value = serde_json::from_str(&text(&[
        "--strict-gh",
        "api",
        &endpoint,
        "--method",
        "GET",
        "-f",
        "state=all",
    ]))
    .unwrap();
    assert_eq!(get["data"].as_array().unwrap().len(), 2);
    assert_eq!(all_issues().as_array().unwrap().len(), 2);
    assert_eq!(repository_state(), before);
}
