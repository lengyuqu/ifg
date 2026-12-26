//! Organization scope and capability negotiation at the CLI boundary.

use std::time::Duration;

use assert_cmd::{assert::Assert, Command};
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn ifg(server: &MockServer, home: &TempDir, args: &[&str]) -> Assert {
    Command::cargo_bin("ifg")
        .unwrap()
        .current_dir(home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .timeout(Duration::from_secs(20))
        .args(["--no-input"])
        .args(args)
        .assert()
}

fn project(organization_id: Option<i64>) -> Value {
    json!({
        "id": 31, "owner_id": 7, "organization_id": organization_id,
        "name": "42", "state": "open", "version": 2
    })
}

async fn org_capability(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/capabilities/organization"))
        .and(query_param("organization", "acme"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "organization_projects": true, "organization_id": 17
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn an_old_server_that_accepts_extra_project_query_parameters_receives_no_write() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/capabilities/organization"))
        .respond_with(ResponseTemplate::new(404))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects"))
        .respond_with(ResponseTemplate::new(201).set_body_json(project(None)))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [project(None)]})))
        .expect(0)
        .mount(&server)
        .await;
    for args in [
        vec!["projects", "create", "42", "--org", "acme", "--json"],
        vec!["projects", "--org", "acme", "list", "--json"],
    ] {
        let result = ifg(&server, &home, &args).failure();
        assert!(String::from_utf8_lossy(&result.get_output().stderr)
            .contains("server does not advertise organization projects"));
        assert!(result.get_output().stdout.is_empty());
    }
}

#[tokio::test]
async fn organization_scope_rejects_a_personal_id_before_a_write() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    org_capability(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/31"))
        .and(query_param("organization_id", "17"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(None)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/projects/31"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let result = ifg(
        &server,
        &home,
        &[
            "projects", "edit", "id:31", "--org", "acme", "--name", "New", "--json",
        ],
    )
    .failure();
    assert!(String::from_utf8_lossy(&result.get_output().stderr)
        .contains("outside the selected organization"));
}

#[tokio::test]
async fn scoped_numeric_name_edit_keeps_the_owner_and_version_on_the_mutation() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    org_capability(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects"))
        .and(query_param("organization_id", "17"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [project(Some(17))],
            "pagination": {"page": 1, "per_page": 100, "total": 1, "total_pages": 1,
                           "has_next": false, "has_prev": false}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let mut saved = project(Some(17));
    saved["name"] = json!("Renamed");
    saved["version"] = json!(3);
    Mock::given(method("PATCH"))
        .and(path("/api/v1/projects/31"))
        .and(query_param("organization_id", "17"))
        .and(body_json(json!({"name": "Renamed", "expected_version": 2})))
        .respond_with(ResponseTemplate::new(200).set_body_json(&saved))
        .expect(1)
        .mount(&server)
        .await;

    let result = ifg(
        &server,
        &home,
        &[
            "projects", "edit", "name:42", "--org", "acme", "--name", "Renamed", "--json",
        ],
    )
    .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&result.get_output().stdout).unwrap(),
        saved
    );
}

#[tokio::test]
async fn an_older_spa_fallback_is_not_accepted_as_a_project_capability() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/capabilities/organization"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw("<!doctype html><html></html>", "text/html"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    let denied = ifg(
        &server,
        &home,
        &["projects", "create", "Roadmap", "--org", "acme"],
    );
    let denied = denied.failure();
    assert!(String::from_utf8_lossy(&denied.get_output().stderr)
        .contains("does not advertise organization projects"));
}

#[tokio::test]
async fn item_planning_sends_tri_state_values_and_preserves_structured_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/capabilities/organization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"project_planning": true})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/31"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(None)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/31/items/4"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":4,"version":5})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/projects/31/items/4/planning"))
        .and(body_json(json!({
            "expected_version": 5,
            "field_values": {"priority": "high", "details": null},
            "iteration_id": null
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":4,"version":6,"field_values":{"priority":"high"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = ifg(
        &server,
        &home,
        &[
            "projects",
            "item",
            "plan",
            "id:31",
            "4",
            "--field",
            "priority=high",
            "--clear-field",
            "details",
            "--clear-iteration",
            "--fields",
            "field_values",
            "--json",
        ],
    )
    .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&result.get_output().stdout).unwrap(),
        json!({"field_values":{"priority":"high"}})
    );
}
