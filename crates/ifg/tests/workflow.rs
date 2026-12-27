//! `ifg workflow` against a mock server: the request shapes the CLI sends and
//! the decisions it makes before sending anything.
//!
//! These tests are about the client contract, not the server's behaviour: the
//! server side is covered by rg-ci's end-to-end tests.

use assert_cmd::Command;
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{body_partial_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn command(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .args(["-R", "alice/demo"]);
    cmd
}

fn workflow(id: &str, name: &str, enabled: bool, manual: &str) -> serde_json::Value {
    json!({
        "id": id,
        "path": id,
        "name": name,
        "format": "gitea_actions",
        "triggers": {"events": ["workflow_dispatch"], "schedules": [], "push_branches": []},
        "manual": manual,
        "inputs": [
            {"name": "target", "kind": "string", "required": true, "options": []},
            {"name": "dry_run", "kind": "boolean", "default": "false", "options": []},
            {"name": "region", "kind": "choice", "options": ["eu", "us"]}
        ],
        "jobs": ["deploy"],
        "enabled": enabled,
        "version": 1,
        "can_run": enabled && manual == "dispatch"
    })
}

fn list_body(workflows: Vec<serde_json::Value>) -> serde_json::Value {
    json!({"commit_sha": "0123456789abcdef0123456789abcdef01234567", "workflows": workflows})
}

#[tokio::test]
async fn list_prints_definitions_with_source_and_enabled_state() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list_body(vec![
            workflow(".gitea/workflows/release.yml", "Release", true, "dispatch"),
            workflow(".gitea/workflows/build.yml", "Build", false, "none"),
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let output = command(&server, &home)
        .args(["workflow", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains(".gitea/workflows/release.yml"), "{stdout}");
    assert!(stdout.contains("gitea_actions"), "{stdout}");
    // The enabled state is a column, not an omission.
    assert!(stdout.contains("no"), "{stdout}");
}

#[tokio::test]
async fn list_json_keeps_the_server_shape_and_the_ref_is_passed_through() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .and(query_param("ref", "refs/heads/release"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(list_body(vec![workflow(
                ".gitea/workflows/release.yml",
                "Release",
                true,
                "dispatch",
            )])),
        )
        .expect(1)
        .mount(&server)
        .await;

    let output = command(&server, &home)
        .args(["--json", "workflow", "list", "--ref", "refs/heads/release"])
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(
        value["commit_sha"],
        "0123456789abcdef0123456789abcdef01234567"
    );
    assert_eq!(value["workflows"][0]["id"], ".gitea/workflows/release.yml");
}

#[tokio::test]
async fn list_enabled_filter_keeps_the_wrapper_shape() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list_body(vec![
            workflow(".gitea/workflows/a.yml", "A", true, "dispatch"),
            workflow(".gitea/workflows/b.yml", "B", false, "dispatch"),
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let output = command(&server, &home)
        .args(["--json", "workflow", "list", "--enabled", "false"])
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["workflows"].as_array().unwrap().len(), 1);
    assert_eq!(value["workflows"][0]["id"], ".gitea/workflows/b.yml");
}

#[tokio::test]
async fn view_percent_encodes_the_id_so_it_stays_one_segment() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/demo/workflows/.gitea%2Fworkflows%2Frelease.yml",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(workflow(
            ".gitea/workflows/release.yml",
            "Release",
            true,
            "dispatch",
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(list_body(vec![workflow(
                ".gitea/workflows/release.yml",
                "Release",
                true,
                "dispatch",
            )])),
        )
        .mount(&server)
        .await;

    let output = command(&server, &home)
        .args(["--json", "workflow", "view", ".gitea/workflows/release.yml"])
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["name"], "Release");
}

