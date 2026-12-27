use assert_cmd::Command;
use serde_json::{json, Value};
use std::time::Duration;
use tempfile::TempDir;
use wiremock::{
    matchers::{body_json, method, path, query_param},
    Mock, MockServer, ResponseTemplate,
};

fn command(server: &MockServer, home: &TempDir, args: &[&str]) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .current_dir(home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("IRONFORGE_CONFIG_DIR", home.path())
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(args);
    command
}

fn stdout(result: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&result.get_output().stdout).unwrap()
}

fn page(data: Value) -> ResponseTemplate {
    let total = data.as_array().unwrap().len();
    ResponseTemplate::new(200).set_body_json(json!({
        "data": data,
        "pagination": {"page":1,"per_page":100,"total":total,"total_pages":1,
            "has_next":false,"has_prev":false}
    }))
}

#[tokio::test]
async fn local_status_reuses_one_request_for_current_authored_and_requested() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        assert!(std::process::Command::new("git")
            .current_dir(home.path())
            .args(args)
            .status()
            .unwrap()
            .success());
    };
    git(&["init", "-q", "-b", "feature"]);
    git(&[
        "-c",
        "user.name=A",
        "-c",
        "user.email=a@ifg.invalid",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "head",
    ]);
    git(&[
        "remote",
        "add",
        "origin",
        &format!("{}/git/a/r.git", server.uri()),
    ]);
    let row = json!({"number":5,"title":"A PR","author_id":1,"head_branch":"feature",
        "head_repo_id":null,"owner":"a","repo":"r"});
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1,"username":"a"})))
        .mount(&server)
        .await;
    for route in [
        "/api/v1/repos/a/r/pulls",
        "/api/v1/repos/a/r/review-requests",
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(page(json!([row])))
            .expect(2)
            .mount(&server)
            .await;
    }
    let args = ["-R", "a/r", "pr", "status", "--json"];
    let result = command(&server, &home, &args).assert().success();
    assert!(stdout(&result).get("conflict_status_complete").is_none());
    assert_eq!(server.received_requests().await.unwrap().len(), 3);

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls/5/merge-readiness"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number":5,"strategy":"squash","ready":false,
            "merge":{"state":"clean","reason":null},
            "gates":[{"gate":"status_checks","result":"FAIL","code":"REQUIRED_CHECKS_MISSING"}],
            "branch_protection":{"protected":true}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = command(&server, &home, &args)
        .arg("--conflict-status")
        .assert()
        .success();
    let value = stdout(&result);
    assert_eq!(value["conflict_status_complete"], true);
    for group in ["current", "authored", "requested_reviews"] {
        let status = &value[group][0]["conflict_status"];
        assert_eq!(status["state"], "clean");
        assert_eq!(status["strategy"], "squash");
        assert_eq!(status["checks"], "not_passed");
    }
    let requests = server.received_requests().await.unwrap();
    assert!(requests
        .iter()
        .find(|req| req.url.path().ends_with("merge-readiness"))
        .unwrap()
        .url
        .query()
        .is_none());
}

#[tokio::test]
async fn aggregate_status_preserves_conflicts_and_partial_results_across_repositories() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let a = json!({"owner":"team","repo":"a","number":5,"title":"Actual conflict"});
    let b = json!({"owner":"team","repo":"b","number":5,"title":"Rebase simulation"});
    let c = json!({"owner":"team","repo":"c","number":5,"title":"Temporarily unavailable"});
    for (section, data) in [
        ("requested_reviews", json!([a, b])),
        ("authored_pulls", json!([a, c])),
    ] {
        Mock::given(method("GET"))
            .and(path("/api/v1/users/me/work-items"))
            .and(query_param("section", section))
            .and(query_param("org", "team"))
            .respond_with(page(data))
            .expect(1)
            .mount(&server)
            .await;
    }
    for (repo, strategy, state) in [("a", "merge", "conflicts"), ("b", "rebase", "clean")] {
        Mock::given(method("GET"))
            .and(path(format!(
                "/api/v1/repos/team/{repo}/pulls/5/merge-readiness"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "number":5,"strategy":strategy,"merge":{"state":state},
                "branch_protection":{"protected":false}
            })))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/team/c/pulls/5/merge-readiness"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;

    let result = command(
        &server,
        &home,
        &[
            "pr",
            "status",
            "--org",
            "team",
            "--jsonl",
            "--conflict-status",
        ],
    )
    .assert()
    .code(1);
    let value = stdout(&result);
    assert_eq!(value["complete"], false);
    assert_eq!(value["conflict_status_complete"], false);
    let requests = &value["sections"]["requested_reviews"]["items"];
    let authored = &value["sections"]["authored_pulls"]["items"];
    assert_eq!(
        requests[0]["conflict_status"],
        authored[0]["conflict_status"]
    );
    assert_eq!(requests[0]["conflict_status"]["state"], "conflicts");
    assert_eq!(
        requests[1]["conflict_status"]["reason"],
        "REBASE_REPLAY_NOT_SIMULATED"
    );
    assert_eq!(authored[1]["conflict_status"]["state"], "unavailable");
    assert_eq!(
        authored[1]["conflict_status"]["reason"],
        "READINESS_REQUEST_FAILED"
    );
    assert_eq!(
        result
            .get_output()
            .stdout
            .iter()
            .filter(|&&b| b == b'\n')
            .count(),
        1
    );
}

