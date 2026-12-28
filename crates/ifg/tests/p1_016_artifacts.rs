//! Command integration tests for capability negotiation and local export safety.
use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REPO: &str = "/api/v1/repos/alice/demo";
const ITEM: &str = "/api/v1/repos/alice/demo/issues/1/artifacts/7";
const LINK: &str = "/api/v1/repos/alice/demo/issues/1/artifacts/9";

fn cli(server: &MockServer, home: &TempDir, args: &[&str]) -> Command {
    let mut cli = Command::cargo_bin("ifg").unwrap();
    cli.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["-R", "alice/demo", "--no-input", "issue", "artifact"])
        .args(args);
    cli
}

async fn advertise(server: &MockServer, lifecycle: bool, count: u64) {
    Mock::given(method("GET"))
        .and(path(REPO))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "supports_issue_artifacts": true,
            "supports_issue_artifact_lifecycle": lifecycle,
        })))
        .expect(count)
        .mount(server)
        .await;
}

#[tokio::test]
async fn old_server_download_works_and_lifecycle_operations_fail_closed() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    advertise(&server, false, 7).await;
    Mock::given(method("GET"))
        .and(path(ITEM))
        .and(query_param("version", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 7, "version": 2, "kind": "text", "title": "Runbook", "body": "raw\n",
        })))
        .expect(1)
        .mount(&server)
        .await;
    cli(
        &server,
        &home,
        &["download", "1", "7", "--version", "2", "--output", "-"],
    )
    .assert()
    .success()
    .stdout("raw\n");
    for args in [
        vec!["history", "1", "7"],
        vec!["list", "1", "--deleted"],
        vec!["list", "1", "--type", "link"],
        vec!["delete", "1", "7", "--expected-version", "2", "--yes"],
        vec!["restore", "1", "7", "--expected-version", "2", "--yes"],
        vec![
            "edit",
            "1",
            "7",
            "--expected-version",
            "2",
            "--restore-version",
            "1",
            "--yes",
        ],
    ] {
        let result = cli(&server, &home, &args).assert().failure().code(1);
        assert!(String::from_utf8_lossy(&result.get_output().stderr)
            .contains("does not advertise issue artifact lifecycle"));
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 8);
}

#[tokio::test]
async fn lifecycle_confirmation_and_keys_are_enforced() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec!["delete", "1", "7", "--expected-version", "2"],
        vec!["restore", "1", "7", "--expected-version", "2"],
        vec![
            "edit",
            "1",
            "7",
            "--expected-version",
            "2",
            "--restore-version",
            "1",
        ],
        vec![
            "edit",
            "1",
            "7",
            "--expected-version",
            "2",
            "--restore-version",
            "1",
            "--title",
            "Ambiguous",
        ],
        vec!["download", "1", "7", "7"],
        vec!["download", "1", "7", "9", "--version", "1"],
        vec!["download", "1", "7", "--output", "-", "--json"],
    ] {
        cli(&server, &home, &args).assert().failure().code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    advertise(&server, true, 3).await;
    for (name, verb, endpoint, request, response) in [
        (
            "edit",
            "POST",
            format!("{ITEM}/restore-version"),
            json!({"expected_version":2, "source_version":1}),
            json!({"id":7,"version":3,"deleted":false,"operation":"restore_version","restored_from_version":1}),
        ),
        (
            "delete",
            "DELETE",
            ITEM.into(),
            json!({"expected_version":2}),
            json!({"id":7,"version":3,"deleted":true,"operation":"delete"}),
        ),
        (
            "restore",
            "POST",
            format!("{ITEM}/restore"),
            json!({"expected_version":2}),
            json!({"id":7,"version":3,"deleted":false,"operation":"restore"}),
        ),
    ] {
        Mock::given(method(verb))
            .and(path(&endpoint))
            .and(header("idempotency-key", name))
            .and(body_json(request))
            .respond_with(ResponseTemplate::new(200).set_body_json(&response))
            .expect(1)
            .mount(&server)
            .await;
        let mut args = vec![
            name,
            "1",
            "7",
            "--expected-version",
            "2",
            "--yes",
            "--idempotency-key",
            name,
            "--json",
        ];
        if name == "edit" {
            args.extend(["--restore-version", "1"]);
        }
        let result = cli(&server, &home, &args).assert().success();
        assert_eq!(
            serde_json::from_slice::<Value>(&result.get_output().stdout).unwrap(),
            response
        );
    }
}

#[tokio::test]
async fn exports_validate_content_and_preserve_files_on_partial_failure() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    advertise(&server, false, if cfg!(unix) { 2 } else { 1 }).await;
    Mock::given(method("GET"))
        .and(path(ITEM))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":7,"version":2,"kind":"text","title":"../../DOC","body":"raw\n",
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path(LINK))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":9,"version":1,"kind":"link","title":"URL","url":"https://example.invalid\r\nURL=file:///outside",
        }))).expect(1).mount(&server).await;
    let output = home.path().join("output");
    let result = cli(
        &server,
        &home,
        &[
            "download",
            "1",
            "9",
            "7",
            "--dir",
            output.to_str().unwrap(),
            "--json",
        ],
    )
    .assert()
    .failure()
    .code(1);
    let rows: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["id"], 7);
    let saved = output.join("7-DOC.txt");
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "raw\n");
    assert_eq!(std::fs::read_dir(&output).unwrap().count(), 1);
    #[cfg(unix)]
    {
        let symlink = output.join("output-link");
        std::os::unix::fs::symlink(&saved, &symlink).unwrap();
        cli(
            &server,
            &home,
            &[
                "download",
                "1",
                "7",
                "--output",
                symlink.to_str().unwrap(),
                "--clobber",
            ],
        )
        .assert()
        .failure()
        .code(1);
        assert!(symlink.is_symlink());
        assert_eq!(std::fs::read_to_string(saved).unwrap(), "raw\n");
    }
}

#[test]
fn schema_reports_artifact_effects_and_idempotency() {
    let result = Command::cargo_bin("ifg")
        .unwrap()
        .args(["schema", "issue", "artifact"])
        .assert()
        .success();
    let schema: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    let commands = schema["commands"][0]["subcommands"].as_array().unwrap();
    for (verb, effect, key) in [
        ("download", "write", false),
        ("history", "read", false),
        ("edit", "write", true),
        ("delete", "destructive", true),
        ("restore", "write", true),
    ] {
        let leaf = commands
            .iter()
            .find(|node| node["path"][2] == verb)
            .unwrap();
        assert_eq!(leaf["effect"], effect, "{verb}");
        assert_eq!(leaf["accepts_idempotency_key"], key, "{verb}");
    }
}