#[tokio::test]
async fn an_ambiguous_name_is_refused_with_the_ids_to_choose_between() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list_body(vec![
            workflow(".gitea/workflows/a.yml", "Deploy", true, "dispatch"),
            workflow(".gitea/workflows/b.yml", "Deploy", true, "dispatch"),
        ])))
        .mount(&server)
        .await;

    let output = command(&server, &home)
        .args(["workflow", "view", "Deploy"])
        .assert()
        .failure()
        .code(2);
    let stderr = String::from_utf8(output.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("ambiguous"), "{stderr}");
    assert!(stderr.contains(".gitea/workflows/a.yml"), "{stderr}");
    assert!(stderr.contains(".gitea/workflows/b.yml"), "{stderr}");
}

#[tokio::test]
async fn run_sends_the_ref_and_inputs_and_prints_the_pipeline_number() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(list_body(vec![workflow(
                ".gitea/workflows/release.yml",
                "Release",
                true,
                "dispatch",
            )])),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(
            "/api/v1/repos/alice/demo/workflows/.gitea%2Fworkflows%2Frelease.yml/dispatches",
        ))
        .and(body_partial_json(json!({
            "ref": "refs/heads/release",
            "inputs": {"target": "staging", "region": "eu"}
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 42,
            "status": "pending",
            "commit_sha": "abc",
            "ref_name": "refs/heads/release",
            "workflow_id": ".gitea/workflows/release.yml"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let output = command(&server, &home)
        .args([
            "workflow",
            "run",
            ".gitea/workflows/release.yml",
            "--ref",
            "refs/heads/release",
            "--input",
            "target=staging",
            "--input",
            "region=eu",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("42"), "{stdout}");
}

#[tokio::test]
async fn run_refuses_an_undeclared_input_without_sending_anything() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(list_body(vec![workflow(
                ".gitea/workflows/release.yml",
                "Release",
                true,
                "dispatch",
            )])),
        )
        .mount(&server)
        .await;
    // No POST mock: any dispatch would 404 and fail the assertion differently.
    let output = command(&server, &home)
        .args([
            "workflow",
            "run",
            ".gitea/workflows/release.yml",
            "--input",
            "target=staging",
            "--input",
            "nonsense=1",
        ])
        .assert()
        .failure()
        .code(2);
    let stderr = String::from_utf8(output.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("does not declare input"), "{stderr}");
    assert!(stderr.contains("target"), "{stderr}");
}

#[tokio::test]
async fn run_refuses_a_mistyped_input_before_sending() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(list_body(vec![workflow(
                ".gitea/workflows/release.yml",
                "Release",
                true,
                "dispatch",
            )])),
        )
        .mount(&server)
        .await;

    for (name, value, needle) in [
        ("dry_run", "yes", "true or false"),
        ("region", "apac", "must be one of"),
    ] {
        let output = command(&server, &home)
            .args([
                "workflow",
                "run",
                ".gitea/workflows/release.yml",
                "--input",
                "target=staging",
                "--input",
                &format!("{name}={value}"),
            ])
            .assert()
            .failure()
            .code(2);
        let stderr = String::from_utf8(output.get_output().stderr.clone()).unwrap();
        assert!(stderr.contains(needle), "{name}: {stderr}");
    }
}

#[tokio::test]
async fn run_refuses_a_missing_required_input_and_names_the_flag() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(list_body(vec![workflow(
                ".gitea/workflows/release.yml",
                "Release",
                true,
                "dispatch",
            )])),
        )
        .mount(&server)
        .await;

    let output = command(&server, &home)
        .args(["workflow", "run", ".gitea/workflows/release.yml"])
        .assert()
        .failure()
        .code(2);
    let stderr = String::from_utf8(output.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("--input target=VALUE"), "{stderr}");
}

#[tokio::test]
async fn run_refuses_a_disabled_or_non_dispatchable_workflow() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list_body(vec![
            workflow(".gitea/workflows/off.yml", "Off", false, "dispatch"),
            workflow(".gitea/workflows/push.yml", "Push only", true, "none"),
            workflow(".gitea/workflows/gate.yml", "Gate", true, "job"),
        ])))
        .mount(&server)
        .await;

    for (selector, needle) in [
        (".gitea/workflows/off.yml", "is disabled"),
        (
            ".gitea/workflows/push.yml",
            "does not declare workflow_dispatch",
        ),
        (".gitea/workflows/gate.yml", "manual job"),
    ] {
        let output = command(&server, &home)
            .args(["workflow", "run", selector])
            .assert()
            .failure()
            .code(2);
        let stderr = String::from_utf8(output.get_output().stderr.clone()).unwrap();
        assert!(stderr.contains(needle), "{selector}: {stderr}");
    }
}

