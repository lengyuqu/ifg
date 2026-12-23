//! P2 A: repo content commands, template viewing, browse URLs, repo list
//! filters and local repository publishing against a wiremock server.

use std::path::Path;
use std::process::{Command as StdCommand, Output};

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn ifg(server: &MockServer, home: &TempDir) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY");
    command
}

fn profile() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": 1, "username": "alice", "email": null, "display_name": null,
        "avatar_url": null, "is_admin": false, "created_at": "2026-01-01T00:00:00Z"
    }))
}

fn repo_body(name: &str, default_branch: &str) -> Value {
    json!({
        "id": 10,
        "owner_id": 1,
        "name": name,
        "description": null,
        "is_private": false,
        "archived": false,
        "default_branch": default_branch,
        "settings_version": "ver-1",
        "stars_count": 0,
        "forks_count": 0,
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z"
    })
}

fn stdout_of(assertion: &assert_cmd::assert::Assert) -> String {
    String::from_utf8(assertion.get_output().stdout.clone()).unwrap()
}

#[tokio::test]
async fn read_dir_returns_entries_human_and_json_and_reports_truncation_and_html() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/tree"))
        .and(query_param("ref", "feature/x"))
        .and(query_param("path", "docs/a b"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "entries": [
                {"name": "a.txt", "path": "docs/a b/a.txt", "kind": "blob", "size": 3, "sha": "sha1", "extra": "kept"},
                {"name": "sub", "path": "docs/a b/sub", "kind": "tree", "size": null, "sha": "sha2"}
            ]
        })))
        .expect(3)
        .mount(&server)
        .await;
    let assertion = ifg(&server, &home)
        .args([
            "--json",
            "-R",
            "alice/demo",
            "repo",
            "read-dir",
            "docs/a b",
            "--ref",
            "feature/x",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout_of(&assertion)).unwrap();
    assert_eq!(value.as_array().unwrap().len(), 2);
    assert_eq!(value[0]["path"], "docs/a b/a.txt");
    assert_eq!(value[0]["kind"], "blob");
    assert_eq!(value[0]["extra"], "kept");
    assert_eq!(value[1]["kind"], "tree");

    let assertion = ifg(&server, &home)
        .args([
            "-R",
            "alice/demo",
            "-q",
            "{{.path}}:{{.kind}}:{{.sha}}",
            "repo",
            "read-dir",
            "docs/a b",
            "--ref",
            "feature/x",
        ])
        .assert()
        .success();
    let text = stdout_of(&assertion);
    assert!(text.contains("docs/a b/a.txt:blob:sha1"), "{text}");
    assert!(text.contains("docs/a b/sub:tree:sha2"), "{text}");

    let human = ifg(&server, &home)
        .args([
            "-R",
            "alice/demo",
            "repo",
            "read-dir",
            "docs/a b",
            "--ref",
            "feature/x",
        ])
        .assert()
        .success();
    let table = stdout_of(&human);
    assert!(table.contains("PATH") && table.contains("TYPE") && table.contains("SHA"));
    assert!(table.contains("docs/a b/a.txt") && table.contains("blob"));

    // A server-side truncation marker is a failure, not an incomplete list.
    let truncated = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/tree"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "entries": [], "truncated": true
        })))
        .mount(&truncated)
        .await;
    let assertion = ifg(&truncated, &home)
        .args(["-R", "alice/demo", "repo", "read-dir"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(stderr.contains("truncated"), "{stderr}");

    // Old server route fallback (HTML 404) is reported explicitly.
    let html = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/tree"))
        .respond_with(
            ResponseTemplate::new(404)
                .insert_header("content-type", "text/html")
                .set_body_string("<!DOCTYPE html><html><body>Not Found</body></html>"),
        )
        .mount(&html)
        .await;
    let assertion = ifg(&html, &home)
        .args(["-R", "alice/demo", "repo", "read-dir"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(stderr.contains("does not support"), "{stderr}");
    assert!(stderr.contains("upgrade IronForge"), "{stderr}");

    // A 200 HTML SPA fallback is also explicit instead of a decode noise error.
    let html_200 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/tree"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string("<html><body>SPA</body></html>"),
        )
        .mount(&html_200)
        .await;
    let assertion = ifg(&html_200, &home)
        .args(["-R", "alice/demo", "repo", "read-dir"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(stderr.contains("HTML instead of API JSON"), "{stderr}");
}

#[tokio::test]
async fn read_file_outputs_exact_bytes_handles_output_conflicts_and_validation() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let raw = vec![0u8, 1, 27, 91, 50, 74, 255];
    let encoded = "AAEbWzJK/w==";
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/blob/a.bin"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "path": "a.bin", "sha": "sha-bin", "commit_sha": "commit1",
            "size": raw.len(), "content": encoded, "encoding": "base64",
            "is_binary": true, "truncated": false
        })))
        .mount(&server)
        .await;

    // Piped stdout is the exact raw bytes, including NUL/ESC/0xFF, no newline.
    let assertion = ifg(&server, &home)
        .args(["-R", "alice/demo", "repo", "read-file", "a.bin"])
        .assert()
        .success();
    assert_eq!(assertion.get_output().stdout, raw);

    // Structured mode returns the server blob object unchanged.
    let assertion = ifg(&server, &home)
        .args(["--json", "-R", "alice/demo", "repo", "read-file", "a.bin"])
        .assert()
        .success();
    let blob: Value = serde_json::from_str(&stdout_of(&assertion)).unwrap();
    assert_eq!(blob["encoding"], "base64");
    assert_eq!(blob["sha"], "sha-bin");
    assert_eq!(blob["size"], raw.len());

    // Existing output file: refused before the request unless --clobber.
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.bin");
    std::fs::write(&target, b"old-bytes").unwrap();
    let before = server.received_requests().await.unwrap().len();
    let assertion = ifg(&server, &home)
        .args([
            "-R",
            "alice/demo",
            "repo",
            "read-file",
            "a.bin",
            "--output",
            target.to_str().unwrap(),
        ])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(stderr.contains("--clobber"), "{stderr}");
    let after = server.received_requests().await.unwrap().len();
    assert_eq!(before, after, "conflict must fail before any HTTP request");
    assert_eq!(std::fs::read(&target).unwrap(), b"old-bytes");

    // --clobber writes exact bytes and reports the output path in JSON.
    let assertion = ifg(&server, &home)
        .args([
            "--json",
            "-R",
            "alice/demo",
            "repo",
            "read-file",
            "a.bin",
            "--output",
            target.to_str().unwrap(),
            "--clobber",
        ])
        .assert()
        .success();
    let report: Value = serde_json::from_str(&stdout_of(&assertion)).unwrap();
    assert_eq!(report["output"], target.to_str().unwrap());
    assert_eq!(std::fs::read(&target).unwrap(), raw);
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "no temporary files left behind"
    );

    // Missing output directory fails before the request.
    let before = server.received_requests().await.unwrap().len();
    let assertion = ifg(&server, &home)
        .args([
            "-R",
            "alice/demo",
            "repo",
            "read-file",
            "a.bin",
            "--output",
            dir.path().join("missing/out.bin").to_str().unwrap(),
        ])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(stderr.contains("does not exist"), "{stderr}");
    assert_eq!(before, server.received_requests().await.unwrap().len());

    // Empty text file produces zero bytes and succeeds.
    let empty = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/blob/empty.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "path": "empty.txt", "sha": "sha-e", "size": 0, "content": "",
            "encoding": "utf-8", "is_binary": false
        })))
        .mount(&empty)
        .await;
    let assertion = ifg(&empty, &home)
        .args(["-R", "alice/demo", "repo", "read-file", "empty.txt"])
        .assert()
        .success();
    assert!(assertion.get_output().stdout.is_empty());

    // Text stdout keeps raw bytes when redirected (no imposed sanitisation).
    let text = MockServer::start().await;
    let content = "ok\u{1b}[2Jdone\n";
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/blob/a.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "path": "a.txt", "sha": "sha-t", "size": content.len(),
            "content": content, "encoding": "utf-8", "is_binary": false
        })))
        .mount(&text)
        .await;
    let assertion = ifg(&text, &home)
        .args(["-R", "alice/demo", "repo", "read-file", "a.txt"])
        .assert()
        .success();
    assert_eq!(assertion.get_output().stdout, content.as_bytes());

    // Failed fetch with --clobber leaves the existing file untouched.
    let failing = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/blob/a.bin"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "error": {"code": "INTERNAL_ERROR", "message": "boom"}
        })))
        .mount(&failing)
        .await;
    let assertion = ifg(&failing, &home)
        .args([
            "-R",
            "alice/demo",
            "repo",
            "read-file",
            "a.bin",
            "--output",
            target.to_str().unwrap(),
            "--clobber",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(stderr.contains("boom"), "{stderr}");
    assert_eq!(std::fs::read(&target).unwrap(), raw);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn read_file_rejects_unsupported_encoding_truncation_and_length_mismatch() {
    let home = TempDir::new().unwrap();
    for (label, body) in [
        (
            "unsupported",
            json!({"path":"a","sha":"s","size":3,"content":"abc","encoding":"gzip","is_binary":false}),
        ),
        (
            "truncated",
            json!({"path":"a","sha":"s","size":3,"content":"abc","encoding":"utf-8","is_binary":false,"truncated":true}),
        ),
        (
            "mismatch",
            json!({"path":"a","sha":"s","size":10,"content":"abc","encoding":"utf-8","is_binary":false}),
        ),
        (
            "invalid base64",
            json!({"path":"a","sha":"s","size":3,"content":"!!!","encoding":"base64","is_binary":true}),
        ),
        (
            "missing size",
            json!({"path":"a","sha":"s","content":"abc","encoding":"utf-8","is_binary":false}),
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/alice/demo/blob/a"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let assertion = ifg(&server, &home)
            .args(["-R", "alice/demo", "repo", "read-file", "a"])
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
        assert!(!stderr.is_empty(), "{label}");
        assert!(
            assertion.get_output().stdout.is_empty(),
            "{label}: partial bytes must not be printed"
        );
        if label == "unsupported" {
            assert!(stderr.contains("unsupported"), "{stderr}");
        }
        if label == "truncated" || label == "mismatch" {
            assert!(
                stderr.contains("truncated") || stderr.contains("may be truncated"),
                "{stderr}"
            );
        }
    }
}

#[tokio::test]
async fn template_list_and_view_use_existing_and_content_routes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/templates/gitignores"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"key": "rust", "name": "Rust", "description": "Rust language"}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/templates/gitignores/rust"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "key": "rust", "name": "Rust", "description": "Rust language",
            "content": "target/\n"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/templates/licenses/mit"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "key": "mit", "name": "MIT", "description": "MIT License",
            "content": "MIT License\n\nPermission is hereby granted.\n"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/templates/licenses/unknown"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "template not found"}
        })))
        .mount(&server)
        .await;

    let listed = ifg(&server, &home)
        .args(["--json", "repo", "gitignore", "list"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout_of(&listed)).unwrap();
    assert_eq!(value["data"][0]["key"], "rust");

    let table = ifg(&server, &home)
        .args(["repo", "gitignore", "list"])
        .assert()
        .success();
    let text = stdout_of(&table);
    assert!(text.contains("KEY") && text.contains("rust") && text.contains("Rust language"));

    let view = ifg(&server, &home)
        .args(["repo", "gitignore", "view", "rust"])
        .assert()
        .success();
    assert_eq!(stdout_of(&view), "target/\n");

    let json_view = ifg(&server, &home)
        .args(["--json", "repo", "license", "view", "mit"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout_of(&json_view)).unwrap();
    assert_eq!(value["key"], "mit");
    assert!(value["content"].as_str().unwrap().contains("MIT License"));

    let missing = ifg(&server, &home)
        .args(["repo", "license", "view", "unknown"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&missing.get_output().stderr).to_string();
    assert!(stderr.contains("template not found"), "{stderr}");
}

#[test]
fn browse_builds_encoded_urls_and_validates_combinations() {
    let home = TempDir::new().unwrap();
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .env("IRONFORGE_URL", "https://forge.test/forge")
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path());

    let assertion = command
        .args([
            "-R",
            "alice/demo",
            "browse",
            "--file",
            "docs/a b#c?.md",
            "--ref",
            "feature/中文 ref",
            "--lines",
            "3-7",
            "--no-browser",
        ])
        .assert()
        .success();
    assert_eq!(
        stdout_of(&assertion).trim(),
        "https://forge.test/forge/alice/demo/blob/docs/a%20b%23c%3F.md?ref=feature%2F%E4%B8%AD%E6%96%87+ref#L3-L7"
    );

    let assertion = Command::cargo_bin("ifg")
        .unwrap()
        .env("IRONFORGE_URL", "https://forge.test/forge")
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .args([
            "-R",
            "alice/demo",
            "browse",
            "--dir",
            "docs/a b",
            "--ref",
            "main",
            "--no-browser",
        ])
        .assert()
        .success();
    assert_eq!(
        stdout_of(&assertion).trim(),
        "https://forge.test/forge/alice/demo?ref=main&path=docs%2Fa+b"
    );

    let assertion = Command::cargo_bin("ifg")
        .unwrap()
        .env("IRONFORGE_URL", "https://forge.test/forge")
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .args([
            "-R",
            "alice/demo",
            "browse",
            "--commit",
            "abc123",
            "--ref",
            "main",
            "--no-browser",
        ])
        .assert()
        .success();
    assert_eq!(
        stdout_of(&assertion).trim(),
        "https://forge.test/forge/alice/demo/commits/abc123?ref=main"
    );

    let assertion = Command::cargo_bin("ifg")
        .unwrap()
        .env("IRONFORGE_URL", "https://forge.test/forge")
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .args([
            "-R",
            "alice/demo",
            "browse",
            "--file",
            "a.txt",
            "--lines",
            "5-3",
            "--no-browser",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(stderr.contains("--lines"), "{stderr}");

    // Mutually exclusive page selectors are a usage error.
    Command::cargo_bin("ifg")
        .unwrap()
        .args(["browse", "--file", "a", "--dir", "docs"])
        .assert()
        .code(2);
}

#[tokio::test]
async fn repo_list_passes_filters_to_the_server_and_requires_confirmation() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let repo = repo_body("alpha", "main");
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice"))
        .and(query_param("visibility", "private"))
        .and(query_param("archived", "true"))
        .and(query_param("fork", "false"))
        .and(query_param("page", "1"))
        .and(query_param("per_page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [repo],
            "pagination": {"page": 1, "per_page": 2, "total": 1, "total_pages": 1, "has_next": false, "has_prev": false},
            "applied_filters": ["visibility", "archived", "fork"]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let assertion = ifg(&server, &home)
        .args([
            "--json",
            "repo",
            "list",
            "alice",
            "--visibility",
            "private",
            "--archived",
            "--fork=false",
            "--limit",
            "2",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout_of(&assertion)).unwrap();
    assert_eq!(value.as_array().unwrap().len(), 1);
    assert_eq!(value[0]["name"], "alpha");

    let old = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [repo_body("alpha", "main")],
            "pagination": {"page": 1, "per_page": 100, "total": 1, "total_pages": 1, "has_next": false, "has_prev": false}
        })))
        .mount(&old)
        .await;
    let assertion = ifg(&old, &home)
        .args(["repo", "list", "alice", "--visibility", "private"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("did not confirm the visibility filter"),
        "{stderr}"
    );
    assert!(
        assertion.get_output().stdout.is_empty(),
        "unfiltered rows must not be printed as filtered results"
    );
}

fn git(cwd: &Path, args: &[&str]) -> Output {
    StdCommand::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git")
}

fn git_ok(cwd: &Path, args: &[&str]) -> String {
    let output = git(cwd, args);
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo_with_commit(dir: &Path, branch: &str) {
    git_ok(dir, &["init", "-q", "-b", branch]);
    git_ok(dir, &["config", "user.name", "Publish Test"]);
    git_ok(dir, &["config", "user.email", "publish@example.invalid"]);
    std::fs::write(dir.join("tracked.txt"), "committed\n").unwrap();
    git_ok(dir, &["add", "tracked.txt"]);
    git_ok(dir, &["commit", "-q", "-m", "initial"]);
}

async fn count_posts(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .map(|requests| {
            requests
                .iter()
                .filter(|request| request.method == "POST" && request.url.path() == "/api/v1/repos")
                .count()
        })
        .unwrap_or(0)
}

#[tokio::test]
async fn repo_create_publish_preflight_conflicts_send_no_create_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(profile())
        .mount(&server)
        .await;

    // Empty repository: no commits.
    let empty = TempDir::new().unwrap();
    git_ok(empty.path(), &["init", "-q", "-b", "main"]);
    let assertion = ifg(&server, &home)
        .current_dir(empty.path())
        .args([
            "repo",
            "create",
            "empty-src",
            "--source",
            empty.path().to_str().unwrap(),
            "--push",
        ])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(stderr.contains("no commits"), "{stderr}");
    assert_eq!(count_posts(&server).await, 0);

    // Detached HEAD.
    let detached = TempDir::new().unwrap();
    init_repo_with_commit(detached.path(), "main");
    git_ok(detached.path(), &["checkout", "-q", "--detach"]);
    let assertion = ifg(&server, &home)
        .args([
            "repo",
            "create",
            "detached-src",
            "--source",
            detached.path().to_str().unwrap(),
            "--push",
        ])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(stderr.contains("detached HEAD"), "{stderr}");
    assert_eq!(count_posts(&server).await, 0);

    // Existing remote with the requested name.
    let remote_repo = TempDir::new().unwrap();
    init_repo_with_commit(remote_repo.path(), "main");
    git_ok(
        remote_repo.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/upstream.git",
        ],
    );
    let assertion = ifg(&server, &home)
        .args([
            "repo",
            "create",
            "remote-conflict",
            "--source",
            remote_repo.path().to_str().unwrap(),
            "--push",
            "--remote",
            "origin",
        ])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(stderr.contains("already exists"), "{stderr}");
    assert_eq!(count_posts(&server).await, 0);

    // Existing clone target directory (before create).
    let cwd = TempDir::new().unwrap();
    std::fs::create_dir(cwd.path().join("occupied")).unwrap();
    let source = TempDir::new().unwrap();
    init_repo_with_commit(source.path(), "main");
    let assertion = ifg(&server, &home)
        .current_dir(cwd.path())
        .args(["repo", "create", "occupied", "--clone"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(stderr.contains("already exists"), "{stderr}");
    assert_eq!(count_posts(&server).await, 0);
    assert!(cwd.path().join("occupied").is_dir());

    // Incompatible flags and missing --source combinations fail before HTTP.
    for args in [
        vec![
            "repo".to_string(),
            "create".to_string(),
            "bad".to_string(),
            "--source".to_string(),
            source.path().to_str().unwrap().to_string(),
            "--push".to_string(),
            "--init".to_string(),
        ],
        vec![
            "repo".to_string(),
            "create".to_string(),
            "bad".to_string(),
            "--source".to_string(),
            source.path().to_str().unwrap().to_string(),
        ],
        vec![
            "repo".to_string(),
            "create".to_string(),
            "bad".to_string(),
            "--push".to_string(),
        ],
    ] {
        let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
        ifg(&server, &home).args(&borrowed).assert().code(2);
    }
    assert_eq!(count_posts(&server).await, 0);
}

#[tokio::test]
async fn repo_create_publish_failure_reports_completed_steps_recovery_and_keeps_worktree_safe() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(profile())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos"))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(repo_body("pubfail", "feature/demo")),
        )
        .mount(&server)
        .await;

    let source = tempfile::tempdir().unwrap();
    init_repo_with_commit(source.path(), "feature/demo");
    git_ok(
        source.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/original.git",
        ],
    );
    // Uncommitted tracked change, staged change, and an untracked file.
    std::fs::write(source.path().join("tracked.txt"), "uncommitted change\n").unwrap();
    std::fs::write(source.path().join("untracked.txt"), "keep me\n").unwrap();
    let status_before = git_ok(source.path(), &["status", "--porcelain"]);
    let diff_before = git_ok(source.path(), &["diff"]);
    let staged_before = git_ok(source.path(), &["diff", "--cached"]);
    let index_before = git_ok(source.path(), &["ls-files", "--stage"]);

    let assertion = ifg(&server, &home)
        .current_dir(source.path())
        .args([
            "--json",
            "repo",
            "create",
            "pubfail",
            "--source",
            source.path().to_str().unwrap(),
            "--push",
            "--remote",
            "ironforge",
        ])
        .assert()
        .failure();
    let report: Value = serde_json::from_slice(&assertion.get_output().stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["repository"]["name"], "pubfail");
    assert_eq!(report["completed"], json!(["create", "remote"]));
    assert_eq!(report["failed"], "push");
    let remote_url = format!("{}/git/alice/pubfail.git", server.uri());
    assert_eq!(report["remote_url"], remote_url);
    assert_eq!(report["branch"], "feature/demo");
    let recovery = report["recovery"].as_array().unwrap();
    assert!(
        recovery
            .iter()
            .filter_map(Value::as_str)
            .any(|command| command.contains("git -C")
                && command.contains("push")
                && command.contains("refs/heads/feature/demo:refs/heads/feature/demo")),
        "{recovery:?}"
    );

    // Worktree, index, uncommitted changes and the original remote are intact.
    assert_eq!(
        git_ok(source.path(), &["status", "--porcelain"]),
        status_before
    );
    assert_eq!(git_ok(source.path(), &["diff"]), diff_before);
    assert_eq!(git_ok(source.path(), &["diff", "--cached"]), staged_before);
    assert_eq!(
        git_ok(source.path(), &["ls-files", "--stage"]),
        index_before
    );
    let remotes = git_ok(source.path(), &["remote", "-v"]);
    assert!(
        remotes.contains("origin\thttps://example.invalid/original.git"),
        "{remotes}"
    );
    assert!(
        remotes.contains(&format!("ironforge\t{remote_url}")),
        "{remotes}"
    );
    assert!(
        !remotes.contains("ifp_test"),
        "token must never enter remote URLs: {remotes}"
    );
    let config = git_ok(source.path(), &["config", "--local", "--list"]);
    assert!(!config.contains("ifp_test"), "{config}");
    assert!(!config.contains("extraheader"), "{config}");

    // Permission failure: server rejects create; nothing local is modified.
    let denied = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(profile())
        .mount(&denied)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code": "FORBIDDEN", "message": "repository creation denied"}
        })))
        .mount(&denied)
        .await;
    let denied_source = tempfile::tempdir().unwrap();
    init_repo_with_commit(denied_source.path(), "main");
    let status_before = git_ok(denied_source.path(), &["status", "--porcelain"]);
    let remotes_before = git_ok(denied_source.path(), &["remote", "-v"]);
    let assertion = ifg(&denied, &home)
        .args([
            "repo",
            "create",
            "denied",
            "--source",
            denied_source.path().to_str().unwrap(),
            "--push",
            "--remote",
            "ironforge",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(stderr.contains("repository creation denied"), "{stderr}");
    assert_eq!(
        git_ok(denied_source.path(), &["status", "--porcelain"]),
        status_before
    );
    assert_eq!(
        git_ok(denied_source.path(), &["remote", "-v"]),
        remotes_before
    );
}

#[tokio::test]
async fn repo_create_clone_failure_cleans_new_target_and_reports_recovery() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(profile())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos"))
        .respond_with(ResponseTemplate::new(201).set_body_json(repo_body("clonefail", "main")))
        .mount(&server)
        .await;
    let cwd = tempfile::tempdir().unwrap();
    let assertion = ifg(&server, &home)
        .current_dir(cwd.path())
        .args(["--json", "repo", "create", "clonefail", "--clone"])
        .assert()
        .failure();
    let report: Value = serde_json::from_slice(&assertion.get_output().stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["completed"], json!(["create"]));
    assert_eq!(report["failed"], "clone");
    let url = format!("{}/git/alice/clonefail.git", server.uri());
    assert_eq!(report["remote_url"], url);
    assert!(report["recovery"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .any(|command| command.starts_with("git clone -- ")));
    assert!(
        !cwd.path().join("clonefail").exists(),
        "failed clone must not leave a partial target directory"
    );
}