#[tokio::test]
async fn readiness_deadline_preserves_completed_rows() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (section, data) in [
        ("requested_reviews", json!([])),
        (
            "authored_pulls",
            json!([
                {"owner":"a","repo":"r","number":1},
                {"owner":"a","repo":"r","number":2}
            ]),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path("/api/v1/users/me/work-items"))
            .and(query_param("section", section))
            .respond_with(page(data))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls/1/merge-readiness"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls/2/merge-readiness"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number":2,"strategy":"merge","merge":{"state":"clean"},
            "branch_protection":{"protected":false}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = command(
        &server,
        &home,
        &["pr", "status", "--all", "--conflict-status", "--json"],
    )
    .timeout(Duration::from_secs(22))
    .assert()
    .code(1);
    let value = stdout(&result);
    let rows = &value["sections"]["authored_pulls"]["items"];
    assert_eq!(rows[0]["conflict_status"]["reason"], "READINESS_TIMEOUT");
    assert_eq!(rows[1]["conflict_status"]["state"], "clean");
    assert_eq!(value["conflict_status_complete"], false);
}

#[tokio::test]
async fn browser_and_review_flags_are_validated_before_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for flag in [
        "--watch",
        "--json",
        "--jsonl",
        "--list-fields",
        "--required",
    ] {
        command(
            &server,
            &home,
            &["-R", "a/r", "pr", "checks", "5", "--web", flag],
        )
        .assert()
        .code(2);
    }
    for flag in ["--approve", "--request-changes"] {
        command(
            &server,
            &home,
            &["-R", "a/r", "pr", "review", "5", "-c", flag],
        )
        .assert()
        .code(2);
    }
    command(
        &server,
        &home,
        &[
            "-R",
            "a/r",
            "pr",
            "review",
            "5",
            "-c",
            "--body-file",
            "-",
            "--no-input",
        ],
    )
    .write_stdin(" \n")
    .assert()
    .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
    for leaf in ["ready", "dismiss-review"] {
        let result = command(&server, &home, &["schema", "pr", leaf])
            .assert()
            .success();
        let value = stdout(&result);
        assert_eq!(value["commands"][0]["effect"], "write");
        assert_eq!(value["commands"][0]["accepts_idempotency_key"], true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let opener = home.path().join(if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        });
        std::fs::write(&opener, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(opener, std::fs::Permissions::from_mode(0o700)).unwrap();
        let old_path = std::env::var_os("PATH").unwrap();
        let path = std::env::join_paths(
            std::iter::once(home.path().to_owned()).chain(std::env::split_paths(&old_path)),
        )
        .unwrap();
        let url = format!("{}/a/r/pulls/5\n", server.uri());
        command(&server, &home, &["-R", "a/r", "pr", "checks", "5", "--web"])
            .env("PATH", path)
            .assert()
            .success()
            .stdout(url);
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn editor_failures_and_failed_comment_posts_do_not_retry() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for command_name in ["issue", "pr"] {
        command(
            &server,
            &home,
            &[
                "-R",
                "a/r",
                command_name,
                "comment",
                "5",
                "--editor",
                "--no-input",
            ],
        )
        .env("VISUAL", "does-not-exist")
        .assert()
        .code(2);
        for flag in ["--body", "--body-file"] {
            command(
                &server,
                &home,
                &[
                    "-R",
                    "a/r",
                    command_name,
                    "comment",
                    "5",
                    "--editor",
                    flag,
                    "text",
                ],
            )
            .assert()
            .code(2);
        }
        command(
            &server,
            &home,
            &[
                "-R",
                "a/r",
                command_name,
                "comment",
                "5",
                "--delete-last",
                "--editor",
            ],
        )
        .assert()
        .code(2);
        #[cfg(unix)]
        {
            let args = ["-R", "a/r", command_name, "comment", "5", "--editor"];
            command(&server, &home, &args)
                .env("VISUAL", "true")
                .assert()
                .code(2);
            command(&server, &home, &args)
                .env("VISUAL", "false")
                .assert()
                .failure();
        }
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    #[cfg(unix)]
    {
        let file = home.path().join("body.md");
        std::fs::write(&file, "# heading\n\nAll of the body.\n").unwrap();
        let script = home.path().join("editor.sh");
        std::fs::write(&script, "cp \"$1\" \"$2\"\n").unwrap();
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/a/r/pulls/5/reviews"))
            .and(body_json(
                json!({"action":"comment","body":"# heading\n\nAll of the body.\n"}),
            ))
            .respond_with(ResponseTemplate::new(502))
            .expect(1)
            .mount(&server)
            .await;
        command(
            &server,
            &home,
            &["-R", "a/r", "pr", "comment", "5", "--editor"],
        )
        .env(
            "VISUAL",
            format!("sh '{}' '{}'", script.display(), file.display()),
        )
        .assert()
        .failure();
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}
