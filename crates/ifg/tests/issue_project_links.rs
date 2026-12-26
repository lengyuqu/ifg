//! Stable identity and partial failure behavior for issue/project links.
use assert_cmd::Command;
use serde_json::{json, Value};
use std::time::Duration;
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn project(id: i64, supported: bool) -> Value {
    json!({"id":id,"owner_id":1,"name":format!("P{id}"),"state":"open","version":1,"item_count":0,"status_counts":{"todo":0,"in_progress":0,"done":0},"supports_stable_item_write":supported})
}
fn run(server: &MockServer, home: &TempDir, args: &[&str]) -> assert_cmd::assert::Assert {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .env_remove("IFG_NO_INPUT")
        .timeout(Duration::from_secs(30))
        .args(args)
        .assert()
}
#[tokio::test]
async fn create_preflights_all_projects_and_reports_pending_steps() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for id in [5, 6] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/projects/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(project(id, true)))
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(json!({"id":107,"number":7,"title":"test"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    for (id, status) in [(5, 201), (6, 409)] {
        Mock::given(method("POST"))
            .and(path(format!("/api/v1/projects/{id}/items")))
            .and(body_json(
                json!({"repo":"alice/demo","type":"issue","number":7,"expected_object_id":107}),
            ))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({"id":9})))
            .expect(1)
            .mount(&server)
            .await;
    }
    let result = run(
        &server,
        &home,
        &[
            "issue",
            "create",
            "-R",
            "alice/demo",
            "-t",
            "test",
            "--project",
            "id:5",
            "--project",
            "id:6",
        ],
    )
    .code(1);
    let text = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(
        text.contains("stable issue ID 107")
            && text.contains("completed project IDs: 5")
            && text.contains("--expected-object-id 107")
            && text.contains("--add-project id:6"),
        "{text}"
    );
}
#[tokio::test]
async fn old_server_never_creates_issue_when_project_link_was_requested() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, false)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &[
            "issue",
            "create",
            "-R",
            "alice/demo",
            "-t",
            "test",
            "--project",
            "id:5",
        ],
    )
    .code(1);
    assert!(String::from_utf8_lossy(&result.get_output().stderr).contains("upgrade IronForge"));
}
#[tokio::test]
async fn retry_refuses_changed_issue_identity_before_project_writes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":108,"number":7})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/5/items"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &[
            "issue",
            "edit",
            "7",
            "-R",
            "alice/demo",
            "--add-project",
            "id:5",
            "--expected-object-id",
            "107",
        ],
    )
    .code(1);
    assert!(String::from_utf8_lossy(&result.get_output().stderr).contains("expected stable ID"));
}
#[tokio::test]
async fn issue_edit_links_without_changing_metadata_and_keeps_json_shape() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let issue = json!({"id":107,"number":7,"title":"test","state":"open"});
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue.clone()))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/issues/7"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, true)))
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/projects/5/items")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[],"pagination":{"page":1,"per_page":100,"total":0,"total_pages":0,"has_next":false,"has_prev":false}}))).mount(&server).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/5/items"))
        .and(body_json(
            json!({"repo":"alice/demo","type":"issue","number":7,"expected_object_id":107}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":9})))
        .expect(1)
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &[
            "issue",
            "edit",
            "7",
            "-R",
            "alice/demo",
            "--add-project",
            "id:5",
            "--json",
        ],
    )
    .success();
    let actual: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(actual, issue);
}
#[tokio::test]
async fn issue_metadata_failure_reports_unattempted_project_changes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET")).and(path("/api/v1/repos/alice/demo/issues/7")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":107,"number":7,"title":"old","state":"open","updated_at":"2026-01-01T00:00:00Z"}))).mount(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, true)))
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/projects/5/items")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[],"pagination":{"page":1,"per_page":100,"total":0,"total_pages":0,"has_next":false,"has_prev":false}}))).mount(&server).await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/issues/7"))
        .respond_with(
            ResponseTemplate::new(409)
                .set_body_json(json!({"error":{"code":"VERSION_CONFLICT","message":"changed"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/5/items"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &[
            "issue",
            "edit",
            "7",
            "-R",
            "alice/demo",
            "--title",
            "new",
            "--add-project",
            "id:5",
        ],
    )
    .code(1);
    let error = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(
        error.contains("project changes were not attempted")
            && error.contains("--expected-object-id 107")
            && error.contains("--add-project id:5"),
        "{error}"
    );
}
#[tokio::test]
async fn batch_links_report_successes_and_retry_only_failed_object() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (number, id) in [(7, 107), (8, 108)] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/repos/alice/demo/issues/{number}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"id":id,"number":number,"title":"test","state":"open"})),
            )
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, true)))
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/projects/5/items")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[],"pagination":{"page":1,"per_page":100,"total":0,"total_pages":0,"has_next":false,"has_prev":false}}))).mount(&server).await;
    for (number, id, status) in [(7, 107, 201), (8, 108, 409)] {
        Mock::given(method("POST"))
            .and(path("/api/v1/projects/5/items"))
            .and(body_json(
                json!({"repo":"alice/demo","type":"issue","number":number,"expected_object_id":id}),
            ))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({"id":9})))
            .expect(1)
            .mount(&server)
            .await;
    }
    let result = run(
        &server,
        &home,
        &[
            "issue",
            "edit",
            "7",
            "8",
            "-R",
            "alice/demo",
            "--add-project",
            "id:5",
            "--json",
        ],
    )
    .code(1);
    let out: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(out[0]["ok"], true);
    assert_eq!(out[1]["ok"], false);
    let message = out[1]["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("stable issue ID 108")
            && message.contains("--expected-object-id 108")
            && message.contains("--add-project id:5"),
        "{message}"
    );
}
#[tokio::test]
async fn duplicate_project_selectors_fail_before_issue_creation() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, true)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &[
            "issue",
            "create",
            "-R",
            "alice/demo",
            "-t",
            "test",
            "--project",
            "id:5",
            "--project",
            "5",
        ],
    )
    .code(2);
    assert!(
        String::from_utf8_lossy(&result.get_output().stderr).contains("selected more than once")
    );
}
#[tokio::test]
async fn attachment_failure_reports_completed_link_and_stable_id() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let file = home.path().join("note.txt");
    std::fs::write(&file, "test").unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, true)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(json!({"id":107,"number":7,"title":"test"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/5/items"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":9})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/7/assets"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_json(json!({"error":{"code":"INTERNAL","message":"failed"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &[
            "issue",
            "create",
            "-R",
            "alice/demo",
            "-t",
            "test",
            "--project",
            "id:5",
            "--attach",
            file.to_str().unwrap(),
        ],
    )
    .code(1);
    let out = String::from_utf8_lossy(&result.get_output().stdout);
    assert!(
        out.contains("Linked project IDs [5]")
            && out.contains("stable issue ID 107")
            && out.contains("Recover:"),
        "{out}"
    );
}
#[tokio::test]
async fn project_link_writes_refuse_idempotency_keys_before_any_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec![
            "--idempotency-key",
            "key-1",
            "-R",
            "alice/demo",
            "issue",
            "create",
            "-t",
            "test",
            "--project",
            "id:5",
        ],
        vec![
            "--idempotency-key",
            "key-1",
            "-R",
            "alice/demo",
            "issue",
            "edit",
            "7",
            "--add-project",
            "id:5",
        ],
        vec![
            "--idempotency-key",
            "key-1",
            "-R",
            "alice/demo",
            "pr",
            "create",
            "--head",
            "x",
            "--base",
            "main",
            "-t",
            "test",
            "--project",
            "id:5",
        ],
        vec![
            "--idempotency-key",
            "key-1",
            "-R",
            "alice/demo",
            "pr",
            "edit",
            "7",
            "--remove-project",
            "id:5",
        ],
    ] {
        let result = run(&server, &home, &args).code(2);
        assert!(String::from_utf8_lossy(&result.get_output().stderr)
            .contains("omit the idempotency key"));
    }
    assert!(server
        .received_requests()
        .await
        .unwrap_or_default()
        .is_empty());
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env("IRONFORGE_IDEMPOTENCY_KEY", "key-env")
        .args([
            "-R",
            "alice/demo",
            "issue",
            "create",
            "-t",
            "test",
            "--project",
            "id:5",
        ])
        .assert()
        .code(2);
    assert!(server
        .received_requests()
        .await
        .unwrap_or_default()
        .is_empty());
}
#[tokio::test]
async fn preflight_conflicts_and_missing_links_keep_exit_codes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let mut closed = project(5, true);
    closed["state"] = json!("closed");
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(closed))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &[
            "issue",
            "create",
            "-R",
            "alice/demo",
            "-t",
            "test",
            "--project",
            "id:5",
        ],
    )
    .code(1);
    assert!(String::from_utf8_lossy(&result.get_output().stderr).contains("closed"));
    let other = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, true)))
        .mount(&other)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":107,"number":7})))
        .mount(&other)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/projects/5/items")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[],"pagination":{"page":1,"per_page":100,"total":0,"total_pages":0,"has_next":false,"has_prev":false}}))).mount(&other).await;
    run(
        &other,
        &home,
        &[
            "issue",
            "edit",
            "7",
            "-R",
            "alice/demo",
            "--remove-project",
            "id:5",
        ],
    )
    .code(8);
    let existing = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, true)))
        .mount(&existing)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":107,"number":7})))
        .mount(&existing)
        .await;
    let item = json!({"id":9,"project_id":5,"source_repo_id":11,"repo_owner":"alice","repo_name":"demo","object_type":"issue","object_id":107,"number":7,"title":"test","object_state":"open","status":"todo","version":1,"created_by":1});
    Mock::given(method("GET")).and(path("/api/v1/projects/5/items")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[item],"pagination":{"page":1,"per_page":100,"total":1,"total_pages":1,"has_next":false,"has_prev":false}}))).mount(&existing).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/5/items"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&existing)
        .await;
    run(
        &existing,
        &home,
        &[
            "issue",
            "edit",
            "7",
            "-R",
            "alice/demo",
            "--add-project",
            "id:5",
        ],
    )
    .code(1);
}
