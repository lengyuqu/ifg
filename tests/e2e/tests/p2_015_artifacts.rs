//! Uses the built CLI, a disposable IronForge instance and temporary users.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use assert_cmd::Command;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};

async fn request(client: &Client, method: Method, path: &str, body: Option<&Value>) -> Value {
    let bytes = client.raw(method, path, body).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn register(anonymous: &Client, url: &str, user: &str) -> (String, Client) {
    let session = request(
        anonymous,
        Method::POST,
        "users/register",
        Some(&json!({
            "username": user,
            "email": format!("{user}@example.invalid"),
            "password": "Temporary-artifact-fixture-79!"
        })),
    )
    .await;
    let client = Client::builder(url)
        .token(Secret::new(session["token"].as_str().unwrap().to_owned()))
        .build()
        .unwrap();
    let pat = request(
        &client,
        Method::POST,
        "users/tokens",
        Some(&json!({"name": "artifact-e2e", "scopes": "repo,user"})),
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    (pat, client)
}

struct Fixture<'a> {
    url: &'a str,
    home: &'a Path,
    binary: &'a Path,
}

impl Fixture<'_> {
    fn cli(&self, pat: &str, repo: Option<&str>, args: &[&str]) -> Command {
        let mut cmd = Command::new(self.binary);
        cmd.env("IRONFORGE_URL", self.url)
            .env("IRONFORGE_PAT", pat)
            .env("XDG_CONFIG_HOME", self.home)
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .args(["--no-input", "--json"]);
        if let Some(repo) = repo {
            cmd.args(["-R", repo]);
        }
        cmd.args(args);
        cmd
    }

    fn run(&self, pat: &str, repo: Option<&str>, args: &[&str]) -> Value {
        let result = self.cli(pat, repo, args).assert().success();
        serde_json::from_slice(&result.get_output().stdout).unwrap()
    }
}

async fn check_build(client: &Client, sha: &str) -> Result<(), ifg_client::Error> {
    let caps = client.capabilities().await?;
    assert_eq!(caps["build_commit"], sha);
    assert_eq!(caps["build_dirty"], false);
    Ok(())
}

