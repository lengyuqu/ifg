//! CLI tests for `release create --generate-notes/--notes-start-tag/--verify-tag`
//! and `release delete-asset`.

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn ifg(server: &MockServer, home: &TempDir, args: &[&str]) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["-R", "alice/demo"])
        .args(args);
    cmd
}

fn release(id: i64, tag: &str) -> Value {
    json!({
        "id": id, "repo_id": 1, "tag_name": tag, "title": tag,
        "target_commitish": "main", "is_draft": false, "is_prerelease": false,
        "author_id": 1, "created_at": "2026-12-01T00:00:00Z"
    })
}

async fn mount_tags(server: &MockServer, tags: Vec<&str>) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!(tags)))
        .mount(server)
        .await;
}

fn paths(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|req| req.url.path().to_string())
        .collect()
}

#[tokio::test]
async fn generate_notes_prepends_manual_notes_and_respects_draft_prerelease() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_tags(&server, vec!["v1.0", "v2.0"]).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases/generate-notes"))
        .and(body_json(json!({
            "tag_name": "v2.0",
            "target_commitish": "refs/tags/v2.0",
            "previous_tag_name": "v1.0"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tag_name": "v2.0", "name": "v2.0",
            "body": "## Changes since v1.0\n\n- abc123 Fix bug (alice)",
            "previous_tag_name": "v1.0", "commit_count": 1
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .and(body_json(json!({
            "tag_name": "v2.0",
            "target_commitish": "refs/tags/v2.0",
            "title": "v2.0",
            "body": "Intro line\n\n## Changes since v1.0\n\n- abc123 Fix bug (alice)",
            "is_draft": true,
            "is_prerelease": true
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json({
            let mut value = release(7, "v2.0");
            value["is_draft"] = json!(true);
            value["is_prerelease"] = json!(true);
            value
        }))
        .expect(1)
        .mount(&server)
        .await;

    let output = ifg(
        &server,
        &home,
        &[
            "release",
            "create",
            "v2.0",
            "--generate-notes",
            "--notes-start-tag",
            "v1.0",
            "--verify-tag",
            "-n",
            "Intro line",
            "--draft",
            "--prerelease",
        ],
    )
    .assert()
    .success();
    assert_eq!(
        String::from_utf8_lossy(&output.get_output().stdout).trim(),
        "Created release v2.0 (7)"
    );
    // Tag verification and notes generation happen before the write.
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        paths(&requests),
        vec![
            "/api/v1/repos/alice/demo/tags",
            "/api/v1/repos/alice/demo/git/tags/v2.0",
            "/api/v1/repos/alice/demo/releases/generate-notes",
            "/api/v1/repos/alice/demo/releases",
        ]
    );
}

#[tokio::test]
async fn generate_notes_alone_uses_the_server_body() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases/generate-notes"))
        .and(body_json(json!({"tag_name": "v1.0"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tag_name": "v1.0", "name": "v1.0",
            "body": "## Changes\n\n- abc Add feature (alice)",
            "previous_tag_name": null, "commit_count": 1
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .and(body_json(json!({
            "tag_name": "v1.0",
            "title": "v1.0",
            "body": "## Changes\n\n- abc Add feature (alice)",
            "is_draft": false,
            "is_prerelease": false
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(release(1, "v1.0")))
        .expect(1)
        .mount(&server)
        .await;
    ifg(
        &server,
        &home,
        &["release", "create", "v1.0", "--generate-notes"],
    )
    .assert()
    .success();
}

#[tokio::test]
async fn verify_tag_missing_aborts_before_notes_or_creation() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_tags(&server, vec!["v1.0"]).await;
    let output = ifg(
        &server,
        &home,
        &[
            "release",
            "create",
            "v2.0",
            "--generate-notes",
            "--verify-tag",
        ],
    )
    .assert()
    .code(8);
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("v2.0"), "{stderr}");
    assert!(stderr.contains("--verify-tag"), "{stderr}");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(paths(&requests), vec!["/api/v1/repos/alice/demo/tags"]);
}

#[tokio::test]
async fn notes_start_tag_requires_generate_notes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let output = ifg(
        &server,
        &home,
        &["release", "create", "v2.0", "--notes-start-tag", "v1.0"],
    )
    .assert()
    .code(2);
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("--generate-notes"), "{stderr}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn invalid_start_tag_and_old_server_are_reported_without_creating() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases/generate-notes"))
        .and(body_json(json!({
            "tag_name": "v2.0",
            "previous_tag_name": "nope"
        })))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {
                "code": "NOT_FOUND",
                "message": "tag 'nope' not found in repository"
            }
        })))
        .mount(&server)
        .await;
    let output = ifg(
        &server,
        &home,
        &[
            "release",
            "create",
            "v2.0",
            "--generate-notes",
            "--notes-start-tag",
            "nope",
        ],
    )
    .assert()
    .code(8);
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("nope"), "{stderr}");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        paths(&requests),
        vec!["/api/v1/repos/alice/demo/releases/generate-notes"]
    );

    // Older server without the route: 404 with a generic body.
    let old = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases/generate-notes"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "not found"}
        })))
        .mount(&old)
        .await;
    let output = ifg(
        &old,
        &home,
        &["release", "create", "v2.0", "--generate-notes"],
    )
    .assert()
    .code(8);
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(
        stderr.contains("does not support generated release notes"),
        "{stderr}"
    );
    assert!(old
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.url.path().ends_with("/generate-notes")));
}

