//! Exercises the installed CLI against an isolated, exact-commit server.
use assert_cmd::Command;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[tokio::test]
#[ignore = "requires a disposable IronForge server built from the lifecycle branch"]
async fn issue_type_delete_restart_and_restore() {
    assert!(std::env::var_os("IFG_E2E_PAT").is_none());
    let url = std::env::var("IFG_E2E_URL").unwrap();
    assert!(url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|p| p.parse::<u16>().ok())
        .is_some_and(|p| p > 0));
    let build = std::env::var("IFG_E2E_BUILD_COMMIT").unwrap();
    let anonymous = Client::builder(&url)
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 100_000_000;
    let user = format!("p2-life-{suffix}");
    let registration = anonymous
        .raw(
            Method::POST,
            "users/register",
            Some(&json!({
                "username":user,
                "email":format!("{user}@example.invalid"),
                "password":"temporary-E2E-only-14!"
            })),
        )
        .await
        .unwrap();
    let session: Value = serde_json::from_slice(&registration).unwrap();
    let signed_in = Client::builder(&url)
        .token(Secret::new(session["token"].as_str().unwrap().to_owned()))
        .build()
        .unwrap();
    let verify_build = || async {
        let bytes = signed_in
            .raw(Method::GET, "collaboration/capabilities", None)
            .await?;
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["build_commit"], build);
        assert_eq!(value["build_dirty"], false);
        Ok::<(), ifg_client::Error>(())
    };
    verify_build().await.unwrap();
    eprintln!("isolated server build_commit={build} build_dirty=false");
    let result = signed_in
        .raw(
            Method::POST,
            "users/tokens",
            Some(&json!({"name":"lifecycle-e2e","scopes":"repo,user"})),
        )
        .await
        .unwrap();
    let token: Value = serde_json::from_slice(&result).unwrap();
    let pat = token["token"].as_str().unwrap();
    let home = tempfile::tempdir().unwrap();
    let cli = |args: &[&str]| {
        let mut command =
            Command::new(std::env::var_os("CARGO_BIN_EXE_ifg").expect("built ifg binary"));
        command
            .env("IRONFORGE_URL", &url)
            .env("IRONFORGE_PAT", pat)
            .env("XDG_CONFIG_HOME", home.path())
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .args(["--no-input", "--json"])
            .args(args);
        command
    };
    let run = |args: &[&str]| -> Value {
        let result = cli(args).assert().success();
        serde_json::from_slice(&result.get_output().stdout).unwrap()
    };
    let repo_name = format!("isolated-{suffix}");
    let repo = format!("{user}/{repo_name}");
    run(&["repo", "create", &repo_name, "--private", "--init"]);
    let project = run(&["projects", "create", &format!("Lifecycle-{suffix}")]);
    let selector = format!("id:{}", project["id"]);
    let project_items = || run(&["projects", "item", "list", &selector]);
    let issue = run(&[
        "-R",
        &repo,
        "issue",
        "create",
        "-t",
        "typed lifecycle",
        "--type",
        "feature",
        "--project",
        &selector,
    ]);
    let id = issue["id"].clone();
    let number = issue["number"].as_i64().unwrap().to_string();
    let run_issue = |args: &[&str]| {
        let mut full = vec!["-R", &repo, "issue"];
        full.extend_from_slice(args);
        run(&full)
    };
    assert_eq!(run_issue(&["view", &number])["issue_type"], "feature");
    let original_item = project_items()["data"][0].clone();
    assert_eq!(original_item["object_id"], id);
    assert_eq!(run_issue(&["list", "--type", "feature"])[0]["id"], id);
    assert_eq!(
        run_issue(&["edit", &number, "--type", "bug"])["issue_type"],
        "bug"
    );
    assert!(run_issue(&["edit", &number, "--clear-type"])["issue_type"].is_null());
    assert_eq!(run_issue(&["list", "--type", "none"])[0]["id"], id);
    assert_eq!(
        run_issue(&["edit", &number, "--type", "bug"])["issue_type"],
        "bug"
    );
    let found = || run(&["-R", &repo, "search", "issues", "--type", "bug"]);
    assert_eq!(found()["results"][0]["id"], id);
    run_issue(&["comment", &number, "-b", "retained comment"]);
    let attachment = home.path().join("e2e.txt");
    std::fs::write(&attachment, "retained e2e attachment").unwrap();
    run_issue(&[
        "attachment",
        "upload",
        &number,
        attachment.to_str().unwrap(),
    ]);
    run(&["repo", "create", "duplicate-source", "--private", "--init"]);
    let other_repo = format!("{user}/duplicate-source");
    let duplicate = run(&[
        "-R",
        &other_repo,
        "issue",
        "create",
        "-t",
        "duplicates issue",
    ]);
    let duplicate_number = duplicate["number"].as_i64().unwrap().to_string();
    let duplicate_ref = format!("{repo}#{number}");
    run(&[
        "-R",
        &other_repo,
        "issue",
        "close",
        &duplicate_number,
        "--duplicate-of",
        &duplicate_ref,
    ]);
    let view_duplicate = || run(&["-R", &other_repo, "issue", "view", &duplicate_number]);
    assert_eq!(view_duplicate()["duplicate_of"]["number"], issue["number"]);

    let assets = run_issue(&["attachment", "list", &number]);
    assert_eq!(assets.as_array().unwrap().len(), 1);

    cli(&["-R", &repo, "issue", "delete", &number])
        .assert()
        .failure()
        .code(2);
    assert_eq!(run_issue(&["view", &number])["id"], id);
    // Removing a project and removing its issue are independent. Neither
    // restore may make the other deleted object visible.
    let unlinked = || {
        run(&[
            "search",
            "issues",
            "--owner",
            &user,
            "--no-project",
            "--type",
            "bug",
        ])
    };
    assert_eq!(unlinked()["total"], 0);
    run(&["projects", "delete", &selector, "--yes"]);
    assert_eq!(unlinked()["results"][0]["id"], id);
    let tombstone = run_issue(&["delete", &number, "--yes"]);
    assert_eq!(tombstone["id"], id);
    assert_eq!(tombstone, run_issue(&["delete", &number, "--yes"]));
    assert_eq!(run_issue(&["deleted"])[0], tombstone);
    cli(&["-R", &repo, "issue", "view", &number])
        .assert()
        .failure();
    cli(&["-R", &repo, "issue", "attachment", "list", &number])
        .assert()
        .failure();
    assert_eq!(run_issue(&["list", "--state", "all"]), json!([]));
    assert_eq!(found()["total"], 0);
    assert!(view_duplicate()["duplicate_of"].is_null());
    assert_eq!(unlinked()["total"], 0);
    run(&["projects", "restore", &selector]);
    assert_eq!(project_items()["data"], json!([]));

    if let Ok(container) = std::env::var("IFG_E2E_CONTAINER") {
        assert!(container.starts_with("ifg-p2-issue-lifecycle-e2e-"));
        let inspect = |args: &[&str]| {
            let out = std::process::Command::new("docker")
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        assert_eq!(
            inspect(&[
                "inspect",
                "--format",
                r#"{{index .Config.Labels "dev.ironforge.test"}}"#,
                &container
            ]),
            "ifg-p2-issue-lifecycle"
        );
        assert_eq!(
            format!("http://{}", inspect(&["port", &container, "8080/tcp"])),
            url
        );
        let status = std::process::Command::new("docker")
            .args(["restart", &container])
            .status()
            .unwrap();
        assert!(status.success());
        let mut ready = false;
        for _ in 0..60 {
            if verify_build().await.is_ok() {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        assert!(ready, "restarted server did not respond");
        eprintln!("verified lifecycle tombstone after restart");
    }
    assert_eq!(run_issue(&["deleted"])[0], tombstone);
    cli(&["-R", &repo, "issue", "restore", &number])
        .assert()
        .failure()
        .code(2);
    let restored = run_issue(&["restore", &number, "--yes"]);
    assert_eq!(restored["id"], id);
    assert_eq!(restored["number"], issue["number"]);
    assert!(restored["deleted_at"].is_null());
    assert_eq!(restored, run_issue(&["restore", &number, "--yes"]));
    assert_eq!(run_issue(&["deleted"]), json!([]));
    assert_eq!(run_issue(&["attachment", "list", &number]), assets);
    let detail = run_issue(&["view", &number, "--comments"]);
    assert_eq!(detail["comments"][0]["body"], "retained comment");
    assert_eq!(project_items()["data"][0]["id"], original_item["id"]);
    assert_eq!(found()["results"][0]["id"], id);
    assert_eq!(view_duplicate()["duplicate_of"]["number"], issue["number"]);

    run_issue(&["delete", &number, "--yes"]);
    run(&["projects", "delete", &selector, "--yes"]);
    run_issue(&["restore", &number, "--yes"]);
    assert_eq!(unlinked()["results"][0]["id"], id);
    run(&["projects", "restore", &selector]);
    assert_eq!(unlinked()["total"], 0);
    assert_eq!(project_items()["data"][0]["id"], original_item["id"]);
}
