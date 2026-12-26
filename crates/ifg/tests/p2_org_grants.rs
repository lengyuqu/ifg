//! Command-level organization grant protocol and fail-closed behavior.

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PAT: &str = "ifp_org_grants_test_only";
const REQUEST: &str = "d8f708a4-129d-4d1c-b353-639f67a7ba2c";
const EXPIRES: &str = "2099-04-05T07:00:00Z";

async fn mock_capability(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/v1/org-grants/capabilities"))
        .and(|request: &wiremock::Request| !request.headers.contains_key("authorization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "protocol_version": 1 })))
        .expect(1)
        .mount(server)
        .await;
}

fn ifg(server: &MockServer, config: &TempDir) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", PAT)
        .env("IRONFORGE_CONFIG_DIR", config.path())
        .arg("--no-input");
    command
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn noninteractive_request_creates_pending_review_and_projects_json() {
    let server = MockServer::start().await;
    let config = TempDir::new().unwrap();
    mock_capability(&server).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/orgs/acme/grants/requests"))
        .and(header("authorization", format!("Bearer {PAT}")))
        .and(body_json(json!({
            "request_id": REQUEST,
            "bounds": {
                "permission": "write",
                "repository_ids": [7, 8],
                "expires_at": EXPIRES,
            },
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": REQUEST, "state": "pending", "grant_id": 23,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = ifg(&server, &config)
        .args([
            "auth",
            "grant",
            "request",
            "acme",
            "--permission",
            "write",
            "--repo-id",
            "7",
            "--repo-id",
            "8",
            "--expires-at",
            EXPIRES,
            "--request-id",
            REQUEST,
            "--jsonl",
            "--fields",
            "state,approval_url",
        ])
        .assert()
        .success();
    let output = result.get_output();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        value,
        json!({
            "state": "pending",
            "approval_url": format!("{}/settings/org-grants?org=acme&request={REQUEST}", server.uri()),
        })
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains(PAT));
    assert_eq!(config.path().read_dir().unwrap().count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_server_refuses_before_any_scoped_write() {
    let server = MockServer::start().await;
    let config = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/org-grants/capabilities"))
        .and(|request: &wiremock::Request| !request.headers.contains_key("authorization"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let result = ifg(&server, &config)
        .args([
            "api",
            "repos/acme/core/issues",
            "--org-grant",
            "acme/23/2",
            "-X",
            "POST",
            "-f",
            "title=blocked",
        ])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&result.get_output().stderr)
        .contains("does not advertise organization grant"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_uses_only_the_version_bound_credential() {
    let server = MockServer::start().await;
    let config = TempDir::new().unwrap();
    mock_capability(&server).await;
    let session = format!("ifg_org_{}", "a".repeat(64));
    Mock::given(method("POST"))
        .and(path("/api/v1/orgs/acme/grants/23/sessions"))
        .and(header("authorization", format!("Bearer {PAT}")))
        .and(header("x-ironforge-grant-exchange", "1"))
        .and(body_json(json!({ "expected_version": 2 })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "access_token": session })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/core/issues"))
        .and(header("authorization", format!("Bearer {session}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{ "number": 1 }])))
        .expect(1)
        .mount(&server)
        .await;
    let result = ifg(&server, &config)
        .args([
            "api",
            "repos/acme/core/issues",
            "--org-grant",
            "acme/23/2",
            "--jsonl",
            "--fields",
            "number",
        ])
        .assert()
        .success()
        .stdout("{\"number\":1}\n");
    assert!(!String::from_utf8_lossy(&result.get_output().stderr).contains(&session));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_input_requires_explicit_confirmation_for_revoke() {
    let server = MockServer::start().await;
    let config = TempDir::new().unwrap();
    mock_capability(&server).await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let result = ifg(&server, &config)
        .args(["auth", "grant", "revoke", "acme", "23", "--version", "2"])
        .assert()
        .code(2);
    assert!(String::from_utf8_lossy(&result.get_output().stderr).contains("pass --yes"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn org_diagnosis_keeps_credential_denial_separate_from_grant_history() {
    let server = MockServer::start().await;
    let config = TempDir::new().unwrap();
    mock_capability(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/acme/access"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&server)
        .await;
    let grants = json!([{
        "id": 23, "version": 2, "state": "revoked", "effective": []
    }]);
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/acme/grants"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&grants))
        .expect(1)
        .mount(&server)
        .await;
    let result = ifg(&server, &config)
        .args(["auth", "status", "--org", "acme", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(value["status"], "denied");
    assert_eq!(value["request_authorized"], false);
    assert_eq!(value["organization_grants"], grants);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn view_recovers_the_pending_approval_link_without_resubmitting() {
    for state in ["pending", "approved", "expired", "denied"] {
        let server = MockServer::start().await;
        let config = TempDir::new().unwrap();
        mock_capability(&server).await;
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/orgs/acme/grants/requests/{REQUEST}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"id":REQUEST,"state":state,"grant_id":23})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let result = ifg(&server, &config)
            .args([
                "auth",
                "grant",
                "view",
                "acme",
                REQUEST,
                "--request",
                "--json",
            ])
            .assert()
            .success();
        let response: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        if state == "pending" {
            assert_eq!(
                response["approval_url"],
                format!(
                    "{}/settings/org-grants?org=acme&request={REQUEST}",
                    server.uri()
                )
            );
        } else {
            assert!(response.get("approval_url").is_none());
        }
    }
}
