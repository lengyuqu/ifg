use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path, query_param},
    Mock, MockServer, ResponseTemplate,
};
fn cmd(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("IRONFORGE_CONFIG_DIR", home.path())
        .args(["--no-input", "-R", "alice/demo"]);
    cmd
}
const CACHE: &str = "/api/v1/repos/alice/demo/actions/caches";
#[tokio::test]
async fn old_server_and_ref_filter_never_delete() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path(CACHE))
        .and(query_param("inventory", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(&server)
        .await;
    cmd(&server, &home)
        .args(["cache", "delete", "--all", "--yes"])
        .assert()
        .failure();
    cmd(&server, &home)
        .args(["cache", "delete", "--all", "--ref", "main", "--yes"])
        .assert()
        .code(2);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}
#[tokio::test]
async fn inventory_is_frozen_and_partial_failure_is_reported() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path(CACHE))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"inventory_version":1,"repo_id":7,"entries":[{"id":1},{"id":2},{"id":3}]}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":7})))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("{CACHE}/1")))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("{CACHE}/2")))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&server)
        .await;
    let output = cmd(&server, &home)
        .args(["--json", "cache", "delete", "--all", "--yes"])
        .assert()
        .code(4);
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["planned"], json!([1, 2, 3]));
    assert_eq!(value["deleted"], json!([1]));
    assert_eq!(value["failed"][0]["id"], 2);
    assert_eq!(value["unattempted"], json!([3]));
}
#[tokio::test]
async fn empty_inventory_is_distinct_from_network_or_permission_failure() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path(CACHE))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"inventory_version":1,"repo_id":7,"entries":[]})),
        )
        .expect(2)
        .mount(&server)
        .await;
    cmd(&server, &home)
        .args(["cache", "delete", "--all", "--yes"])
        .assert()
        .code(8);
    cmd(&server, &home)
        .args([
            "cache",
            "delete",
            "--all",
            "--yes",
            "--succeed-on-no-caches",
        ])
        .assert()
        .success();
}

#[tokio::test]
async fn preview_and_noninteractive_confirmation_never_delete() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path(CACHE))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"inventory_version":1,"repo_id":7,"entries":[{"id":9}]})),
        )
        .expect(2)
        .mount(&server)
        .await;
    let preview = cmd(&server, &home)
        .args(["--json", "cache", "delete", "--all", "--dry-run"])
        .assert()
        .success();
    let body: Value = serde_json::from_slice(&preview.get_output().stdout).unwrap();
    assert_eq!(body["planned"], json!([9]));
    cmd(&server, &home)
        .args(["cache", "delete", "--all"])
        .assert()
        .failure();
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.method == wiremock::http::Method::GET));
}
