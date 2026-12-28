//! Real CLI against a disposable IronForge instance with temporary accounts.
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use assert_cmd::assert::OutputAssertExt;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use std::process::{Command, Output};

async fn register(anonymous: &Client, url: &str, user: &str) -> (String, Client) {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let password = format!("yPV2*wkSz-{unique:x}-vr7%NL");
    let session: Value = anonymous
        .send(
            Method::POST,
            "users/register",
            Some(&json!({
                "username": user,
                "email": format!("{user}@example.invalid"),
                "password": password,
            })),
        )
        .await
        .unwrap();
    let client = Client::builder(url)
        .token(Secret::new(session["token"].as_str().unwrap().to_owned()))
        .build()
        .unwrap();
    let token: Value = client
        .send(
            Method::POST,
            "users/tokens",
            Some(&json!({
                "name": "artifact-session",
                "scopes": "repo,user",
            })),
        )
        .await
        .unwrap();
    (token["token"].as_str().unwrap().to_owned(), client)
}

struct Cli<'a> {
    url: &'a str,
    binary: &'a Path,
    home: &'a Path,
}

impl Cli<'_> {
    fn invoke(&self, token: &str, repo: &str, args: &[&str]) -> Output {
        let mut cmd = Command::new(self.binary);
        cmd.env("IRONFORGE_URL", self.url)
            .env("IRONFORGE_PAT", token)
            .env("XDG_CONFIG_HOME", self.home)
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .args(["--no-input", "-R", repo])
            .args(args);
        cmd.output().expect("run built ifg")
    }

    fn json(&self, token: &str, repo: &str, args: &[&str]) -> Value {
        let args = [args, &["--json"]].concat();
        let result = self.invoke(token, repo, &args).assert().success();
        serde_json::from_slice(&result.get_output().stdout).unwrap()
    }
}

async fn check_build(admin: &Client, sha: &str) -> Result<(), ifg_client::Error> {
    let info = admin.capabilities().await?;
    assert_eq!(info["build_commit"], sha);
    assert_eq!(info["build_dirty"], false);
    Ok(())
}

