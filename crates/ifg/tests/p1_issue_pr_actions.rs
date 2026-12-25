use assert_cmd::Command;
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn command(server: &MockServer, home: &TempDir, args: &[&str]) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["-R", "alice/demo", "--no-input"])
        .args(args);
    cmd
}

#[tokio::test]
async fn batch_issue_body_stdin_is_read_once_and_bom_removed() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for number in 1..=2 {
        let route = format!("/api/v1/repos/alice/demo/issues/{number}");
        let issue = json!({"id":number,"repo_id":1,"number":number,"title":"issue", "body":"text", "state":"open", "author_id":1, "labels":"[]", "assignees":[], "updated_at":"2026-01-01T00:00:01Z", "created_at":"2026-01-01T00:00:00Z"});
        Mock::given(method("GET"))
            .and(path(&route))
            .respond_with(ResponseTemplate::new(200).set_body_json(issue.clone()))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path(&route))
            .and(body_json(
                json!({"body":"text", "expected_updated_at":"2026-01-01T00:00:01Z"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(issue))
            .expect(1)
            .mount(&server)
            .await;
    }
    command(
        &server,
        &home,
        &["issue", "edit", "1", "2", "--body-file", "-"],
    )
    .write_stdin("\u{feff}text")
    .assert()
    .success();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/6/reviews"))
        .and(body_json(json!({"action":"approve", "body":""})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":2})))
        .expect(1)
        .mount(&server)
        .await;
    command(
        &server,
        &home,
        &["pr", "review", "6", "--approve", "--body-file", "-"],
    )
    .write_stdin("")
    .assert()
    .success();
}

#[tokio::test]
async fn review_file_and_invalid_inputs_never_write() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let file = home.path().join("review");
    std::fs::write(&file, "\u{feff}hello").unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/reviews"))
        .and(body_json(json!({"action":"approve", "body":"hello"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":1})))
        .expect(1)
        .mount(&server)
        .await;
    command(
        &server,
        &home,
        &[
            "pr",
            "review",
            "5",
            "--approve",
            "--body-file",
            file.to_str().unwrap(),
        ],
    )
    .assert()
    .success();
    std::fs::write(&file, [0xff]).unwrap();
    command(
        &server,
        &home,
        &["pr", "review", "5", "--body-file", file.to_str().unwrap()],
    )
    .assert()
    .failure();
    command(
        &server,
        &home,
        &["issue", "edit", "1", "--body-file", file.to_str().unwrap()],
    )
    .assert()
    .failure();
    command(
        &server,
        &home,
        &["issue", "edit", "1", "--body", "x", "--body-file", "-"],
    )
    .assert()
    .failure();
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method != "GET")
            .count(),
        1
    );
}
