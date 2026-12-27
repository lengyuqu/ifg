use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REPO: &str = "/api/v1/repos/alice/demo";
const LIST: &str = "/api/v1/repos/alice/demo/issues/1/artifacts";
const ITEM: &str = "/api/v1/repos/alice/demo/issues/1/artifacts/7";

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

async fn capability(server: &MockServer, body: Value, calls: u64) {
    Mock::given(method("GET"))
        .and(path(REPO))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .expect(calls)
        .mount(server)
        .await;
}

#[tokio::test]
async fn invalid_sources_fail_before_contacting_the_server() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let invalid = home.path().join("binary");
    std::fs::write(&invalid, [255]).unwrap();
    let large = home.path().join("large");
    std::fs::write(&large, vec![b'x'; 32 * 1024 + 1]).unwrap();
    for input in [
        vec!["--url", "https://example.org", "--body", "text"],
        vec!["--url", "ftp://example.org"],
        vec!["--url", "http://user@example.org"],
        vec!["--body", "bad\u{1b}text"],
        vec!["--body-file", invalid.to_str().unwrap()],
        vec!["--body-file", large.to_str().unwrap()],
        vec![],
    ] {
        let mut args = vec!["create", "1", "--title", "plan"];
        args.extend(input);
        cli(&server, &home, &args).assert().failure().code(2);
    }
    cli(&server, &home, &["edit", "1", "7", "--title", "new"])
        .assert()
        .failure()
        .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn older_server_is_rejected_without_artifact_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    capability(&server, json!({"id": 4}), 4).await;
    for args in [
        vec!["create", "1", "--title", "Plan", "--body", "content"],
        vec!["list", "1"],
        vec!["view", "1", "7"],
        vec![
            "edit",
            "1",
            "7",
            "--expected-version",
            "1",
            "--title",
            "new",
        ],
    ] {
        let result = cli(&server, &home, &args).assert().failure();
        let stderr = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(
            stderr.contains("does not advertise issue artifacts"),
            "{stderr}"
        );
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests.iter().all(|request| request.url.path() == REPO));
}

#[tokio::test]
async fn artifact_commands_keep_versions_keys_and_output_modes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    capability(&server, json!({"supports_issue_artifacts": true}), 4).await;
    let first = json!({"id":7,"version":1,"kind":"markdown","title":"Plan","body":"# One\nNext\n"});
    Mock::given(method("POST"))
        .and(path(LIST))
        .and(header("idempotency-key", "create-7"))
        .and(body_json(
            json!({"kind":"markdown","title":"Plan","body":"# One\nNext\n"}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(&first))
        .expect(1)
        .mount(&server)
        .await;
    let result = cli(
        &server,
        &home,
        &[
            "create",
            "1",
            "--name",
            "Plan",
            "--format",
            "markdown",
            "-F",
            "-",
            "--json",
            "--idempotency-key",
            "create-7",
        ],
    )
    .write_stdin("# One\r\nNext\r\n")
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(value, first);

    let second = json!({"id":7,"version":2,"kind":"markdown","title":"Plan 2","body":"# Two"});
    let source = home.path().join("two.md");
    std::fs::write(&source, "# Two").unwrap();
    Mock::given(method("PATCH"))
        .and(path(ITEM))
        .and(header("idempotency-key", "edit-7"))
        .and(body_json(
            json!({"expected_version":1,"title":"Plan 2","body":"# Two"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(&second))
        .expect(1)
        .mount(&server)
        .await;
    cli(
        &server,
        &home,
        &[
            "edit",
            "1",
            "7",
            "--expected-version",
            "1",
            "--title",
            "Plan 2",
            "-F",
            source.to_str().unwrap(),
            "--template",
            "{{.version}}",
            "--idempotency-key",
            "edit-7",
        ],
    )
    .assert()
    .success()
    .stdout("2\n");

    Mock::given(method("GET"))
        .and(path(ITEM))
        .and(query_param("version", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&first))
        .expect(1)
        .mount(&server)
        .await;
    cli(
        &server,
        &home,
        &[
            "view",
            "1",
            "7",
            "--version",
            "1",
            "--jsonl",
            "--fields",
            "version",
        ],
    )
    .assert()
    .success()
    .stdout("{\"version\":1}\n");

    Mock::given(method("GET"))
        .and(path(LIST))
        .and(query_param("page", "1"))
        .and(query_param("per_page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id":7,"version":2,"kind":"markdown","title":"Plan 2"}],
            "pagination": {"page":1,"per_page":1,"total":2,"total_pages":2,"has_next":true,"has_prev":false}
        })))
        .expect(1)
        .mount(&server)
        .await;
    cli(
        &server,
        &home,
        &["list", "1", "-L", "1", "--jsonl", "--fields", "id,title"],
    )
    .assert()
    .success()
    .stdout("{\"id\":7,\"title\":\"Plan 2\"}\n");
}
