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
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"supports_issue_transfer_identity":true})),
        )
        .expect(2)
        .mount(&server)
        .await;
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

    // An older server may expose the transfer POST without preserving identity.
    let old = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name":"demo"})))
        .expect(1)
        .mount(&old)
        .await;
    let hint = ifg(
        &old,
        &home,
        &["issue", "transfer", "3", "bob/other", "--yes"],
    )
    .assert()
    .code(1);
    let stderr = String::from_utf8_lossy(&hint.get_output().stderr);
    assert!(
        stderr.contains("does not support safe issue transfers"),
        "{stderr}"
    );
    assert_eq!(old.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn ambiguous_old_issue_number_returns_a_conflict_hint_without_retrying() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/3"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "error":{"code":"ISSUE_NUMBER_AMBIGUOUS","message":"ambiguous issue"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let output = ifg(&server, &home, &["--json", "issue", "view", "3"])
        .assert()
        .failure();
    let text = String::from_utf8_lossy(&output.get_output().stderr);
    let report: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    assert_eq!(report["error"]["kind"], "conflict");
    assert_eq!(report["error"]["http_status"], 409);
    assert_eq!(report["error"]["reason"], "issue_number_ambiguous");
    assert!(report["error"]["hint"]
        .as_str()
        .unwrap()
        .contains("issue ID"));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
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

fn relations() -> Value {
    json!({
        "parent":{"repo_id":2,"number":1,"title":"Roadmap","state":"open"},
        "children":[],
        "blocked_by":[{"repo_id":2,"number":7,"title":"Review","state":"closed"}],
        "blocks":[{"repo_id":2,"number":9,"title":"Ship","state":"open"}],
        "updated_at":"2026-12-22T00:01:00+00:00",
        "unknown_field":"preserved"
    })
}

#[tokio::test]
async fn issue_relation_reads_preserve_shape_direction_and_structured_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/3/relations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(relations()))
        .expect(4)
        .mount(&server)
        .await;
    let out = ifg(&server, &home, &["issue", "relation", "3"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&out.get_output().stdout);
    for name in [
        "Parent",
        "Roadmap",
        "Blocks",
        "Ship",
        "Blocked by",
        "Review",
        "closed",
    ] {
        assert!(text.contains(name), "{text}");
    }
    let out = ifg(&server, &home, &["--json", "issue", "relation", "3"])
        .assert()
        .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap(),
        relations()
    );
    let out = ifg(
        &server,
        &home,
        &[
            "issue",
            "relation",
            "view",
            "3",
            "--template",
            "{{.parent.title}}",
        ],
    )
    .assert()
    .success();
    assert_eq!(
        String::from_utf8_lossy(&out.get_output().stdout).trim(),
        "Roadmap"
    );
    let out = ifg(
        &server,
        &home,
        &["issue", "relation", "3", "--fields", "blocks", "--jsonl"],
    )
    .assert()
    .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap(),
        json!({"blocks":relations()["blocks"]})
    );
}

#[tokio::test]
async fn issue_relation_writes_validate_locally_and_send_one_scoped_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec!["issue", "relation", "set-parent", "3", "3"],
        vec!["issue", "relation", "add-dependency", "3", "3"],
        vec!["issue", "relation", "set-parent", "3", "other/repo#2"],
        vec!["issue", "relation", "clear-parent", "3", "--no-input"],
        vec![
            "issue",
            "relation",
            "remove-dependency",
            "3",
            "7",
            "--no-input",
        ],
        vec!["issue", "relation", "0"],
        vec!["issue", "relation", "3", "--idempotency-key", "unexpected"],
    ] {
        ifg(&server, &home, &args).assert().code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    for (verb, suffix, body, args) in [
        (
            "PUT",
            "parent",
            Some(json!({"parent":1})),
            vec!["set-parent", "3", "1"],
        ),
        ("DELETE", "parent", None, vec!["clear-parent", "3", "--yes"]),
        (
            "POST",
            "dependencies",
            Some(json!({"depends_on":7})),
            vec!["add-dependency", "3", "7"],
        ),
        (
            "DELETE",
            "dependencies/7",
            None,
            vec!["remove-dependency", "3", "7", "--yes"],
        ),
    ] {
        let ts = "2026-12-22T00:01:00+00:00";
        let mut mock = Mock::given(method(verb))
            .and(path(format!("/api/v1/repos/alice/demo/issues/3/{suffix}")))
            .and(query_param("expected_updated_at", ts))
            .and(wiremock::matchers::header(
                "Idempotency-Key",
                "relation-test",
            ));
        if let Some(payload) = body {
            mock = mock.and(body_json(payload));
        }
        mock.respond_with(ResponseTemplate::new(200).set_body_json(relations()))
            .expect(1)
            .mount(&server)
            .await;
        let out = ifg(&server, &home, &["issue", "relation"])
            .args(args)
            .args([
                "--json",
                "--expected-updated-at",
                ts,
                "--idempotency-key",
                "relation-test",
            ])
            .assert()
            .success();
        assert_eq!(
            serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap(),
            relations()
        );
    }
}

#[tokio::test]
async fn issue_relation_never_treats_an_old_server_as_an_empty_graph() {
    for response in [
        ResponseTemplate::new(404),
        ResponseTemplate::new(200).set_body_string("<!doctype html><html></html>"),
        ResponseTemplate::new(200).set_body_json(json!({})),
    ] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        Mock::given(method("GET"))
            .respond_with(response)
            .mount(&server)
            .await;
        ifg(&server, &home, &["issue", "relation", "1", "--json"])
            .assert()
            .failure()
            .stdout("");
    }
}
