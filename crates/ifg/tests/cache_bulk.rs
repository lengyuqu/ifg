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
        .expect(2)
        .mount(&server)
        .await;
    cmd(&server, &home)
        .args(["cache", "delete", "--all", "--yes"])
        .assert()
        .failure();
    cmd(&server, &home)
        .args(["cache", "delete", "--all", "--ref", "main", "--yes"])
        .assert()
        .failure();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests
        .iter()
        .all(|r| r.method == wiremock::http::Method::GET));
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

#[tokio::test]
async fn ref_deletion_selects_only_exclusive_and_reports_unknown_and_shared() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path(CACHE))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"inventory_version":2,"repo_id":7,"entries":[
                {"id":1,"refs":["refs/heads/main"]},
                {"id":2,"refs":["refs/heads/main","refs/tags/main"]},
                {"id":3,"refs":null},
                {"id":4,"refs":["refs/tags/main"]}
            ]}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":7})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("{CACHE}/1/ref-exclusive")))
        .and(query_param("ref", "refs/heads/main"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let output = cmd(&server, &home)
        .args([
            "--json", "cache", "delete", "--all", "--ref", "main", "--yes",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["deleted"], json!([1]));
    assert_eq!(value["shared"], json!([2]));
    assert_eq!(value["unknown"], json!([3]));
}

#[tokio::test]
async fn changed_ownership_never_falls_back_to_unconditional_delete() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET")).and(path(CACHE)).respond_with(ResponseTemplate::new(200).set_body_json(json!({"inventory_version":2,"repo_id":7,"entries":[{"id":1,"refs":["refs/heads/main"]}]}))).mount(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":7})))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("{CACHE}/1/ref-exclusive")))
        .respond_with(ResponseTemplate::new(409))
        .expect(1)
        .mount(&server)
        .await;
    let result = cmd(&server, &home)
        .args(["--json", "cache", "delete", "--ref", "main", "--yes"])
        .assert()
        .failure();
    let output: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(output["failed"][0]["id"], 1);
    assert!(!server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .any(
            |r| r.method == wiremock::http::Method::DELETE && r.url.path() == format!("{CACHE}/1")
        ));
}

#[tokio::test]
async fn list_ref_includes_shared_and_filters_before_limit() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let inventory = json!({"inventory_version":2,"repo_id":7,"entries":[
        {"id":1,"refs":null},
        {"id":2,"refs":["refs/tags/main"]},
        {"id":3,"refs":["refs/heads/main"],"created_at":"2026-12-24T12:00:00Z"},
        {"id":4,"refs":["refs/heads/main","refs/heads/topic"],"created_at":"2026-12-25T12:00:00Z","future":true}
    ]});
    Mock::given(method("GET"))
        .and(path(CACHE))
        .and(query_param("inventory", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(inventory))
        .expect(4)
        .mount(&server)
        .await;
    let run = |args: &[&str]| {
        let out = cmd(&server, &home)
            .args(["--json", "cache", "list"])
            .args(args)
            .assert()
            .success();
        assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("1 cache"));
        serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap()
    };
    let main = run(&["--ref", "main"]);
    assert_eq!(main.as_array().unwrap().len(), 2);
    assert_eq!(main[0]["ref_scope"], "exclusive");
    assert_eq!(main[1]["ref_scope"], "shared");
    assert_eq!(main[1]["future"], true);
    let day = run(&[
        "--branch",
        "refs/heads/main",
        "--created",
        "2026-12-25",
        "--limit",
        "1",
    ]);
    assert_eq!(day, json!([main[1]]));
    assert_eq!(run(&["--ref", "refs/tags/main"])[0]["id"], 2);
    assert_eq!(run(&["--ref", "absent"]), json!([]));
}

#[tokio::test]
async fn list_ref_fails_closed_on_legacy_or_malformed_inventories() {
    for response in [
        json!([]),
        json!({"inventory_version":1,"repo_id":7,"entries":[]}),
        json!({"inventory_version":2,"repo_id":7,"entries":[{"id":1,"refs":["refs/heads/main"]},{"id":1,"refs":null}]}),
        json!({"inventory_version":2,"repo_id":7,"entries":[{"id":1,"refs":[]}]}),
        json!({"inventory_version":2,"repo_id":7,"entries":[{"id":1}]}),
    ] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        Mock::given(method("GET"))
            .and(path(CACHE))
            .and(query_param("inventory", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .expect(1)
            .mount(&server)
            .await;
        let r = cmd(&server, &home)
            .args(["--jsonl", "cache", "list", "--ref", "main"])
            .assert()
            .code(1);
        assert!(r.get_output().stdout.is_empty());
    }
}
