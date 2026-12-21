//! Typed CI resource methods: paths, query encoding, request bodies and
//! 204/empty-body handling against a mock HTTP server.

use ifg_client::{Client, Secret};
use serde_json::json;
use wiremock::{
    matchers::{body_json, header, method, path, query_param},
    Mock, MockServer, ResponseTemplate,
};

fn client(server: &MockServer) -> Client {
    Client::builder(server.uri())
        .token(Secret::new("ifp_test"))
        .build()
        .unwrap()
}

#[tokio::test]
async fn variables_scope_query_and_typed_roundtrip() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/variables"))
        .and(query_param("environment", "prod / blue"))
        .and(header("authorization", "Bearer ifp_test"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "name": "MODE", "value": "blue", "environment": "prod / blue",
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z"
        }])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/actions/variables/MODE"))
        .and(body_json(
            json!({"value": "blue", "environment": "prod / blue"}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "name": "MODE", "value": "blue", "environment": "prod / blue",
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/actions/variables/MODE"))
        .and(query_param("environment", "prod / blue"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let client = client(&server);
    let variables = client.variables("alice", "demo");
    let listed = variables.list(Some("prod / blue")).await.unwrap();
    assert_eq!(listed[0].value, "blue");
    assert_eq!(listed[0].environment.as_deref(), Some("prod / blue"));
    let set = variables
        .set_raw("MODE", "blue", Some("prod / blue"))
        .await
        .unwrap();
    assert_eq!(set["value"], "blue");
    assert_eq!(
        variables
            .delete_raw("MODE", Some("prod / blue"))
            .await
            .unwrap(),
        serde_json::Value::Null
    );
}

#[tokio::test]
async fn secrets_set_uses_secret_wrapper_and_decodes_metadata_only() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path(
            "/api/v1/repos/alice/demo/actions/secrets/DEPLOY_TOKEN",
        ))
        .and(body_json(json!({"value": "top-secret-value"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "name": "DEPLOY_TOKEN",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/secrets"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "name": "DEPLOY_TOKEN",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        }])))
        .expect(1)
        .mount(&server)
        .await;

    let client = client(&server);
    let secrets = client.secrets("alice", "demo");
    let secret = Secret::new("top-secret-value");
    assert!(!format!("{secret:?}").contains("top-secret-value"));
    let response = secrets.set_raw("DEPLOY_TOKEN", &secret).await.unwrap();
    assert!(!response.to_string().contains("top-secret-value"));
    let listed = secrets.list().await.unwrap();
    assert_eq!(listed[0].name, "DEPLOY_TOKEN");
}

#[tokio::test]
async fn artifacts_and_caches_use_expected_routes_and_handle_empty_deletes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/artifacts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "id": 9, "job_id": 3, "name": "report.txt", "file_path": "x",
            "size": 5, "created_at": "2026-01-01T00:00:00Z", "expires_at": null
        }])))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/artifacts/9/download"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"hello".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/artifacts/9"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/caches"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "id": 4, "key_hash": "a".repeat(64), "size": 12,
            "created_at": "2026-01-01T00:00:00Z",
            "last_accessed_at": "2026-01-01T00:00:00Z",
            "expires_at": "2026-01-08T00:00:00Z"
        }])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/actions/caches/4"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let client = client(&server);
    let ci = client.ci("alice", "demo");
    let artifacts = ci.artifacts(7).await.unwrap();
    assert_eq!(artifacts[0].name, "report.txt");
    assert_eq!(ci.artifacts_raw(7).await.unwrap()[0]["id"], 9);
    let response = ci.download_artifact(9).await.unwrap();
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"hello");
    assert_eq!(
        ci.delete_artifact_raw(9).await.unwrap(),
        serde_json::Value::Null
    );
    let caches = client.caches("alice", "demo");
    let listed = caches.list().await.unwrap();
    assert_eq!(listed[0].id, 4);
    assert_eq!(listed[0].size, 12);
    assert_eq!(caches.delete_raw(4).await.unwrap(), serde_json::Value::Null);
}
