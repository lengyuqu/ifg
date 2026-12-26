//! `ifg variable list/get/set/delete`: ordinary configuration with optional
//! environment scope.

use std::time::Duration;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{body_json, method, path, query_param},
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

fn variable(name: &str, value: &str, environment: Option<&str>) -> Value {
    json!({
        "name": name,
        "value": value,
        "environment": environment,
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z"
    })
}

#[tokio::test]
async fn list_shows_values_and_filters_by_environment_scope() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/variables"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            variable("MODE", "repo", None),
            variable("MODE", "prod", Some("production"))
        ])))
        .expect(2)
        .mount(&server)
        .await;
    let all = command(&server, &home)
        .args(["variable", "list", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&all.get_output().stdout).unwrap();
    assert_eq!(value.as_array().unwrap().len(), 2);
    assert_eq!(value[0]["value"], "repo");

    let table = command(&server, &home)
        .args(["variable", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&table.get_output().stdout).into_owned();
    assert!(stdout.contains("MODE"), "{stdout}");
    assert!(stdout.contains("repo"), "{stdout}");
    assert!(stdout.contains("prod"), "{stdout}");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/variables"))
        .and(query_param("environment", "production"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([variable(
            "MODE",
            "prod",
            Some("production")
        )])))
        .expect(2)
        .mount(&server)
        .await;
    let scoped = command(&server, &home)
        .args(["variable", "list", "--environment", "production", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&scoped.get_output().stdout).unwrap();
    assert_eq!(value.as_array().unwrap().len(), 1);
    assert_eq!(value[0]["environment"], "production");
    let scoped_table = command(&server, &home)
        .args(["variable", "list", "--environment", "production"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&scoped_table.get_output().stdout).into_owned();
    assert!(stdout.contains("production"), "{stdout}");
}

#[tokio::test]
async fn get_reads_repository_or_environment_scope_and_reports_404() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/variables/MODE"))
        .respond_with(ResponseTemplate::new(200).set_body_json(variable("MODE", "repo", None)))
        .expect(1)
        .mount(&server)
        .await;
    let plain = command(&server, &home)
        .args(["variable", "get", "MODE", "-q", "{{.value}}"])
        .assert()
        .success();
    assert_eq!(plain.get_output().stdout, b"repo\n");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/variables/MODE"))
        .and(query_param("environment", "production"))
        .respond_with(ResponseTemplate::new(200).set_body_json(variable(
            "MODE",
            "prod",
            Some("production"),
        )))
        .expect(1)
        .mount(&server)
        .await;
    let scoped = command(&server, &home)
        .args([
            "variable",
            "get",
            "MODE",
            "--environment",
            "production",
            "--json",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&scoped.get_output().stdout).unwrap();
    assert_eq!(value["value"], "prod");
    assert_eq!(value["environment"], "production");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/variables/MISSING"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "variable not found"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let missing = command(&server, &home)
        .args(["variable", "get", "MISSING"])
        .assert()
        .code(8);
    let stderr = String::from_utf8_lossy(&missing.get_output().stderr).into_owned();
    assert!(stderr.contains("predate"), "{stderr}");
}

#[tokio::test]
async fn set_sends_value_and_environment_and_validates_names_locally() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/actions/variables/MODE"))
        .and(body_json(
            json!({"value": "prod", "environment": "production"}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(variable(
            "MODE",
            "prod",
            Some("production"),
        )))
        .expect(1)
        .mount(&server)
        .await;

    let result = command(&server, &home)
        .args([
            "variable",
            "set",
            "MODE",
            "prod",
            "--environment",
            "production",
            "--json",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(value["value"], "prod");
    assert_eq!(value["environment"], "production");

    for (name, env) in [
        ("CI_JOB_TOKEN", None),
        ("lowercase", None),
        ("PATH", None),
        ("IRONFORGE_CI_OUTPUT_X", None),
        ("MODE", Some(" ")),
        ("MODE", Some("bad\nenv")),
    ] {
        let mut cmd = command(&server, &home);
        cmd.args(["variable", "set", name, "value"]);
        if let Some(env) = env {
            cmd.args(["--environment", env]);
        }
        let refused = cmd.assert().code(2);
        let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
        assert!(stderr.contains("invalid"), "{name} {env:?}: {stderr}");
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn delete_requires_yes_and_sends_environment_scope() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/actions/variables/MODE"))
        .and(query_param("environment", "production"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let refused = command(&server, &home)
        .args([
            "--no-input",
            "variable",
            "delete",
            "MODE",
            "--environment",
            "production",
        ])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    assert!(stderr.contains("--yes"), "{stderr}");
    assert!(server.received_requests().await.unwrap().is_empty());

    let deleted = command(&server, &home)
        .args([
            "variable",
            "delete",
            "MODE",
            "--environment",
            "production",
            "--yes",
            "--json",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&deleted.get_output().stdout).unwrap();
    assert_eq!(
        value,
        json!({"deleted": true, "name": "MODE", "environment": "production"})
    );
}

#[tokio::test]
async fn forbidden_is_auth_exit_and_idempotency_key_is_refused() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let refused = command(&server, &home)
        .args([
            "--idempotency-key",
            "k-1",
            "variable",
            "set",
            "MODE",
            "prod",
        ])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    assert!(
        stderr.contains("does not accept an idempotency key"),
        "{stderr}"
    );
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/actions/variables/MODE"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code": "FORBIDDEN", "message": "repository admin access required"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let denied = command(&server, &home)
        .args(["variable", "set", "MODE", "prod"])
        .assert()
        .code(4);
    let stderr = String::from_utf8_lossy(&denied.get_output().stderr).into_owned();
    assert!(
        stderr.contains("FORBIDDEN") || stderr.contains("403"),
        "{stderr}"
    );
}

#[tokio::test]
async fn dotenv_variable_import_validates_before_writes_and_reports_only_failed_names() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for input in [
        "A=1\nA=2\n",
        "A=1\nBAD LINE",
        "A=1\nCI_JOB_TOKEN=never",
        "# empty\n",
    ] {
        command(&server, &home)
            .args(["variable", "set", "--env-file", "-"])
            .write_stdin(input)
            .assert()
            .code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    for (name, value, status) in [("A", "x", 201), ("B", "team green", 403)] {
        Mock::given(method("PUT"))
            .and(path(format!(
                "/api/v1/repos/alice/demo/actions/variables/{name}"
            )))
            .and(body_json(json!({"value":value,"environment":"prod"})))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({"name":name,"value":value,"message":"team green"})),
            )
            .expect(1)
            .mount(&server)
            .await;
    }
    let result = command(&server, &home)
        .args([
            "variable",
            "set",
            "--environment",
            "prod",
            "--env-file",
            "-",
            "--json",
        ])
        .write_stdin("A=x\nexport B='team green'\n")
        .assert()
        .code(1);
    let data: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(data["requested"], 2);
    assert_eq!(data["succeeded"][0]["name"], "A");
    assert_eq!(data["failed"][0]["name"], "B");
    assert_eq!(data["partial"], true);
    assert_eq!(data["complete"], false);
    assert!(!data.to_string().contains("team green"));
    assert!(!String::from_utf8_lossy(&result.get_output().stderr).contains("team green"));
}

#[tokio::test]
async fn dotenv_file_import_rejects_ambiguous_positionals() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let file = home.path().join("vars.env");
    std::fs::write(&file, "LANGUAGE=rust\n").unwrap();
    command(&server, &home)
        .args(["variable", "set", "OTHER", "demo", "--env-file"])
        .arg(&file)
        .assert()
        .code(2);
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/actions/variables/LANGUAGE"))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(json!({"name":"LANGUAGE","value":"rust"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    command(&server, &home)
        .args(["variable", "set", "--env-file"])
        .arg(&file)
        .assert()
        .success();
}