async fn mount_release_and_assets(server: &MockServer, assets: Value) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases/tags/v1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(release(7, "v1")))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases/7/assets"))
        .respond_with(ResponseTemplate::new(200).set_body_json(assets))
        .mount(server)
        .await;
}

#[tokio::test]
async fn delete_asset_requires_confirmation_and_deletes_only_that_asset() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_release_and_assets(
        &server,
        json!([
            {"id": 11, "release_id": 7, "filename": "app.zip", "size": 3,
             "content_type": "application/zip", "download_count": 0},
            {"id": 12, "release_id": 7, "filename": "other.zip", "size": 3,
             "content_type": "application/zip", "download_count": 0}
        ]),
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/releases/assets/11"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/releases/assets/12"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&server)
        .await;

    // --no-input without --yes refuses and never deletes.
    let refused = ifg(
        &server,
        &home,
        &["--no-input", "release", "delete-asset", "v1", "app.zip"],
    )
    .assert()
    .code(2);
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
    assert!(stderr.contains("--yes"), "{stderr}");
    assert!(!server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .any(|req| req.method.as_str() == "DELETE"));

    let output = ifg(
        &server,
        &home,
        &["release", "delete-asset", "v1", "app.zip", "--yes"],
    )
    .assert()
    .success();
    assert_eq!(
        String::from_utf8_lossy(&output.get_output().stdout).trim(),
        "Deleted asset app.zip from release v1."
    );

    // Structured output for the same operation (separate mock server so the
    // DELETE expectation above is not exceeded).
    let json_server = MockServer::start().await;
    mount_release_and_assets(
        &json_server,
        json!([{"id": 11, "release_id": 7, "filename": "app.zip", "size": 3,
                "content_type": "application/zip", "download_count": 0}]),
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/releases/assets/11"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&json_server)
        .await;
    let output = ifg(
        &json_server,
        &home,
        &[
            "--json",
            "release",
            "delete-asset",
            "v1",
            "app.zip",
            "--yes",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["deleted"], true);
    assert_eq!(value["asset_id"], 11);
    assert_eq!(value["filename"], "app.zip");
}

#[tokio::test]
async fn delete_asset_rejects_missing_and_ambiguous_names() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_release_and_assets(
        &server,
        json!([
            {"id": 11, "release_id": 7, "filename": "dup.zip", "size": 3,
             "content_type": "application/zip", "download_count": 0},
            {"id": 12, "release_id": 7, "filename": "dup.zip", "size": 3,
             "content_type": "application/zip", "download_count": 0}
        ]),
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/releases/assets/11"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&server)
        .await;
    let missing = ifg(
        &server,
        &home,
        &["release", "delete-asset", "v1", "missing.zip", "--yes"],
    )
    .assert()
    .code(8);
    let stderr = String::from_utf8_lossy(&missing.get_output().stderr);
    assert!(stderr.contains("missing.zip"), "{stderr}");

    let ambiguous = ifg(
        &server,
        &home,
        &["release", "delete-asset", "v1", "dup.zip", "--yes"],
    )
    .assert()
    .code(1);
    let stderr = String::from_utf8_lossy(&ambiguous.get_output().stderr);
    assert!(stderr.contains("ambiguous"), "{stderr}");
    assert!(stderr.contains("11") && stderr.contains("12"), "{stderr}");
    assert!(!server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .any(|req| req.method.as_str() == "DELETE"));
}

#[tokio::test]
async fn delete_asset_reports_an_old_server_or_concurrent_deletion() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_release_and_assets(
        &server,
        json!([{"id": 11, "release_id": 7, "filename": "app.zip", "size": 3,
                "content_type": "application/zip", "download_count": 0}]),
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/releases/assets/11"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "asset not found"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let output = ifg(
        &server,
        &home,
        &["release", "delete-asset", "v1", "app.zip", "--yes"],
    )
    .assert()
    .code(8);
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("predates release delete-asset"), "{stderr}");
    assert!(stderr.contains("deleted concurrently"), "{stderr}");
}
