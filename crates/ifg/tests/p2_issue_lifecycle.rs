use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ISSUES: &str = "/api/v1/repos/alice/demo/issues";

fn ifg(server: &MockServer, home: &TempDir, args: &[&str]) -> Command {
    let mut cli = Command::cargo_bin("ifg").unwrap();
    cli.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["-R", "alice/demo", "--no-input"])
        .args(args);
    cli
}

#[tokio::test]
async fn rejects_unadvertised_type_on_create_and_edit_before_writing() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1})))
        .expect(2)
        .mount(&server)
        .await;
    for args in [
        ["issue", "create", "--title", "mixed", "--type", "bug"].as_slice(),
        ["issue", "edit", "1", "--clear-type"].as_slice(),
    ] {
        let result = ifg(&server, &home, args).assert().failure();
        let message = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(
            message.contains("server does not advertise issue types"),
            "{message}"
        );
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests
        .iter()
        .all(|request| request.method.as_str() == "GET"));
}

#[tokio::test]
async fn preserves_type_in_list_fields_and_requires_search_acknowledgement() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"supports_issue_type":true})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path(ISSUES)).and(query_param("issue_type", "bug"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data":[{"id":42,"number":1,"issue_type":"bug"}],
            "pagination":{"page":1,"per_page":30,"total":1,"total_pages":1,"has_next":false,"has_prev":false}
        })))
        .expect(1).mount(&server).await;
    let result = ifg(
        &server,
        &home,
        &[
            "--jsonl",
            "--fields",
            "id,issue_type",
            "issue",
            "list",
            "--type",
            "bug",
        ],
    )
    .assert()
    .success();
    let row: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(row, json!({"id":42,"issue_type":"bug"}));

    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("type", "issues"))
        .and(query_param("issue_type", "none"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results":[],"total":0})))
        .expect(1)
        .mount(&server)
        .await;
    let result = ifg(
        &server,
        &home,
        &["--json", "search", "issues", "--type", "none"],
    )
    .assert()
    .failure();
    assert!(result.get_output().stdout.is_empty());
    let message = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(
        message.contains("server did not confirm --type"),
        "{message}"
    );
}

#[tokio::test]
async fn delete_confirms_and_binds_mutation_to_observed_id_and_version() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let url = format!("{ISSUES}/1/lifecycle");
    let version = "2026-01-01T00:00:00Z";
    Mock::given(method("GET"))
        .and(path(&url))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":42,"number":1,"repo_id":5,"updated_at":version,"deleted_at":null
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(&url))
        .and(body_json(
            json!({"expected_issue_id":42,"expected_updated_at":version,"deleted":true}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":42,"number":1,"repo_id":5,"updated_at":version,"deleted_at":version
        })))
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home, &["issue", "delete", "1"])
        .assert()
        .failure()
        .code(2);
    let result = ifg(&server, &home, &["--json", "issue", "delete", "1", "--yes"])
        .assert()
        .success();
    let row: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(row["id"], 42);
    assert_eq!(row["deleted_at"], version);
}