#[tokio::test]
async fn disable_asks_for_confirmation_and_never_assumes_yes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(list_body(vec![workflow(
                ".gitea/workflows/release.yml",
                "Release",
                true,
                "dispatch",
            )])),
        )
        .mount(&server)
        .await;

    // `--no-input` forbids prompting, and the command has no --yes here, so it
    // must refuse rather than proceed.
    let output = command(&server, &home)
        .args([
            "--no-input",
            "workflow",
            "disable",
            ".gitea/workflows/release.yml",
        ])
        .assert()
        .failure()
        .code(2);
    let stderr = String::from_utf8(output.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("--yes"), "{stderr}");
}

#[tokio::test]
async fn disable_with_yes_sends_the_expected_version() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(list_body(vec![workflow(
                ".gitea/workflows/release.yml",
                "Release",
                true,
                "dispatch",
            )])),
        )
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(
            "/api/v1/repos/alice/demo/workflows/.gitea%2Fworkflows%2Frelease.yml/enabled",
        ))
        .and(query_param("expected_version", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": ".gitea/workflows/release.yml",
            "enabled": false,
            "version": 2,
            "changed": true
        })))
        .expect(1)
        .mount(&server)
        .await;

    let output = command(&server, &home)
        .args([
            "workflow",
            "disable",
            ".gitea/workflows/release.yml",
            "--yes",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("disabled"), "{stdout}");
}

#[tokio::test]
async fn enable_is_idempotent_only_when_asked() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(list_body(vec![workflow(
                ".gitea/workflows/release.yml",
                "Release",
                true,
                "dispatch",
            )])),
        )
        .mount(&server)
        .await;

    // Already enabled, no --if-changed: a conflict, not silence.
    let output = command(&server, &home)
        .args(["workflow", "enable", ".gitea/workflows/release.yml"])
        .assert()
        .failure();
    let stderr = String::from_utf8(output.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("already enabled"), "{stderr}");

    // With --if-changed it is a no-op that still reports the state.
    let output = command(&server, &home)
        .args([
            "--json",
            "workflow",
            "enable",
            ".gitea/workflows/release.yml",
            "--if-changed",
        ])
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["enabled"], true);
    assert_eq!(value["changed"], false);
}

#[tokio::test]
async fn a_server_without_the_workflow_api_says_so() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "not found"}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let output = command(&server, &home)
        .args(["workflow", "list"])
        .assert()
        .failure()
        .code(8);
    let stderr = String::from_utf8(output.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("predates"), "{stderr}");
}

#[tokio::test]
async fn a_permission_failure_keeps_its_exit_code() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code": "FORBIDDEN", "message": "access denied"}
        })))
        .expect(1)
        .mount(&server)
        .await;

    command(&server, &home)
        .args(["workflow", "list"])
        .assert()
        .failure()
        .code(4);
}

#[tokio::test]
async fn run_wait_follows_the_dispatched_pipeline() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(list_body(vec![workflow(
                ".gitea/workflows/release.yml",
                "Release",
                true,
                "dispatch",
            )])),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(
            "/api/v1/repos/alice/demo/workflows/.gitea%2Fworkflows%2Frelease.yml/dispatches",
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 7, "status": "pending", "ref_name": "refs/heads/main"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"pipeline": {"id": 7, "status": "success"}, "stages": []})),
        )
        .mount(&server)
        .await;

    let output = command(&server, &home)
        .args([
            "--json",
            "workflow",
            "run",
            ".gitea/workflows/release.yml",
            "--input",
            "target=staging",
            "--wait",
            "--timeout",
            "5",
        ])
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    // `--wait` prints the terminal pipeline, exactly like `ci run --wait`.
    assert_eq!(value["pipeline"]["status"], "success");
}

