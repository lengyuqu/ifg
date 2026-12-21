//! CLI tests for issue pin/lock/transfer/develop and extended list filters.

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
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

fn issue(number: i64, title: &str) -> Value {
    json!({
        "id": number, "repo_id": 1, "number": number, "title": title,
        "body": null, "state": "open", "author_id": 1, "labels": "[]",
        "author": "alice", "assignees": [], "is_pinned": false,
        "is_locked": false, "original_repo_id": null, "original_number": null,
        "created_at": "2026-12-01T00:00:00Z"
    })
}

fn page(items: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "data": items,
        "pagination": {
            "page": 1, "per_page": 100, "total": 1, "total_pages": 1,
            "has_next": false, "has_prev": false
        }
    }))
}

async fn mount_post(server: &MockServer, route: &str, body: Value) {
    Mock::given(method("POST"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

fn requests_to<'a>(requests: &'a [Request], route: &str) -> Vec<&'a Request> {
    requests
        .iter()
        .filter(|req| req.url.path() == route)
        .collect()
}

#[tokio::test]
async fn pin_unpin_lock_unlock_hit_their_routes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (action, expected, flag) in [
        ("pin", "Pinned alice/demo#3.", "is_pinned"),
        ("unpin", "Unpinned alice/demo#3.", "is_pinned"),
        (
            "lock",
            "Locked alice/demo#3 (comments require write access).",
            "is_locked",
        ),
        ("unlock", "Unlocked alice/demo#3.", "is_locked"),
    ] {
        let mut body = issue(3, "bug");
        body[flag] = json!(action == "pin" || action == "lock");
        let route = format!("/api/v1/repos/alice/demo/issues/3/{action}");
        mount_post(&server, &route, body).await;
        let output = ifg(&server, &home, &["issue", action, "3"])
            .assert()
            .success();
        assert_eq!(
            String::from_utf8_lossy(&output.get_output().stdout).trim(),
            expected
        );
    }
    // --json returns the server document unchanged.
    let output = ifg(&server, &home, &["--json", "issue", "pin", "3"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["number"], 3);
    assert_eq!(value["is_pinned"], true);
}

#[tokio::test]
async fn list_sends_author_milestone_and_text_filters() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/milestones"))
        .respond_with(page(json!([{"id": 7, "repo_id": 1, "title": "M1"}])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .and(query_param("state", "open"))
        .and(query_param("author", "bob"))
        .and(query_param("milestone", "7"))
        .and(query_param("q", "needle"))
        .respond_with(page(json!([issue(4, "needle issue")])))
        .expect(1)
        .mount(&server)
        .await;
    let output = ifg(
        &server,
        &home,
        &[
            "issue",
            "list",
            "--author",
            "bob",
            "--milestone",
            "M1",
            "--search",
            "needle",
        ],
    )
    .assert()
    .success();
    let stdout = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(stdout.contains("needle issue"), "{stdout}");
}

#[tokio::test]
async fn transfer_requires_confirmation_and_supports_yes_json_and_old_server_hint() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/3/transfer"))
        .respond_with(ResponseTemplate::new(200).set_body_json({
            let mut moved = issue(9, "bug");
            moved["original_repo_id"] = json!(1);
            moved["original_number"] = json!(3);
            moved
        }))
        .expect(2)
        .mount(&server)
        .await;

    // --no-input without --yes refuses before any request.
    let refused = ifg(
        &server,
        &home,
        &["--no-input", "issue", "transfer", "3", "bob/other"],
    )
    .assert()
    .code(2);
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
    assert!(stderr.contains("--yes"), "{stderr}");
    assert!(server.received_requests().await.unwrap().is_empty());

    // Non-interactive without --no-input also refuses rather than assuming yes.
    let non_tty = ifg(&server, &home, &["issue", "transfer", "3", "bob/other"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&non_tty.get_output().stderr);
    assert!(stderr.contains("--yes"), "{stderr}");
    assert!(server.received_requests().await.unwrap().is_empty());

    let output = ifg(
        &server,
        &home,
        &["issue", "transfer", "3", "bob/other", "--yes"],
    )
    .assert()
    .success();
    assert_eq!(
        String::from_utf8_lossy(&output.get_output().stdout).trim(),
        "Transferred alice/demo#3 to bob/other#9."
    );
    let requests = server.received_requests().await.unwrap();
    let transfers = requests_to(&requests, "/api/v1/repos/alice/demo/issues/3/transfer");
    assert_eq!(transfers.len(), 1);
    let body: Value = serde_json::from_slice(&transfers[0].body).unwrap();
    assert_eq!(body, json!({"new_owner":"bob","repo_name":"other"}));

    // A bare repository name uses the current owner.
    let output = ifg(
        &server,
        &home,
        &["--json", "issue", "transfer", "3", "sibling", "--yes"],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["original_number"], 3);
    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(
        &requests_to(&requests, "/api/v1/repos/alice/demo/issues/3/transfer")[1].body,
    )
    .unwrap();
    assert_eq!(body["new_owner"], "alice");
    assert_eq!(body["repo_name"], "sibling");

    // An older server without the route: exit 8 with an explicit capability hint.
    let old = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/3/transfer"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "not found"}
        })))
        .mount(&old)
        .await;
    let hint = ifg(
        &old,
        &home,
        &["issue", "transfer", "3", "bob/other", "--yes"],
    )
    .assert()
    .code(8);
    let stderr = String::from_utf8_lossy(&hint.get_output().stderr);
    assert!(stderr.contains("does not support"), "{stderr}");
}

#[tokio::test]
async fn transfer_refuses_idempotency_key() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let refused = ifg(
        &server,
        &home,
        &[
            "--idempotency-key",
            "k-transfer",
            "issue",
            "transfer",
            "3",
            "bob/other",
            "--yes",
        ],
    )
    .assert()
    .code(2);
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
    assert!(
        stderr.contains("does not accept an idempotency key"),
        "{stderr}"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn develop_creates_and_lists_linked_branches() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/3/develop"))
        .and(body_json(json!({"name":"feature/x","base":"main"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "issue_number": 3, "name": "feature/x", "base": "main",
            "sha": "0123456789abcdef0123456789abcdef01234567"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let output = ifg(
        &server,
        &home,
        &[
            "issue",
            "develop",
            "3",
            "--name",
            "feature/x",
            "--base",
            "main",
        ],
    )
    .assert()
    .success();
    assert_eq!(
        String::from_utf8_lossy(&output.get_output().stdout).trim(),
        "Created branch feature/x from main for alice/demo#3 (0123456789ab)."
    );

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/3/branches"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "branches": [
                {"name": "feature/x", "created_at": "2026-12-01T00:00:00Z"}
            ]
        })))
        .mount(&server)
        .await;
    let listed = ifg(&server, &home, &["issue", "develop", "3", "--list"])
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&listed.get_output().stdout).trim(),
        "feature/x"
    );
    let json_listed = ifg(
        &server,
        &home,
        &["--json", "issue", "develop", "3", "--list"],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&json_listed.get_output().stdout).unwrap();
    assert_eq!(value["branches"][0]["name"], "feature/x");

    // Usage errors are refused before any request.
    let before = server.received_requests().await.unwrap().len();
    ifg(
        &server,
        &home,
        &["issue", "develop", "3", "--list", "--name", "x"],
    )
    .assert()
    .code(2);
    assert_eq!(server.received_requests().await.unwrap().len(), before);
}
