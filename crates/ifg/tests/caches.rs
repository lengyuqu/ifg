//! `ifg cache list/delete`: repository-admin CI cache management.

use std::time::Duration;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

fn command(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .timeout(Duration::from_secs(20))
        .args(["-R", "alice/demo"]);
    cmd
}

fn entry(id: i64, hash: &str, size: i64) -> Value {
    json!({
        "id": id,
        "key_hash": hash,
        "size": size,
        "created_at": "2026-01-01T00:00:00Z",
        "last_accessed_at": "2026-01-02T00:00:00Z",
        "expires_at": "2026-01-09T00:00:00Z"
    })
}

#[tokio::test]
async fn list_displays_metadata_and_respects_limit() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let hash = "a".repeat(64);
    let items = json!([entry(4, &hash, 1234), entry(5, &hash, 99)]);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/caches"))
        .respond_with(ResponseTemplate::new(200).set_body_json(items))
        .expect(3)
        .mount(&server)
        .await;

    let all = command(&server, &home)
        .args(["cache", "list", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&all.get_output().stdout).unwrap();
    assert_eq!(value.as_array().unwrap().len(), 2);

    let limited = command(&server, &home)
        .args(["cache", "list", "--limit", "1", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&limited.get_output().stdout).unwrap();
    assert_eq!(value.as_array().unwrap().len(), 1);
    assert_eq!(value[0]["id"], 4);

    let table = command(&server, &home)
        .args(["cache", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&table.get_output().stdout).into_owned();
    assert!(stdout.contains("1234"), "{stdout}");
    assert!(stdout.contains(&hash), "{stdout}");
}

#[tokio::test]
async fn delete_confirms_then_deletes_and_keeps_admin_status_codes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/actions/caches/4"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let refused = command(&server, &home)
        .args(["--no-input", "cache", "delete", "4"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    assert!(stderr.contains("--yes"), "{stderr}");
    assert!(server.received_requests().await.unwrap().is_empty());

    let deleted = command(&server, &home)
        .args(["cache", "delete", "4", "--yes", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&deleted.get_output().stdout).unwrap();
    assert_eq!(value, json!({"deleted": true, "id": 4}));

    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/actions/caches/99"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code": "FORBIDDEN", "message": "repository admin access required"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let denied = command(&server, &home)
        .args(["cache", "delete", "99", "--yes"])
        .assert()
        .code(4);
    let stderr = String::from_utf8_lossy(&denied.get_output().stderr).into_owned();
    assert!(
        stderr.contains("FORBIDDEN") || stderr.contains("403"),
        "{stderr}"
    );

    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/actions/caches/7"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "cache entry not found"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let missing = command(&server, &home)
        .args(["cache", "delete", "7", "--yes"])
        .assert()
        .code(8);
    let stderr = String::from_utf8_lossy(&missing.get_output().stderr).into_owned();
    assert!(stderr.contains("predate"), "{stderr}");
}

#[tokio::test]
async fn list_404_hints_at_older_servers_and_idempotency_key_is_refused() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/caches"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "repository not found"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = command(&server, &home)
        .args(["cache", "list"])
        .assert()
        .code(8);
    let stderr = String::from_utf8_lossy(&result.get_output().stderr).into_owned();
    assert!(stderr.contains("predate"), "{stderr}");

    let refused = command(&server, &home)
        .args(["--idempotency-key", "k-1", "cache", "delete", "4", "--yes"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    assert!(
        stderr.contains("does not accept an idempotency key"),
        "{stderr}"
    );
}
