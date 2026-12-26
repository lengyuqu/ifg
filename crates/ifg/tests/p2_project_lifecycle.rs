//! Project lifecycle CLI negotiation and deletion confirmation.

use std::time::Duration;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn ifg(server: &MockServer, home: &TempDir, args: &[&str]) -> assert_cmd::assert::Assert {
    Command::cargo_bin("ifg")
        .unwrap()
        .current_dir(home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .timeout(Duration::from_secs(20))
        .args(["--no-input", "--json"])
        .args(args)
        .assert()
}

fn project() -> Value {
    json!({"id":31, "owner_id":7, "name":"Plan", "state":"open", "version":2})
}

async fn capabilities(server: &MockServer, lifecycle: bool, expected: u64) {
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/capabilities/organization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "project_structure_copy": true, "project_lifecycle": lifecycle
        })))
        .expect(expected)
        .mount(server)
        .await;
}

async fn project_detail(server: &MockServer, expected: u64) {
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/31"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project()))
        .expect(expected)
        .mount(server)
        .await;
}

#[tokio::test]
async fn old_server_can_copy_structure_but_never_receives_drafts_or_lifecycle_writes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    capabilities(&server, false, 5).await;
    project_detail(&server, 2).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/copy"))
        .and(body_json(json!({
            "source_project_id":31, "source_organization_id":null,
            "name":"Copy", "description":null
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(project()))
        .expect(1)
        .mount(&server)
        .await;
    ifg(
        &server,
        &home,
        &["projects", "copy", "id:31", "--name", "Copy"],
    )
    .success();
    for args in [
        vec!["projects", "copy", "id:31", "--name", "Drafts", "--drafts"],
        vec!["projects", "delete", "id:31", "--yes"],
        vec!["projects", "list", "--templates"],
    ] {
        let fail = ifg(&server, &home, &args).failure().code(1);
        assert!(String::from_utf8_lossy(&fail.get_output().stderr)
            .contains("server does not advertise project_lifecycle"));
        assert!(fail.get_output().stdout.is_empty());
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.method.as_str() != "GET")
            .count(),
        1
    );
}

#[tokio::test]
async fn delete_needs_confirmation_and_sends_the_read_version() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    capabilities(&server, true, 2).await;
    project_detail(&server, 2).await;
    let denied = ifg(&server, &home, &["projects", "delete", "id:31"])
        .failure()
        .code(2);
    assert!(String::from_utf8_lossy(&denied.get_output().stderr).contains("pass --yes"));
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|request| request.method.as_str() == "GET"));
    let mut deleted = project();
    deleted["version"] = json!(3);
    deleted["deleted_at"] = json!("2026-12-27T00:00:00Z");
    Mock::given(method("DELETE"))
        .and(path("/api/v1/projects/31"))
        .and(query_param("expected_version", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&deleted))
        .expect(1)
        .mount(&server)
        .await;
    let response = ifg(&server, &home, &["projects", "delete", "id:31", "--yes"]).success();
    assert_eq!(
        serde_json::from_slice::<Value>(&response.get_output().stdout).unwrap(),
        deleted
    );
}
