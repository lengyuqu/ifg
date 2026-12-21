//! `ifg secret list/set/delete`: the value comes only from controlled input
//! and never appears in arguments, output, JSON, logs or error messages.

use std::time::Duration;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{body_json, method, path},
    Mock, MockServer, ResponseTemplate,
};

fn command(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .timeout(Duration::from_secs(20))
        .args(["-R", "alice/demo"]);
    cmd
}

fn assert_no_secret(output: &std::process::Output, secret: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains(secret), "stdout leaked secret: {stdout}");
    assert!(!stderr.contains(secret), "stderr leaked secret: {stderr}");
}

#[tokio::test]
async fn list_returns_names_and_timestamps_only() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/secrets"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "name": "DEPLOY_TOKEN",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-02T00:00:00Z"
        }])))
        .expect(2)
        .mount(&server)
        .await;

    let json_out = command(&server, &home)
        .args(["secret", "list", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&json_out.get_output().stdout).unwrap();
    assert_eq!(value[0]["name"], "DEPLOY_TOKEN");
    let table = command(&server, &home)
        .args(["secret", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&table.get_output().stdout).into_owned();
    assert!(stdout.contains("DEPLOY_TOKEN"), "{stdout}");
}

#[tokio::test]
async fn set_reads_from_file_stdin_or_prompt_source_and_never_prints_the_value() {
    let secret = "s3cr3t-value-123";
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    Mock::given(method("PUT"))
        .and(path(
            "/api/v1/repos/alice/demo/actions/secrets/DEPLOY_TOKEN",
        ))
        .and(body_json(json!({"value": secret})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "name": "DEPLOY_TOKEN",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        })))
        .expect(4)
        .mount(&server)
        .await;

    let file = work.path().join("secret.txt");
    std::fs::write(&file, format!("{secret}\n")).unwrap();

    // 1. File input (trailing newline trimmed), verbose logging must not leak.
    let from_file = command(&server, &home)
        .args(["-vv", "secret", "set", "DEPLOY_TOKEN", "--file"])
        .arg(&file)
        .assert()
        .success();
    assert_no_secret(from_file.get_output(), secret);

    // 2. Explicit --stdin works under --no-input.
    let from_stdin = command(&server, &home)
        .args([
            "--no-input",
            "secret",
            "set",
            "DEPLOY_TOKEN",
            "--stdin",
            "--json",
        ])
        .write_stdin(format!("{secret}\n"))
        .assert()
        .success();
    assert_no_secret(from_stdin.get_output(), secret);
    let value: Value = serde_json::from_slice(&from_stdin.get_output().stdout).unwrap();
    assert_eq!(value["name"], "DEPLOY_TOKEN");
    assert!(value.get("value").is_none());

    // 3. --file - reads stdin.
    let dash = command(&server, &home)
        .args(["secret", "set", "DEPLOY_TOKEN", "--file", "-"])
        .write_stdin(secret.to_string())
        .assert()
        .success();
    assert_no_secret(dash.get_output(), secret);

    // 4. Redirected stdin without a flag is still controlled stdin input.
    let piped = command(&server, &home)
        .args(["secret", "set", "DEPLOY_TOKEN", "-q", "{{.name}}"])
        .write_stdin(format!("{secret}\n"))
        .assert()
        .success();
    assert_eq!(piped.get_output().stdout, b"DEPLOY_TOKEN\n");
    assert_no_secret(piped.get_output(), secret);
}

#[tokio::test]
async fn no_input_refuses_prompt_and_bad_names_or_values_fail_before_network() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    // No mocks: any request would fail differently; expect no calls at all.
    let refused = command(&server, &home)
        .args(["--no-input", "secret", "set", "DEPLOY_TOKEN"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    assert!(stderr.contains("--file"), "{stderr}");
    assert!(stderr.contains("--stdin"), "{stderr}");

    let file = work.path().join("value.txt");
    std::fs::write(&file, "secret-value").unwrap();
    for name in ["CI_JOB_TOKEN", "lowercase", "IRONFORGE_CI_OUTPUT_X", "PATH"] {
        let bad = command(&server, &home)
            .args(["secret", "set", name, "--file"])
            .arg(&file)
            .assert()
            .code(2);
        let stderr = String::from_utf8_lossy(&bad.get_output().stderr).into_owned();
        assert!(
            stderr.contains("reserved") || stderr.contains("invalid"),
            "{stderr}"
        );
        assert!(!stderr.contains("secret-value"), "{stderr}");
    }

    let short = work.path().join("short.txt");
    std::fs::write(&short, "abc").unwrap();
    let bad = command(&server, &home)
        .args(["secret", "set", "DEPLOY_TOKEN", "--file"])
        .arg(&short)
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&bad.get_output().stderr).into_owned();
    assert!(stderr.contains("at least 4 bytes"), "{stderr}");
    assert!(!stderr.contains("abc"), "{stderr}");

    let binary = work.path().join("binary.bin");
    std::fs::write(&binary, [0xff, 0xfe, 0xfd, 0xfc]).unwrap();
    let bad = command(&server, &home)
        .args(["secret", "set", "DEPLOY_TOKEN", "--file"])
        .arg(&binary)
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&bad.get_output().stderr).into_owned();
    assert!(stderr.contains("UTF-8"), "{stderr}");

    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn delete_confirms_then_deletes_and_reports_old_servers() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("DELETE"))
        .and(path(
            "/api/v1/repos/alice/demo/actions/secrets/DEPLOY_TOKEN",
        ))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let refused = command(&server, &home)
        .args(["--no-input", "secret", "delete", "DEPLOY_TOKEN"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    assert!(stderr.contains("--yes"), "{stderr}");
    assert!(server.received_requests().await.unwrap().is_empty());

    let deleted = command(&server, &home)
        .args(["secret", "delete", "DEPLOY_TOKEN", "--yes", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&deleted.get_output().stdout).unwrap();
    assert_eq!(value, json!({"deleted": true, "name": "DEPLOY_TOKEN"}));

    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/actions/secrets/MISSING"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "CI secret not found"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let missing = command(&server, &home)
        .args(["secret", "delete", "MISSING", "--yes"])
        .assert()
        .code(8);
    let stderr = String::from_utf8_lossy(&missing.get_output().stderr).into_owned();
    assert!(stderr.contains("predate"), "{stderr}");
}

#[tokio::test]
async fn idempotency_key_is_refused_before_any_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let file = work.path().join("value.txt");
    std::fs::write(&file, "secret-value").unwrap();
    let result = command(&server, &home)
        .args([
            "--idempotency-key",
            "k-1",
            "secret",
            "set",
            "DEPLOY_TOKEN",
            "--file",
        ])
        .arg(&file)
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&result.get_output().stderr).into_owned();
    assert!(
        stderr.contains("does not accept an idempotency key"),
        "{stderr}"
    );
    assert!(!stderr.contains("secret-value"), "{stderr}");
    assert!(server.received_requests().await.unwrap().is_empty());
}
