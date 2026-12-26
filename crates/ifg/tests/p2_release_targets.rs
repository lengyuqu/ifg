use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REPO: &str = "/api/v1/repos/alice/demo";
const RELEASE: &str = "/api/v1/repos/alice/demo/releases/tags/v1";
const TARGET: &str = "/api/v1/repos/alice/demo/releases/9/target";
const CLEANUP: &str = "/api/v1/repos/alice/demo/releases/9/cleanup-tag";
const PREVIOUS: &str = "1111111111111111111111111111111111111111";
const COMMIT: &str = "2222222222222222222222222222222222222222";
const ANNOTATION: &str = "3333333333333333333333333333333333333333";

fn command(server: &MockServer, home: &TempDir) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_mock")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["--no-input", "--no-color", "-R", "alice/demo", "release"]);
    command
}

fn release() -> Value {
    json!({
        "id":9, "repo_id":7, "tag_name":"v1", "title":"before", "is_draft":true,
        "target_commitish":PREVIOUS, "is_prerelease":false, "is_latest":false, "author_id":1
    })
}

fn snapshot(tag: Value) -> Value {
    json!({
        "repo_id":7, "release_id":9, "tag_name":"v1", "is_draft":true,
        "target_commitish":PREVIOUS, "tag":tag
    })
}

async fn mount_read(server: &MockServer, endpoint: &str, value: Value) {
    Mock::given(method("GET"))
        .and(path(endpoint))
        .respond_with(ResponseTemplate::new(200).set_body_json(value))
        .mount(server)
        .await;
}

#[tokio::test]
async fn legacy_server_refuses_special_options_before_any_write() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_read(&server, REPO, json!({"id":7})).await;
    for args in [
        &["edit", "v1", "--target", "main", "--title", "changed"][..],
        &["delete", "v1", "--cleanup-tag", "--yes"][..],
    ] {
        let output = command(&server, &home).args(args).assert().code(1);
        assert!(String::from_utf8_lossy(&output.get_output().stderr).contains("upgrade IronForge"));
    }
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|request| request.method.as_str() == "GET"));
}

#[tokio::test]
async fn target_patch_binds_resolved_commit_and_metadata_together() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_read(
        &server,
        REPO,
        json!({"id":7, "supports_release_ref_changes":true,"supports_release_latest":true}),
    )
    .await;
    mount_read(&server, RELEASE, release()).await;
    let expected = snapshot(Value::Null);
    Mock::given(method("GET"))
        .and(path(TARGET))
        .and(query_param("target", "refs/heads/release/next"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "expected":expected, "commit_sha":COMMIT
        })))
        .expect(1)
        .mount(&server)
        .await;
    let mut updated = release();
    updated["target_commitish"] = json!(COMMIT);
    updated["title"] = json!("new");
    updated["is_draft"] = json!(false);
    updated["is_latest"] = json!(true);
    Mock::given(method("PATCH"))
        .and(path(TARGET))
        .and(body_json(json!({
            "target":"refs/heads/release/next", "expected_commit_sha":COMMIT, "expected":expected,
            "title":"new", "is_draft":false, "is_latest":true,
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(updated))
        .expect(1)
        .mount(&server)
        .await;
    command(&server, &home)
        .args([
            "edit",
            "v1",
            "--target",
            "refs/heads/release/next",
            "--title",
            "new",
            "--draft=false",
            "--latest",
            "--jsonl",
            "--fields",
            "target_commitish,is_latest",
        ])
        .assert()
        .success()
        .stdout(format!(
            "{{\"is_latest\":true,\"target_commitish\":\"{COMMIT}\"}}\n"
        ));
}

#[tokio::test]
async fn cleanup_confirmation_and_partial_result_preserve_the_object_and_exit_status() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_read(
        &server,
        REPO,
        json!({"id":7,"supports_release_ref_changes":true}),
    )
    .await;
    mount_read(&server, RELEASE, release()).await;
    let expected = snapshot(json!({"object_sha":ANNOTATION,"commit_sha":PREVIOUS}));
    mount_read(&server, CLEANUP, expected.clone()).await;
    let refused = command(&server, &home)
        .args(["delete", "v1", "--cleanup-tag"])
        .assert()
        .code(2);
    let prompt = String::from_utf8_lossy(&refused.get_output().stderr);
    for part in [
        "Delete release v1",
        "Also delete Git tag v1",
        ANNOTATION,
        "--yes",
    ] {
        assert!(prompt.contains(part), "{prompt}");
    }
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|request| request.method.as_str() == "GET"));

    Mock::given(method("POST"))
        .and(path(CLEANUP))
        .and(body_json(expected))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "release_deleted":true, "release_id":9, "tag_name":"v1",
            "expected_tag_object_sha":ANNOTATION, "tag_status":"forbidden",
            "tag_http_status":403,"hint":"Inspect the Git tag."
        })))
        .expect(1)
        .mount(&server)
        .await;
    let output = command(&server, &home)
        .args(["delete", "v1", "--cleanup-tag", "--yes", "--json"])
        .assert()
        .code(4);
    assert!(
        String::from_utf8_lossy(&output.get_output().stderr).contains("Release ID 9 was deleted")
    );
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["tag_status"], "forbidden");
    assert_eq!(report["expected_tag_object_sha"], ANNOTATION);
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|request| request.method.as_str() != "DELETE"));
}

#[tokio::test]
async fn standard_delete_uses_the_legacy_route_and_human_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_read(&server, RELEASE, release()).await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/releases/9"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    command(&server, &home)
        .args(["delete", "v1", "--yes", "--json"])
        .assert()
        .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
    command(&server, &home)
        .args(["delete", "v1", "--yes"])
        .assert()
        .success()
        .stdout("Deleted release v1.\n");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}
