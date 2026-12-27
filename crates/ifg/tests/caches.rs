//! `ifg cache list/delete`: repository-admin CI cache management.

use std::time::Duration;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path, query_param},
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

#[tokio::test]
async fn exact_cache_key_filters_locally_before_limit_and_never_sends_key() {
    use sha2::{Digest, Sha256};
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let key = " ci-版本-alpha ";
    let digest = format!("{:x}", Sha256::digest(key.as_bytes()));
    let mut rows: Vec<_> = (1..=125)
        .map(|id| entry(id, &format!("{id:064x}"), 1000))
        .collect();
    rows.push(entry(126, &digest, 1024));
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/caches"))
        .respond_with(ResponseTemplate::new(200).set_body_json(rows))
        .mount(&server)
        .await;
    for (flag, value, found) in [
        ("--key", key, true),
        ("--name", key, true),
        ("--key-hash", &digest.to_uppercase(), true),
        ("-k", key.trim(), false),
        ("--key", " ci-版本", false),
    ] {
        let out = command(&server, &home)
            .args(["cache", "list", flag, value, "--limit", "1", "--json"])
            .assert()
            .success();
        let output = out.get_output();
        assert!(!String::from_utf8_lossy(&output.stderr).contains(key));
        let rows: Value = serde_json::from_slice(&output.stdout).unwrap();
        if found {
            assert_eq!(rows, json!([entry(126, &digest, 1024)]));
        } else {
            assert_eq!(rows, json!([]));
        }
    }
    for request in server.received_requests().await.unwrap() {
        assert!(request.url.query().is_none() && request.body.is_empty());
        assert!(!format!("{:?}", request.headers).contains(key));
    }
}

#[tokio::test]
async fn cache_key_validation_prevents_requests_and_bad_metadata_prevents_partial_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec!["--key", ""],
        vec!["--key-prefix", "build-"],
        vec!["--name", &"界".repeat(171)],
        vec!["--key-hash", &"z".repeat(64)],
        vec!["--key-hash", &"a".repeat(63)],
        vec!["--key-hash", &"a".repeat(64), "--key", "other"],
    ] {
        command(&server, &home)
            .args(["cache", "list"])
            .args(args)
            .assert()
            .code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    let digest = "d".repeat(64);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/caches"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([entry(1, &digest, 10), entry(2, "broken", 20)])),
        )
        .mount(&server)
        .await;
    command(&server, &home)
        .args([
            "cache",
            "list",
            "--key-hash",
            &digest,
            "--limit",
            "1",
            "--jsonl",
        ])
        .assert()
        .failure()
        .stdout("");
}

#[tokio::test]
async fn digest_combines_with_ref_size_time_and_jsonl() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let digest = "a".repeat(64);
    let unknown_digest = "c".repeat(64);
    let mut unknown = entry(2, &unknown_digest, 14);
    unknown["refs"] = Value::Null;
    let mut matched = entry(1, &digest, 13);
    matched["refs"] = json!(["refs/heads/main", "refs/heads/topic"]);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/caches"))
        .and(query_param("inventory", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "inventory_version":2, "repo_id":7,
            "entries":[unknown,matched,
                {"id":3,"refs":["refs/heads/main"],"key_hash":"b".repeat(64)}]
        })))
        .mount(&server)
        .await;
    let out = command(&server, &home)
        .args([
            "cache",
            "list",
            "--ref",
            "main",
            "--key-hash",
            &digest,
            "--min-size",
            "10",
            "--created",
            "2026-01-01",
            "--sort",
            "size_in_bytes",
            "--jsonl",
        ])
        .assert()
        .success();
    let row: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(row["ref_scope"], "shared");
    assert_eq!(row["id"], 1);
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("1 cache"));
    let skipped = command(&server, &home)
        .args([
            "cache",
            "list",
            "--ref",
            "main",
            "--key-hash",
            &unknown_digest,
            "--jsonl",
        ])
        .assert()
        .success()
        .stdout("");
    assert!(String::from_utf8_lossy(&skipped.get_output().stderr).contains("1 cache"));
}