async fn restart(admin: &Client, url: &str, sha: &str) {
    let container =
        std::env::var("IFG_E2E_ARTIFACT_CONTAINER").expect("disposable restart fixture");
    assert!(container.starts_with("ifg-p2-artifacts-e2e-"));
    let port = std::process::Command::new("docker")
        .args(["port", &container, "8080/tcp"])
        .output()
        .unwrap();
    assert!(port.status.success());
    assert_eq!(
        url,
        format!("http://{}", String::from_utf8(port.stdout).unwrap().trim())
    );
    let status = std::process::Command::new("docker")
        .args(["restart", &container])
        .status()
        .unwrap();
    assert!(status.success());
    for _ in 0..60 {
        if check_build(admin, sha).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    check_build(admin, sha).await.unwrap();
}

#[tokio::test]
#[ignore = "requires the disposable P1 D Docker harness and built ifg"]
async fn artifact_download_and_lifecycle_survive_real_issue_transfer_and_restart() {
    assert!(std::env::var_os("IFG_E2E_PAT").is_none());
    let url = std::env::var("IFG_E2E_URL").unwrap();
    assert!(url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|port| port.parse::<u16>().ok())
        .is_some_and(|port| port > 0));
    let sha = std::env::var("IFG_E2E_BUILD_COMMIT").unwrap();
    let binary = PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").unwrap());
    assert!(binary.is_absolute());
    let home = tempfile::tempdir().unwrap();
    let cli = Cli {
        url: &url,
        binary: &binary,
        home: home.path(),
    };
    let anonymous = Client::builder(&url)
        .timeout(Duration::from_secs(4))
        .build()
        .unwrap();
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 100_000_000;
    let owner = format!("p1-doc-owner-{suffix}");
    let author = format!("p1-doc-author-{suffix}");
    let (owner_pat, admin) = register(&anonymous, &url, &owner).await;
    let (author_pat, _) = register(&anonymous, &url, &author).await;
    check_build(&admin, &sha).await.unwrap();
    eprintln!("build_commit={sha} build_dirty=false");

    let source = format!("{owner}/source");
    let target = format!("{owner}/target");
    let owner_run = |args: &[&str]| cli.json(&owner_pat, &source, args);
    owner_run(&["repo", "create", "source", "--private", "--init"]);
    owner_run(&["repo", "create", "target", "--private", "--init"]);
    let grant = || {
        cli.invoke(
            &owner_pat,
            &source,
            &[
                "repo",
                "collaborators",
                "add",
                &author,
                "--permission",
                "read",
            ],
        )
        .assert()
        .success()
    };
    grant();
    let issue = cli.json(
        &author_pat,
        &source,
        &["issue", "create", "--title", "Document review"],
    );
    let n = issue["number"].as_i64().unwrap().to_string();
    let author_run = |args: &[&str]| cli.json(&author_pat, &source, args);
    let first = author_run(&[
        "issue",
        "artifact",
        "create",
        &n,
        "--title",
        "../Roadmap",
        "--format",
        "markdown",
        "--body",
        "# Original\nReview ✅\n",
    ]);
    assert_eq!(first["version"], 1);
    let id = first["id"].as_i64().unwrap().to_string();
    let link = owner_run(&[
        "issue",
        "artifact",
        "create",
        &n,
        "--title",
        "../Roadmap",
        "--url",
        "https://example.invalid/runbook",
    ]);
    let link_id = link["id"].as_i64().unwrap().to_string();
    let filtered = author_run(&["issue", "artifact", "list", &n, "--type", "markdown"]);
    assert_eq!(filtered.as_array().unwrap().len(), 1);
    assert_eq!(filtered[0]["id"], first["id"]);

    let second = author_run(&[
        "issue",
        "artifact",
        "edit",
        &n,
        &id,
        "--expected-version",
        "1",
        "--body",
        "# Revised\n",
        "--title",
        "Current",
    ]);
    assert_eq!(second["version"], 2);
    cli.invoke(
        &author_pat,
        &source,
        &[
            "issue",
            "artifact",
            "download",
            &n,
            &id,
            "--version",
            "1",
            "-O",
            "-",
        ],
    )
    .assert()
    .success()
    .stdout("# Original\nReview ✅\n");
    let explicit = home.path().join("explicit.md");
    let explicit_path = explicit.to_str().unwrap();
    cli.invoke(
        &author_pat,
        &source,
        &[
            "issue",
            "artifact",
            "download",
            &n,
            &id,
            "-O",
            explicit_path,
        ],
    )
    .assert()
    .success();
    assert_eq!(std::fs::read_to_string(&explicit).unwrap(), "# Revised\n");
    let dir = home.path().join("exports");
    let dirname = dir.to_str().unwrap();
    let batch = author_run(&["issue", "artifact", "download", &n, "-D", dirname]);
    assert_eq!(batch.as_array().unwrap().len(), 2);
    let document = dir.join(format!("{id}-Current.md"));
    let shortcut = dir.join(format!("{link_id}-Roadmap.url"));
    assert_eq!(std::fs::read_to_string(&document).unwrap(), "# Revised\n");
    assert_eq!(
        std::fs::read_to_string(&shortcut).unwrap(),
        "[InternetShortcut]\r\nURL=https://example.invalid/runbook\r\n"
    );
    std::fs::write(&document, "local contents").unwrap();
    cli.invoke(
        &author_pat,
        &source,
        &["issue", "artifact", "download", &n, &id, "-D", dirname],
    )
    .assert()
    .failure()
    .code(1);
    assert_eq!(
        std::fs::read_to_string(&document).unwrap(),
        "local contents"
    );
    let skipped = author_run(&[
        "issue",
        "artifact",
        "download",
        &n,
        &id,
        "-D",
        dirname,
        "--skip-existing",
    ]);
    assert_eq!(skipped[0]["status"], "skipped");
    assert_eq!(
        std::fs::read_to_string(&document).unwrap(),
        "local contents"
    );
    cli.invoke(
        &author_pat,
        &source,
        &[
            "issue",
            "artifact",
            "download",
            &n,
            "9223372036854775807",
            &id,
            "-D",
            dirname,
            "--clobber",
        ],
    )
    .assert()
    .failure()
    .code(1);
    assert_eq!(std::fs::read_to_string(&document).unwrap(), "# Revised\n");

    let back = author_run(&[
        "issue",
        "artifact",
        "edit",
        &n,
        &id,
        "--expected-version",
        "2",
        "--restore-version",
        "1",
        "--yes",
        "--idempotency-key",
        "p1-restore-revision",
    ]);
    assert_eq!(back["version"], 3);
    assert_eq!(back["restored_from_version"], 1);
    assert_eq!(back["body"], first["body"]);
    assert_eq!(
        author_run(&["issue", "artifact", "view", &n, &id, "--version", "2"]),
        second
    );
    cli.invoke(
        &author_pat,
        &source,
        &[
            "issue",
            "artifact",
            "delete",
            &n,
            &id,
            "--expected-version",
            "3",
        ],
    )
    .assert()
    .failure()
    .code(2);
    let delete = [
        "issue",
        "artifact",
        "delete",
        &n,
        &id,
        "--expected-version",
        "3",
        "--yes",
        "--idempotency-key",
        "p1-doc-delete",
    ];
    let deleted = author_run(&delete);
    assert_eq!(deleted["version"], 4);
    assert_eq!(deleted["deleted"], true);
    assert!(deleted.get("body").is_none());
    assert_eq!(deleted, author_run(&delete));
    cli.invoke(
        &author_pat,
        &source,
        &["issue", "artifact", "view", &n, &id, "--version", "1"],
    )
    .assert()
    .failure()
    .code(8);
    let history = ["issue", "artifact", "history", &n, &id];
    assert_eq!(author_run(&history)[0]["operation"], "delete");
    assert_eq!(author_run(&history)[1]["restored_from_version"], 1);
    let recycle = ["issue", "artifact", "list", &n, "--deleted"];
    assert_eq!(author_run(&recycle)[0]["id"], first["id"]);

    owner_run(&["issue", "lock", &n]);
    cli.invoke(&author_pat, &source, &delete)
        .assert()
        .failure()
        .code(4);
    owner_run(&["issue", "unlock", &n]);
    cli.invoke(
        &owner_pat,
        &source,
        &["repo", "collaborators", "remove", &author, "--yes"],
    )
    .assert()
    .success();
    cli.invoke(&author_pat, &source, &delete)
        .assert()
        .failure()
        .code(4);
    grant();

    let attachment_path = home.path().join("ordinary-attachment.txt");
    std::fs::write(&attachment_path, b"binary attachment data").unwrap();
    let attachment = owner_run(&[
        "issue",
        "attachment",
        "upload",
        &n,
        attachment_path.to_str().unwrap(),
    ]);
    owner_run(&["issue", "delete", &n, "--yes"]);
    cli.invoke(&owner_pat, &source, &history)
        .assert()
        .failure()
        .code(8);
    owner_run(&["issue", "restore", &n, "--yes"]);
    assert_eq!(owner_run(&recycle)[0]["version"], 4);
    assert_eq!(
        owner_run(&["issue", "attachment", "list", &n])[0]["id"],
        attachment["id"]
    );

    let moved = owner_run(&["issue", "transfer", &n, &target, "--yes"]);
    assert_eq!(moved["id"], issue["id"]);
    let m = moved["number"].as_i64().unwrap().to_string();
    let target_run = |args: &[&str]| cli.json(&owner_pat, &target, args);
    cli.invoke(&owner_pat, &source, &history)
        .assert()
        .failure()
        .code(8);
    cli.invoke(
        &author_pat,
        &target,
        &["issue", "artifact", "history", &m, &id],
    )
    .assert()
    .failure()
    .code(4);
    let moved_history = ["issue", "artifact", "history", &m, &id];
    let before_restart = target_run(&moved_history);
    assert_eq!(before_restart[0]["version"], 4);

    restart(&admin, &url, &sha).await;
    let rows = target_run(&moved_history);
    assert_eq!(rows, before_restart);
    assert_eq!(rows.as_array().unwrap().len(), 4);
    assert_eq!(rows[0]["operation"], "delete");
    assert_eq!(
        target_run(&["issue", "artifact", "list", &m, "--deleted"])[0]["version"],
        4
    );
    let restore = [
        "issue",
        "artifact",
        "restore",
        &m,
        &id,
        "--expected-version",
        "4",
        "--yes",
        "--idempotency-key",
        "p1-doc-restore",
    ];
    let recovered = target_run(&restore);
    assert_eq!(recovered["version"], 5);
    assert_eq!(recovered["body"], first["body"]);
    assert_eq!(recovered, target_run(&restore));
    assert_eq!(
        target_run(&["issue", "artifact", "view", &m, &id, "--version", "1"]),
        first
    );
    eprintln!("verified recycle bin, version history and new writes after restarting build {sha}");
}
