//! `ifg pr merge --auto`: `--json` stdout must parse as a single JSON
//! document, and `-q/--template` must be honoured instead of ignored.

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

fn command(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .args(["-R", "a/r", "pr", "merge", "5", "--auto"]);
    cmd
}

async fn mount_auto_merge(server: &MockServer) {
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/a/r/pulls/5/auto-merge"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "enabled": true,
            "strategy": "merge",
            "message": "auto-merge enabled"
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn json_mode_prints_only_json() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_auto_merge(&server).await;

    let output = command(&server, &home).args(["--json"]).assert().success();
    let stdout = String::from_utf8_lossy(&output.get_output().stdout).into_owned();
    // The old output appended "Auto-merge enabled …" after the JSON, which
    // broke every scripted consumer.
    let value: Value = serde_json::from_str(&stdout).unwrap_or_else(|error| {
        panic!("stdout is not one JSON document ({error}): {stdout:?}");
    });
    assert_eq!(value["enabled"], true);

    let stderr = String::from_utf8_lossy(&output.get_output().stderr).into_owned();
    assert!(stderr.contains("Auto-merge enabled"), "stderr: {stderr}");
}

#[tokio::test]
async fn template_mode_renders_the_response() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_auto_merge(&server).await;

    let output = command(&server, &home)
        .args(["-q", "{{.strategy}}"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&output.get_output().stdout).into_owned();
    assert_eq!(stdout.trim(), "merge");
}

async fn auto_outcome(server: &MockServer, value: Value) {
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/a/r/pulls/5/auto-merge"))
        .respond_with(ResponseTemplate::new(200).set_body_json(value))
        .mount(server)
        .await;
}

#[tokio::test]
async fn completed_auto_merge_reports_commit_and_cleanup_without_dumping_json() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let outcome = json!({
        "status":"merged", "strategy":"squash",
        "merge":{"merge_commit_sha":"0123456789abcdef", "strategy":"squash",
            "branch_cleanup":{"status":"deleted","branch":"topic"}}
    });
    auto_outcome(&server, outcome.clone()).await;
    let human = command(&server, &home).assert().success();
    let stdout = String::from_utf8_lossy(&human.get_output().stdout);
    assert!(
        stdout.contains("Merged a/r#5 (squash): 0123456789ab"),
        "{stdout}"
    );
    assert!(stdout.contains("Deleted the merged source branch topic."));
    assert!(!stdout.contains("enabled") && !stdout.contains('{'));
    let structured = command(&server, &home).arg("--json").assert().success();
    assert_eq!(
        serde_json::from_slice::<Value>(&structured.get_output().stdout).unwrap(),
        outcome
    );
    let stderr = String::from_utf8_lossy(&structured.get_output().stderr);
    assert!(
        stderr.contains("Merged a/r#5") && !stderr.contains("enabled"),
        "{stderr}"
    );
}

#[tokio::test]
async fn auto_merge_reports_pending_canceled_and_disabled_states() {
    for (status, expected) in [
        ("pending", "Auto-merge pending"),
        ("canceled", "Auto-merge canceled"),
        ("disabled", "Auto-merge disabled"),
    ] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        auto_outcome(
            &server,
            json!({"status":status,"strategy":"rebase","reason":"check result"}),
        )
        .await;
        let result = command(&server, &home).assert().success();
        let text = String::from_utf8_lossy(&result.get_output().stdout);
        assert!(
            text.contains(expected) && text.contains("check result"),
            "{text}"
        );
        assert!(!text.contains("enabled") && !text.contains('{'));
    }
}
