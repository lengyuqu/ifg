//! Typed and raw access to the credential metadata and organization access
//! endpoints added for P2 group C.

use std::time::Duration;

use ifg_client::{Client, Secret};
use serde_json::{json, Value};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer, token: &str) -> Client {
    Client::builder(server.uri())
        .token(Secret::new(token))
        .timeout(Duration::from_secs(5))
        .max_retries(0)
        .build()
        .unwrap()
}

#[tokio::test]
async fn credential_metadata_is_parsed_for_a_restricted_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me/credential"))
        .and(header("authorization", "Bearer ifp_scoped"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "kind": "personal_access_token",
            "state": "active",
            "user_id": 7,
            "username": "alice",
            "token": {
                "id": 3,
                "name": "agent",
                "scopes": ["repo:read"],
                "repos": ["alice/demo"],
                "refs": null,
                "expires_at": null,
                "created_at": "2026-12-01T00:00:00Z",
                "last_used_at": null
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    let info = client(&server, "ifp_scoped")
        .users()
        .credential()
        .await
        .unwrap();
    assert_eq!(info.kind, "personal_access_token");
    assert_eq!(info.state, "active");
    assert_eq!(info.username, "alice");
    let token = info.token.unwrap();
    assert_eq!(token.scopes, vec!["repo:read".to_string()]);
    assert_eq!(token.repos, Some(vec!["alice/demo".to_string()]));
    assert!(token.expires_at.is_none());
}

#[tokio::test]
async fn org_access_typed_and_raw_twins_use_the_same_route() {
    let server = MockServer::start().await;
    let body = json!({
        "organization": {"name": "acme", "visibility": "public"},
        "request": {
            "authorized": true,
            "required_scope": "repo:read",
            "credential": "personal_access_token",
            "scopes": ["repo", "user"],
            "repo_restricted": false,
            "repos": null
        },
        "membership": {"is_member": false, "role": null},
        "access": {"can_read_org": true, "can_admin_org": false},
        "repositories": [{
            "name": "demo",
            "full_name": "acme/demo",
            "visibility": "public",
            "archived": false,
            "can_read": true,
            "can_write": false,
            "can_admin": false
        }]
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/acme/access"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()))
        .expect(2)
        .mount(&server)
        .await;
    let client = client(&server, "ifp_test");
    let typed = client.orgs().access("acme").await.unwrap();
    assert_eq!(typed.organization.name, "acme");
    assert!(!typed.membership.is_member);
    assert_eq!(typed.repositories[0].full_name, "acme/demo");
    let raw: Value = client.orgs().access_raw("acme").await.unwrap();
    assert_eq!(raw["request"]["required_scope"], "repo:read");
}

#[tokio::test]
async fn old_servers_surface_not_found_for_both_routes() {
    let server = MockServer::start().await;
    let client = client(&server, "ifp_test");
    let error = client.users().credential().await.unwrap_err();
    assert!(error.is_not_found());
    let error = client.orgs().access("acme").await.unwrap_err();
    assert!(error.is_not_found());
}