async fn dispatch_fixture(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(list_body(vec![workflow(
                ".gitea/workflows/release.yml",
                "Release",
                true,
                "dispatch",
            )])),
        )
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":42,"status":"pending"})))
        .mount(server)
        .await;
}

#[tokio::test]
async fn input_sources_never_silently_override_or_ignore_a_pipe() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    dispatch_fixture(&server).await;
    for (flags, stdin) in [
        (vec!["--json"], r#"{"target":"pipe"}"#),
        (vec!["--input", "target=x"], "not-json"),
        (vec!["--input", "target=x", "--input", "target=y"], ""),
        (vec!["-f", "target=x", "-F", "target=y"], ""),
        (vec!["-F", "target=@-", "-F", "region=@-"], "text"),
        (vec!["--input", "target=x", "--inputs-json", "-"], "{}"),
        (
            vec!["--inputs-json", "-"],
            r#"{"target":"one","target":"two"}"#,
        ),
        (
            vec!["--inputs-json", "-"],
            r#"{"target":"one","dry_run":"not-a-boolean"}"#,
        ),
        (
            vec!["--inputs-json", "-"],
            r#"{"target":"one","region":"unknown"}"#,
        ),
        (
            vec!["--inputs-json", "-"],
            r#"{"target":"one","unknown":false}"#,
        ),
        (vec!["--inputs-json", "-"], r#"{"target":"\u0000"}"#),
        (vec!["--inputs-json", "-"], r#"{"target":{}}"#),
        (vec!["--inputs-json", "-"], "[]"),
        (vec!["--inputs-json", "-"], ""),
        (vec!["--inputs-json", "-"], "broken"),
    ] {
        command(&server, &home)
            .args(["workflow", "run", "Release"])
            .args(flags)
            .write_stdin(stdin)
            .assert()
            .code(2);
    }
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.method == "GET"));
}

#[tokio::test]
async fn dispatch_json_and_fields_are_explicit_and_independent_of_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    dispatch_fixture(&server).await;
    let file = home.path().join("inputs.json");
    let json = r#"{"target":"from file","dry_run":true,"region":"us"}"#;
    std::fs::write(&file, format!("\u{feff}{json}")).unwrap();
    let arg = format!("target=@{}", file.display());
    for (flags, stdin) in [
        (vec!["--inputs-json", "-"], json),
        (vec!["--inputs-json", file.to_str().unwrap()], ""),
        (
            vec!["--raw-field", "target=@literal", "-F", "region=@-"],
            "eu",
        ),
        (vec!["--field", &arg], ""),
        (vec!["-f", "target=raw=value"], ""),
    ] {
        let out = command(&server, &home)
            .args(["--json", "workflow", "run", "Release"])
            .args(flags)
            .write_stdin(stdin)
            .assert()
            .success();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out.get_output().stdout).unwrap()["id"],
            42
        );
    }
    let inputs: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method == "POST")
        .map(|r| r.body_json::<serde_json::Value>().unwrap()["inputs"].clone())
        .collect();
    assert_eq!(inputs.len(), 5);
    assert_eq!(
        inputs[0],
        json!({"target":"from file","dry_run":"true","region":"us"})
    );
    assert_eq!(inputs[1], inputs[0]);
    assert_eq!(inputs[2], json!({"target":"@literal","region":"eu"}));
    assert_eq!(inputs[3], json!({"target":json}));
    assert_eq!(inputs[4], json!({"target":"raw=value"}));
}

#[tokio::test]
async fn idle_unclosed_pipe_fails_promptly_instead_of_dispatching_defaults() {
    use std::process::{Command as Child, Stdio};
    use std::time::{Duration, Instant};
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    dispatch_fixture(&server).await;
    let mut child = Child::new(env!("CARGO_BIN_EXE_ifg"))
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("IRONFORGE_CONFIG_DIR", home.path())
        .args([
            "--no-input",
            "-R",
            "alice/demo",
            "workflow",
            "run",
            "Release",
            "--input",
            "target=prod",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(2));
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("unused stdin stalled workflow dispatch");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}
