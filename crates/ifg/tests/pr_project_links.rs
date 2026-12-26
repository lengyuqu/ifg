//! Stable project links for pull requests.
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
async fn pr_create_checks_capability_and_sends_stable_id() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, true)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(ResponseTemplate::new(201).set_body_json(
            json!({"id":207,"number":7,"title":"test","head_branch":"x","base_branch":"main"}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/5/items"))
        .and(body_json(
            json!({"repo":"alice/demo","type":"pr","number":7,"expected_object_id":207}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":9})))
        .expect(1)
        .mount(&server)
        .await;
    run(
        &server,
        &home,
        &[
            "pr",
            "create",
            "-R",
            "alice/demo",
            "--head",
            "x",
            "--base",
            "main",
            "-t",
            "test",
            "--project",
            "id:5",
            "--json",
        ],
    )
    .success();
}
#[tokio::test]
async fn pr_link_retry_refuses_a_changed_stable_id() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":208,"number":7})))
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
            "pr",
            "edit",
            "7",
            "-R",
            "alice/demo",
            "--add-project",
            "id:5",
            "--expected-object-id",
            "207",
        ],
    )
    .code(1);
    assert!(String::from_utf8_lossy(&result.get_output().stderr).contains("expected stable ID"));
}
#[tokio::test]
async fn pr_metadata_and_project_change_preflight_and_report_pending_on_failure() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/7"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id":207,"number":7,"title":"old"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, true)))
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/projects/5/items")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[],"pagination":{"page":1,"per_page":100,"total":0,"total_pages":0,"has_next":false,"has_prev":false}}))).mount(&server).await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/pulls/7"))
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
            "pr",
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
        error.contains("project changes not attempted")
            && error.contains("--expected-object-id 207")
            && error.contains("--add-project id:5"),
        "{error}"
    );
}
#[tokio::test]
async fn pr_mixed_metadata_and_project_change_apply_after_preflight() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/7"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id":207,"number":7,"title":"old"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, true)))
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/projects/5/items")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[],"pagination":{"page":1,"per_page":100,"total":0,"total_pages":0,"has_next":false,"has_prev":false}}))).mount(&server).await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/pulls/7"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id":207,"number":7,"title":"new"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/5/items"))
        .and(body_json(
            json!({"repo":"alice/demo","type":"pr","number":7,"expected_object_id":207}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":9})))
        .expect(1)
        .mount(&server)
        .await;
    run(
        &server,
        &home,
        &[
            "pr",
            "edit",
            "7",
            "-R",
            "alice/demo",
            "--title",
            "new",
            "--add-project",
            "id:5",
            "--json",
        ],
    )
    .success();
}
#[tokio::test]
async fn pr_create_refuses_old_server_before_any_write() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, false)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &[
            "pr",
            "create",
            "-R",
            "alice/demo",
            "--head",
            "x",
            "--base",
            "main",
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
async fn failed_pr_followup_reports_completed_project_and_recovery() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5, true)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(ResponseTemplate::new(201).set_body_json(
            json!({"id":207,"number":7,"title":"test","head_branch":"x","base_branch":"main"}),
        ))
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
        .and(path("/api/v1/repos/alice/demo/pulls/7/reviewers"))
        .respond_with(
            ResponseTemplate::new(409)
                .set_body_json(json!({"error":{"code":"CONFLICT","message":"failed"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &[
            "pr",
            "create",
            "-R",
            "alice/demo",
            "--head",
            "x",
            "--base",
            "main",
            "-t",
            "test",
            "--project",
            "id:5",
            "--reviewer",
            "bob",
        ],
    )
    .code(1);
    let text = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(
        text.contains("project IDs [5]")
            && text.contains("stable ID 207")
            && text.contains("reviewers add"),
        "{text}"
    );
}