#[tokio::test]
#[ignore = "requires an isolated IronForge instance built from the artifact branch"]
async fn versioned_artifacts_follow_the_issue_and_enforce_permissions() {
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
    let fixture = Fixture {
        url: &url,
        home: home.path(),
        binary: &binary,
    };
    let anonymous = Client::builder(&url)
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 100_000_000;
    let owner = format!("art-owner-{suffix}");
    let reader = format!("art-reader-{suffix}");
    // Global build capability discovery requires the administrator's session.
    // Exercise every CLI operation with the narrower repository PAT.
    let (owner_pat, signed_in) = register(&anonymous, &url, &owner).await;
    let (reader_pat, _) = register(&anonymous, &url, &reader).await;
    check_build(&signed_in, &sha).await.unwrap();
    eprintln!("isolated server build_commit={sha} build_dirty=false");

    let run = |args: &[&str]| fixture.run(&owner_pat, None, args);
    run(&["repo", "create", "source", "--init"]);
    run(&["repo", "create", "destination", "--private", "--init"]);
    let source = format!("{owner}/source");
    let destination = format!("{owner}/destination");
    let issue = fixture.run(
        &reader_pat,
        Some(&source),
        &["issue", "create", "-t", "Artifact issue"],
    );
    let msg = fixture.run(
        &owner_pat,
        Some(&source),
        &["issue", "create", "-t", "Other issue"],
    );
    let number = issue["number"].as_i64().unwrap();
    let n = number.to_string();
    let other = msg["number"].as_i64().unwrap().to_string();
    let source_run = |args: &[&str]| fixture.run(&owner_pat, Some(&source), args);

    let create = [
        "issue",
        "artifact",
        "create",
        &n,
        "--title",
        "Release plan",
        "--format",
        "markdown",
        "--body-file",
        "-",
        "--idempotency-key",
        "artifact-create",
    ];
    let create_document = || {
        let response = fixture
            .cli(&reader_pat, Some(&source), &create)
            .write_stdin("# Plan\nDeploy ✅\n")
            .assert()
            .success();
        serde_json::from_slice::<Value>(&response.get_output().stdout).unwrap()
    };
    let first = create_document();
    assert_eq!(first["issue_id"], issue["id"]);
    assert_eq!(first["body"], "# Plan\nDeploy ✅\n");
    assert_eq!(first["version"], 1);
    assert_eq!(first["kind"], "markdown");
    assert_eq!(first, create_document());
    let id = first["id"].as_i64().unwrap();
    let artifact = id.to_string();

    let url_input = "https://example.org/path?q=check#stage";
    let link = source_run(&[
        "issue", "artifact", "create", &n, "--title", "Runbook", "--url", url_input,
    ]);
    assert_eq!(link["url"], url_input);
    assert_eq!(link["kind"], "link");
    let list = || source_run(&["issue", "artifact", "list", &n]);
    assert_eq!(list().as_array().unwrap().len(), 2);
    fixture
        .cli(
            &owner_pat,
            Some(&source),
            &["issue", "artifact", "view", &other, &artifact],
        )
        .assert()
        .failure()
        .code(8);

    source_run(&["issue", "lock", &n]);
    let denied = fixture
        .cli(
            &reader_pat,
            Some(&source),
            &[
                "issue",
                "artifact",
                "edit",
                &n,
                &artifact,
                "--expected-version",
                "1",
                "--title",
                "Locked edit",
            ],
        )
        .assert()
        .failure();
    denied.code(4);
    let retry = fixture
        .cli(&reader_pat, Some(&source), &create)
        .write_stdin("# Plan\nDeploy ✅\n")
        .assert()
        .failure();
    retry.code(4);

    let alice = signed_in.issue_artifacts(&owner, "source", number);
    let left = json!({"expected_version": 1, "title": "Left"});
    let right = json!({"expected_version": 1, "title": "Right"});
    let (left, right) = tokio::join!(alice.edit(id, &left), alice.edit(id, &right));
    let (winner, loser) = match (left, right) {
        (Ok(winner), Err(loser)) | (Err(loser), Ok(winner)) => (winner, loser),
        outcomes => panic!("expected one winning edit: {outcomes:?}"),
    };
    assert_eq!(winner["version"], 2);
    assert_eq!(loser.status(), Some(409));
    assert_eq!(loser.code(), Some("VERSION_CONFLICT"));
    assert_eq!(
        source_run(&["issue", "artifact", "view", &n, &artifact, "--version", "1"]),
        first
    );
    assert_eq!(
        source_run(&["issue", "artifact", "view", &n, &artifact]),
        winner
    );

    let file = home.path().join("old-attachment.txt");
    std::fs::write(&file, b"binary attachment route").unwrap();
    let uploaded = source_run(&["issue", "attachment", "upload", &n, file.to_str().unwrap()]);
    assert!(uploaded["id"].as_i64().is_some());
    source_run(&["issue", "delete", &n, "--yes"]);
    assert_eq!(alice.get(id, None).await.unwrap_err().status(), Some(404));
    source_run(&["issue", "restore", &n, "--yes"]);
    assert_eq!(alice.get(id, None).await.unwrap(), winner);
    assert_eq!(
        source_run(&["issue", "attachment", "list", &n])[0]["id"],
        uploaded["id"]
    );

    source_run(&["issue", "unlock", &n]);
    let moved = source_run(&["issue", "transfer", &n, &destination, "--yes"]);
    let target_number = moved["number"].as_i64().unwrap().to_string();
    assert_eq!(moved["id"], issue["id"]);
    assert_eq!(alice.get(id, None).await.unwrap_err().status(), Some(404));
    let view_target = || {
        fixture.run(
            &owner_pat,
            Some(&destination),
            &[
                "issue",
                "artifact",
                "view",
                &target_number,
                &artifact,
                "--version",
                "1",
            ],
        )
    };
    assert_eq!(view_target()["body"], first["body"]);
    fixture
        .cli(
            &reader_pat,
            Some(&destination),
            &["issue", "artifact", "view", &target_number, &artifact],
        )
        .assert()
        .failure();

    let create_on_target = || {
        fixture.run(
            &owner_pat,
            Some(&destination),
            &[
                "issue",
                "artifact",
                "create",
                &target_number,
                "--title",
                "Persistent link",
                "--url",
                "https://example.org/after-transfer",
                "--idempotency-key",
                "persistent-link",
            ],
        )
    };
    let link_on_target = create_on_target();
    assert_eq!(link_on_target["version"], 1);
    if let Ok(container) = std::env::var("IFG_E2E_ARTIFACT_CONTAINER") {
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
            if check_build(&signed_in, &sha).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        check_build(&signed_in, &sha).await.unwrap();
        assert_eq!(view_target()["body"], first["body"]);
        assert_eq!(create_on_target(), link_on_target);
        eprintln!("verified artifact history and durable create replay after restarting the same container");
    }
}
