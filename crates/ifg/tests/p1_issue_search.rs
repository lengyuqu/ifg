//! P1 group B: @me identity handling, issue relationships/templates/comment
//! attachments, search conditions and structured output modes.

use std::sync::Arc;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{body_json, method, path, query_param},
    Mock, MockServer, Request, ResponseTemplate,
};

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

fn me() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": 10, "username": "alice", "email": null, "display_name": null,
        "avatar_url": null, "is_admin": false, "created_at": "2026-01-01T00:00:00Z"
    }))
}

fn page(items: Value) -> ResponseTemplate {
    let total = items.as_array().map(Vec::len).unwrap_or(0);
    ResponseTemplate::new(200).set_body_json(json!({
        "data": items,
        "pagination": {
            "page": 1, "per_page": 100, "total": total, "total_pages": 1,
            "has_next": false, "has_prev": false
        }
    }))
}

fn issue(number: i64, title: &str) -> Value {
    json!({
        "id": number, "repo_id": 1, "number": number, "title": title,
        "body": null, "state": "open", "author_id": 1, "labels": "[]",
        "author": "alice", "assignees": [], "updated_at": "2026-01-01T00:00:00Z",
        "created_at": "2026-01-01T00:00:00Z"
    })
}

fn empty_search(applied: Option<Vec<&str>>) -> ResponseTemplate {
    let mut body = json!({"results": [], "total": 0, "page": 1, "per_page": 30});
    if let Some(applied) = applied {
        body["applied_filters"] = json!(applied);
    }
    ResponseTemplate::new(200).set_body_json(body)
}

fn requests_to<'a>(requests: &'a [Request], route: &str) -> Vec<&'a Request> {
    requests
        .iter()
        .filter(|request| request.url.path() == route)
        .collect()
}

async fn install_me(server: &MockServer, times: Option<u64>) {
    let mock = Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(me());
    let mock = match times {
        Some(times) => mock.expect(times),
        None => mock,
    };
    mock.mount(server).await;
}

#[tokio::test]
async fn issue_list_resolves_at_me_once_and_rejects_restricted_anonymous_and_missing_users() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    install_me(&server, Some(1)).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .and(query_param("assignee", "alice"))
        .and(query_param("author", "alice"))
        .respond_with(page(json!([issue(1, "mine")])))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(
        &server,
        &home,
        &[
            "--json",
            "issue",
            "list",
            "--assignee",
            "@me",
            "--author",
            "@me",
        ],
    )
    .assert()
    .success();
    let items: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(items[0]["number"], 1);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests_to(&requests, "/api/v1/users/me").len(), 1);

    // Restricted PAT without the user scope: explicit error, no fallback and no
    // request to the issue list that could silently drop the filter.
    let restricted = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code": "FORBIDDEN", "message": "personal access token scope denied"}
        })))
        .expect(1)
        .mount(&restricted)
        .await;
    let denied = ifg(&restricted, &home, &["issue", "list", "--assignee", "@me"])
        .assert()
        .failure()
        .code(4);
    let stderr = String::from_utf8_lossy(&denied.get_output().stderr);
    assert!(stderr.contains("cannot resolve @me"), "{stderr}");
    assert!(stderr.contains("`user` scope"), "{stderr}");
    assert!(stderr.contains("explicit username"), "{stderr}");
    let requests = restricted.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1, "only /users/me was attempted");

    // Anonymous caller (no token at all): fail before any request.
    let anonymous = MockServer::start().await;
    let output = Command::cargo_bin("ifg")
        .unwrap()
        .env("IRONFORGE_URL", anonymous.uri())
        .env_remove("IRONFORGE_PAT")
        .env("XDG_CONFIG_HOME", home.path())
        .args(["-R", "alice/demo", "issue", "list", "--assignee", "@me"])
        .assert()
        .failure()
        .code(4);
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("not authenticated"), "{stderr}");
    assert!(anonymous.received_requests().await.unwrap().is_empty());

    // Missing username keeps the server's 404 and does not query /users/me.
    let missing = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "unknown assignee: ghost"}
        })))
        .expect(1)
        .mount(&missing)
        .await;
    let not_found = ifg(&missing, &home, &["issue", "list", "--assignee", "ghost"])
        .assert()
        .failure()
        .code(8);
    let stderr = String::from_utf8_lossy(&not_found.get_output().stderr);
    assert!(stderr.contains("unknown assignee: ghost"), "{stderr}");
    let requests = missing.received_requests().await.unwrap();
    assert!(requests_to(&requests, "/api/v1/users/me").is_empty());

    // Empty usernames are usage errors, never silently dropped filters.
    let empty_server = MockServer::start().await;
    for args in [
        vec!["issue", "list", "--assignee", "  "],
        vec!["issue", "list", "--author", ""],
        vec!["search", "issues", "x", "--mentions", " "],
        vec!["search", "issues", "x", "--owner", ""],
    ] {
        let out = ifg(&empty_server, &home, &args).assert().failure().code(2);
        assert!(!out.get_output().stderr.is_empty(), "{args:?}");
    }
    assert!(empty_server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn create_edit_and_search_share_one_current_user_lookup_per_invocation() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    // Three invocations, each with two or more @me references: one lookup each.
    install_me(&server, Some(3)).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .and(body_json(json!({
            "title": "assigned", "assignees": ["alice", "bob"]
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "number": 5, "title": "assigned", "assignees": ["alice", "bob"]
        })))
        .expect(1)
        .mount(&server)
        .await;
    ifg(
        &server,
        &home,
        &[
            "--json",
            "issue",
            "create",
            "-t",
            "assigned",
            "--assignee",
            "@me",
            "--assignee",
            "bob",
        ],
    )
    .assert()
    .success();

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(5, "mine")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/issues/5"))
        .and(body_json(json!({
            "assignees": ["alice"],
            "expected_updated_at": "2026-01-01T00:00:00Z"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json({
            let mut response = issue(5, "mine");
            response["assignees"] = json!(["alice"]);
            response["updated_at"] = json!("2026-01-01T00:00:01Z");
            response
        }))
        .expect(1)
        .mount(&server)
        .await;
    let edited = ifg(
        &server,
        &home,
        &["--json", "issue", "edit", "5", "--assignee", "@me"],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&edited.get_output().stdout).unwrap();
    assert_eq!(value["assignees"], json!(["alice"]));

    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("type", "issues"))
        .and(query_param("author", "alice"))
        .and(query_param("assignee", "alice"))
        .and(query_param("mentions", "alice"))
        .and(query_param("participant", "alice"))
        .respond_with(empty_search(Some(vec!["mentions", "participant"])))
        .expect(1)
        .mount(&server)
        .await;
    ifg(
        &server,
        &home,
        &[
            "search",
            "issues",
            "alpha",
            "--author",
            "@me",
            "--assignee",
            "@me",
            "--mentions",
            "@me",
            "--participant",
            "@me",
            "--json",
        ],
    )
    .assert()
    .success();
    let lookups = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == "/api/v1/users/me")
        .count();
    assert_eq!(lookups, 3, "one current-user lookup per invocation");
}

#[tokio::test]
async fn legacy_server_cannot_silently_discard_issue_relationships() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "demo"})))
        .expect(2)
        .mount(&server)
        .await;
    for args in [
        vec!["issue", "create", "-t", "x", "--parent", "1"],
        vec!["issue", "edit", "1", "--title", "x", "--remove-parent"],
    ] {
        let out = ifg(&server, &home, &args).assert().failure();
        assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("relationship writes"));
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn issue_create_and_edit_relationships_shortcuts_and_conflicts() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec![
            "issue", "create", "-t", "x", "--parent", "1", "--child", "1",
        ],
        vec![
            "issue",
            "create",
            "-t",
            "x",
            "--blocks",
            "2",
            "--blocked-by",
            "2",
        ],
        vec!["issue", "create", "-t", "x", "--child", "1", "--child", "1"],
        vec!["issue", "edit", "1", "2", "--parent", "1"],
        vec!["issue", "edit", "1", "--parent", "2", "--remove-parent"],
        vec!["issue", "edit", "1", "--add-child", "1"],
        vec![
            "issue",
            "edit",
            "1",
            "--add-child",
            "2",
            "--remove-child",
            "2",
        ],
    ] {
        let out = ifg(&server, &home, &args).assert().failure().code(2);
        let stderr = String::from_utf8_lossy(&out.get_output().stderr);
        assert!(!stderr.trim().is_empty(), "usage error for {args:?}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"supports_issue_relation_writes":true})),
        )
        .expect(2)
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .and(body_json(json!({
            "title": "child",
            "parent": 1,
            "children": [2, 3],
            "blocks": [4],
            "blocked_by": [5]
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(issue(6, "child")))
        .expect(1)
        .mount(&server)
        .await;
    let created = ifg(
        &server,
        &home,
        &[
            "--json",
            "issue",
            "create",
            "-t",
            "child",
            "--parent",
            "1",
            "--child",
            "2",
            "--child",
            "3",
            "--blocks",
            "4",
            "--blocked-by",
            "5",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&created.get_output().stdout).unwrap();
    assert_eq!(value["number"], 6);

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(1, "one")))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/issues/1"))
        .and(body_json(json!({
            "title": "renamed",
            "parent": 7,
            "add_children": [8],
            "remove_children": [9],
            "add_blocked_by": [10],
            "remove_blocked_by": [11],
            "add_blocks": [12],
            "remove_blocks": [13],
            "expected_updated_at": "2026-01-01T00:00:00Z"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json({
            let mut response = issue(1, "renamed");
            response["updated_at"] = json!("2026-01-01T00:00:01Z");
            response
        }))
        .expect(1)
        .mount(&server)
        .await;
    ifg(
        &server,
        &home,
        &[
            "--json",
            "issue",
            "edit",
            "1",
            "--title",
            "renamed",
            "--parent",
            "7",
            "--add-child",
            "8",
            "--remove-child",
            "9",
            "--add-blocked-by",
            "10",
            "--remove-blocked-by",
            "11",
            "--add-blocks",
            "12",
            "--remove-blocks",
            "13",
        ],
    )
    .assert()
    .success();

    // Dry-run plans relationship changes without PATCH.
    let preview = ifg(
        &server,
        &home,
        &[
            "--json",
            "issue",
            "edit",
            "1",
            "--remove-parent",
            "--add-child",
            "4",
            "--dry-run",
        ],
    )
    .assert()
    .success();
    let items: Value = serde_json::from_slice(&preview.get_output().stdout).unwrap();
    assert_eq!(items[0]["changes"]["parent"], Value::Null);
    assert_eq!(items[0]["changes"]["add_children"], json!([4]));
    assert_eq!(items[0]["dry_run"], true);
}

#[tokio::test]
async fn issue_templates_are_discovered_selected_and_old_servers_are_reported() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issue_templates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "name": "bug-report",
            "title": "Bug report",
            "about": "Something is broken",
            "labels": ["bug"],
            "assignees": ["bob"],
            "ref": "main",
            "content": "### Steps\n",
            "file_name": ".github/ISSUE_TEMPLATE/bug-report.md",
            "future_field": {"kept": true}
        }])))
        .mount(&server)
        .await;
    let listed = ifg(&server, &home, &["--json", "issue", "template", "list"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&listed.get_output().stdout).unwrap();
    assert_eq!(value[0]["future_field"]["kept"], true);
    let human = ifg(&server, &home, &["issue", "template", "list"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&human.get_output().stdout);
    assert!(text.contains("bug-report"), "{text}");

    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .and(body_json(json!({
            "title": "Bug report", "body": "### Steps\n",
            "labels": ["bug"], "assignees": ["bob"]
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(issue(8, "Bug report")))
        .expect(1)
        .mount(&server)
        .await;
    ifg(
        &server,
        &home,
        &[
            "--json",
            "issue",
            "create",
            "--issue-template",
            "bug-report",
        ],
    )
    .assert()
    .success();

    // Unknown template lists available names before creating anything.
    let missing = ifg(
        &server,
        &home,
        &["issue", "create", "--issue-template", "nope"],
    )
    .assert()
    .failure()
    .code(8);
    assert!(String::from_utf8_lossy(&missing.get_output().stderr).contains("bug-report"));

    // Old servers answering 404 are named explicitly.
    let old = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issue_templates"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "not found"}
        })))
        .mount(&old)
        .await;
    let unsupported = ifg(&old, &home, &["issue", "template", "list"])
        .assert()
        .failure()
        .code(8);
    assert!(String::from_utf8_lossy(&unsupported.get_output().stderr)
        .contains("server does not support"));
}

#[tokio::test]
async fn issue_create_attachments_report_success_incomplete_and_recovery() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let first = home.path().join("one.txt");
    let second = home.path().join("two.txt");
    std::fs::write(&first, b"first file").unwrap();
    std::fs::write(&second, b"second file").unwrap();

    // Local validation rejects every bad attachment before the write.
    let bad = home.path().join("payload.exe");
    std::fs::write(&bad, b"bad").unwrap();
    for (file, code) in [
        (bad.to_str().unwrap(), 2),
        (home.path().join("missing.txt").to_str().unwrap(), 8),
    ] {
        ifg(
            &server,
            &home,
            &["issue", "create", "-t", "x", "--attach", file],
        )
        .assert()
        .failure()
        .code(code);
    }
    // Multi-step writes refuse an idempotency key before any request.
    let keyed = ifg(
        &server,
        &home,
        &[
            "--idempotency-key",
            "attach-key",
            "issue",
            "create",
            "-t",
            "x",
            "--attach",
            first.to_str().unwrap(),
        ],
    )
    .assert()
    .failure()
    .code(2);
    assert!(
        String::from_utf8_lossy(&keyed.get_output().stderr).contains("omit the idempotency key")
    );
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .and(body_json(json!({"title": "with files"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(issue(5, "with files")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/5/assets"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 31, "uuid": "u-31", "name": "one.txt", "size": 10,
            "content_type": "text/plain", "download_count": 0,
            "created_at": "2026-01-01T00:00:00Z",
            "browser_download_url": "/api/v1/repos/alice/demo/issues/5/assets/31"
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/5/assets"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "error": {"code": "INTERNAL", "message": "storage down"}
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let out = ifg(
        &server,
        &home,
        &[
            "--json",
            "issue",
            "create",
            "-t",
            "with files",
            "--attach",
            first.to_str().unwrap(),
            "--attach",
            second.to_str().unwrap(),
        ],
    )
    .assert()
    .failure()
    .code(1);
    let report: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["partial"], true);
    assert_eq!(report["issue"]["number"], 5);
    assert_eq!(report["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(report["attachments"][0]["id"], 31);
    assert_eq!(report["completed"], json!(["issue", "attachment:one.txt"]));
    assert_eq!(report["incomplete"].as_array().unwrap().len(), 1);
    assert_eq!(report["incomplete"][0]["name"], "two.txt");
    assert_eq!(report["incomplete"][0]["error"]["kind"], "server");
    assert!(report["recovery"][0]
        .as_str()
        .unwrap()
        .contains("issue attachment upload 5"));
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    let last = stderr.lines().last().unwrap();
    let error: Value = serde_json::from_str(last).unwrap();
    assert_eq!(error["error"]["kind"], "other");
    // Multipart bodies carried the validated filenames and contents.
    let uploads: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|request| request.url.path().ends_with("/assets"))
        .collect();
    assert_eq!(uploads.len(), 2);
    let body = String::from_utf8_lossy(&uploads[0].body);
    assert!(body.contains("filename=\"one.txt\""), "{body}");
    assert!(body.contains("first file"), "{body}");
    let body = String::from_utf8_lossy(&uploads[1].body);
    assert!(body.contains("filename=\"two.txt\""), "{body}");

    // All-success report keeps the same explicit shape and exits zero.
    let ok_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(issue(6, "ok")))
        .expect(1)
        .mount(&ok_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/6/assets"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 32, "uuid": "u-32", "name": "one.txt", "size": 10,
            "content_type": "text/plain", "download_count": 0,
            "created_at": "2026-01-01T00:00:00Z",
            "browser_download_url": "/api/v1/repos/alice/demo/issues/6/assets/32"
        })))
        .expect(1)
        .mount(&ok_server)
        .await;
    let out = ifg(
        &ok_server,
        &home,
        &[
            "--json",
            "issue",
            "create",
            "-t",
            "ok",
            "--attach",
            first.to_str().unwrap(),
        ],
    )
    .assert()
    .success();
    let report: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["partial"], false);
    assert_eq!(report["incomplete"], json!([]));
    assert_eq!(report["completed"], json!(["issue", "attachment:one.txt"]));
}

#[tokio::test]
async fn comment_create_if_none_edit_last_and_comment_attachments() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let file = home.path().join("note.txt");
    std::fs::write(&file, b"note body").unwrap();

    for args in [
        vec!["issue", "comment", "3", "--create-if-none", "-b", "x"],
        vec![
            "issue",
            "comment",
            "3",
            "--delete-last",
            "--attach",
            file.to_str().unwrap(),
            "--yes",
        ],
    ] {
        ifg(&server, &home, &args).assert().failure().code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    // No own comment yet: --edit-last without --create-if-none fails 404/8.
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(me())
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/3/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 4, "issue_id": 1, "author_id": 99, "body": "other"}
        ])))
        .mount(&server)
        .await;
    let missing = ifg(
        &server,
        &home,
        &["issue", "comment", "3", "--edit-last", "-b", "new text"],
    )
    .assert()
    .failure()
    .code(8);
    assert!(String::from_utf8_lossy(&missing.get_output().stderr)
        .contains("no comment by alice on alice/demo#3"));

    // With --create-if-none it creates a new comment instead.
    let created_server = MockServer::start().await;
    install_me(&created_server, Some(1)).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/3/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(&created_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/3/comments"))
        .and(body_json(json!({"body": "first own comment"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 9, "issue_id": 3, "author_id": 10, "body": "first own comment",
            "author": "alice", "created_at": "2026-01-01T00:00:00Z"
        })))
        .expect(1)
        .mount(&created_server)
        .await;
    let created = ifg(
        &created_server,
        &home,
        &[
            "--json",
            "issue",
            "comment",
            "3",
            "--edit-last",
            "--create-if-none",
            "-b",
            "first own comment",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&created.get_output().stdout).unwrap();
    assert_eq!(value["id"], 9);
    assert!(requests_to(
        &created_server.received_requests().await.unwrap(),
        "/api/v1/repos/alice/demo/issues/comments/9"
    )
    .is_empty());

    // Comment attachment upload targets /issues/comments/{id}/assets and
    // reports partial failures.
    let attach_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/3/comments"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 12, "issue_id": 3, "author_id": 10, "body": "with note",
            "author": "alice", "created_at": "2026-01-01T00:00:00Z"
        })))
        .expect(1)
        .mount(&attach_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/comments/12/assets"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "error": {"code": "INTERNAL", "message": "upload refused"}
        })))
        .expect(1)
        .mount(&attach_server)
        .await;
    let out = ifg(
        &attach_server,
        &home,
        &[
            "--json",
            "issue",
            "comment",
            "3",
            "-b",
            "with note",
            "--attach",
            file.to_str().unwrap(),
        ],
    )
    .assert()
    .failure()
    .code(1);
    let report: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(report["action"], "created");
    assert_eq!(report["comment"]["id"], 12);
    assert_eq!(report["completed"], json!(["comment:created"]));
    assert_eq!(report["incomplete"][0]["name"], "note.txt");
    assert!(report["recovery"][0]
        .as_str()
        .unwrap()
        .contains("issue attachment upload 12"));
    assert!(report["recovery"][0]
        .as_str()
        .unwrap()
        .contains("--comment"));

    // `issue attachment list --comment` reads comment attachments.
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/comments/12/assets"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "id": 31, "uuid": "u-31", "name": "note.txt", "size": 9,
            "content_type": "text/plain", "download_count": 0,
            "created_at": "2026-01-01T00:00:00Z",
            "browser_download_url": "/api/v1/repos/alice/demo/issues/comments/12/assets/31"
        }])))
        .expect(1)
        .mount(&server)
        .await;
    let listed = ifg(
        &server,
        &home,
        &["issue", "attachment", "list", "12", "--comment"],
    )
    .assert()
    .success();
    assert!(String::from_utf8_lossy(&listed.get_output().stdout).contains("note.txt"));
}

#[tokio::test]
async fn search_new_filters_are_sent_and_legacy_servers_are_detected() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    install_me(&server, Some(1)).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("type", "issues"))
        .and(query_param("q", "needle"))
        .and(query_param("milestone", "v1"))
        .and(query_param("mentions", "alice"))
        .and(query_param("participant", "bob"))
        .and(query_param("archived", "true"))
        .and(query_param("owner", "acme"))
        .respond_with(empty_search(Some(vec![
            "milestone",
            "mentions",
            "participant",
            "archived",
            "owner",
        ])))
        .mount(&server)
        .await;
    ifg(
        &server,
        &home,
        &[
            "search",
            "issues",
            "needle",
            "--milestone",
            "v1",
            "--mentions",
            "@me",
            "--participant",
            "bob",
            "--archived",
            "--owner",
            "acme",
            "--owner",
            "beta",
            "--json",
        ],
    )
    .assert()
    .success();
    let request = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|request| request.url.path() == "/api/v1/search")
        .unwrap();
    let owners: Vec<String> = request
        .url
        .query_pairs()
        .filter(|(key, _)| key == "owner")
        .map(|(_, value)| value.into_owned())
        .collect();
    assert_eq!(owners, vec!["acme".to_string(), "beta".to_string()]);

    // Old server ignoring the new conditions: no empty success, explicit failure.
    let old = MockServer::start().await;
    install_me(&old, None).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{"title": "unfiltered"}], "total": 1
        })))
        .mount(&old)
        .await;
    for (args, flag) in [
        (
            vec!["search", "issues", "x", "--milestone", "v1", "--json"],
            "--milestone",
        ),
        (
            vec!["search", "issues", "x", "--mentions", "@me", "--json"],
            "--mentions",
        ),
        (
            vec!["search", "issues", "x", "--participant", "@me", "--json"],
            "--participant",
        ),
        (
            vec!["search", "issues", "x", "--archived", "--json"],
            "--archived",
        ),
        (
            vec!["search", "issues", "x", "--owner", "acme", "--json"],
            "--owner",
        ),
    ] {
        let out = ifg(&old, &home, &args).assert().failure().stdout("");
        let stderr = String::from_utf8_lossy(&out.get_output().stderr);
        assert!(stderr.contains("did not confirm"), "{stderr}");
        assert!(stderr.contains(flag), "{stderr}");
    }
}

#[tokio::test]
async fn search_json_compat_items_jsonl_fields_and_legacy_envelope() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let results = json!([
        {"result_type": "issue", "id": 1, "number": 1, "title": "One",
         "user": {"login": "alice", "meta": {"team": "core"}}},
        {"result_type": "issue", "id": 2, "number": 2, "title": "Two"}
    ]);
    let envelope = json!({
        "results": results, "total": 2, "page": 1, "per_page": 30,
        "future_envelope": {"kept": true}
    });
    let server = Arc::new(server);
    for _ in 0..12 {
        Mock::given(method("GET"))
            .and(path("/api/v1/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(envelope.clone()))
            .mount(&server)
            .await;
    }

    // --json keeps the paginated envelope unchanged.
    let out = ifg(&server, &home, &["search", "issues", "alpha", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["future_envelope"]["kept"], true);
    assert_eq!(value["total"], 2);
    assert_eq!(value["results"][0]["title"], "One");
    // Without --items, --fields projects the envelope object as before.
    let projected = ifg(
        &server,
        &home,
        &[
            "search",
            "issues",
            "alpha",
            "--json",
            "--fields",
            "total,missing",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&projected.get_output().stdout).unwrap();
    assert_eq!(value, json!({"total": 2, "missing": null}));
    // With --items, --fields projects each result and missing paths are null.
    let item_projected = ifg(
        &server,
        &home,
        &[
            "search",
            "issues",
            "alpha",
            "--items",
            "--fields",
            "title,missing",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&item_projected.get_output().stdout).unwrap();
    assert_eq!(
        value,
        json!([
            {"title": "One", "missing": null},
            {"title": "Two", "missing": null}
        ])
    );

    // --jsonl without --items still prints the envelope as one line.
    let envelope_line = ifg(&server, &home, &["search", "issues", "alpha", "--jsonl"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&envelope_line.get_output().stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "{text}");
    let parsed: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(parsed["results"].as_array().unwrap().len(), 2);
    assert!(parsed.get("future_envelope").is_some());

    // Explicit per-item mode: array, nested projection, JSONL and empty set.
    let items = ifg(
        &server,
        &home,
        &[
            "search",
            "issues",
            "alpha",
            "--items",
            "--fields",
            "number,user.login,user.meta.team,absent.path",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&items.get_output().stdout).unwrap();
    assert_eq!(
        value,
        json!([
            {"number": 1, "user": {"login": "alice", "meta": {"team": "core"}}, "absent": {"path": null}},
            {"number": 2, "user": {"login": null, "meta": {"team": null}}, "absent": {"path": null}}
        ])
    );
    let jsonl = ifg(
        &server,
        &home,
        &[
            "search",
            "issues",
            "alpha",
            "--items",
            "--jsonl",
            "--fields",
            "number,user.login",
        ],
    )
    .assert()
    .success();
    let text = String::from_utf8_lossy(&jsonl.get_output().stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(lines[0], r#"{"number":1,"user":{"login":"alice"}}"#);
    assert_eq!(lines[1], r#"{"number":2,"user":{"login":null}}"#);

    // Strict validation fails before writing stdout.
    let strict = ifg(
        &server,
        &home,
        &[
            "search",
            "issues",
            "alpha",
            "--items",
            "--fields",
            "number,absent.path",
            "--strict-fields",
        ],
    )
    .assert()
    .failure()
    .code(1)
    .stdout("");
    let stderr = String::from_utf8_lossy(&strict.get_output().stderr);
    assert!(stderr.contains("missing field(s)"), "{stderr}");
    assert!(stderr.contains("absent.path"), "{stderr}");
    let last = stderr.lines().last().unwrap();
    let error: Value = serde_json::from_str(last).unwrap();
    assert_eq!(error["error"]["kind"], "other");

    // Field discovery via --list-fields and --fields ?.
    let listed = ifg(
        &server,
        &home,
        &["search", "issues", "alpha", "--items", "--list-fields"],
    )
    .assert()
    .success();
    let paths: Vec<String> = serde_json::from_slice::<Value>(&listed.get_output().stdout)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_string())
        .collect();
    assert!(paths.contains(&"number".to_string()), "{paths:?}");
    assert!(paths.contains(&"user.login".to_string()), "{paths:?}");
    assert!(paths.contains(&"user.meta.team".to_string()), "{paths:?}");
    let question = ifg(
        &server,
        &home,
        &["search", "issues", "alpha", "--items", "--fields", "?"],
    )
    .assert()
    .success();
    let discovered: Value = serde_json::from_slice(&question.get_output().stdout).unwrap();
    assert!(discovered
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "user.login"));
    let jsonl_paths = ifg(
        &server,
        &home,
        &[
            "search",
            "issues",
            "alpha",
            "--items",
            "--list-fields",
            "--jsonl",
        ],
    )
    .assert()
    .success();
    assert!(String::from_utf8_lossy(&jsonl_paths.get_output().stdout)
        .lines()
        .any(|l| l == "\"user.login\""));

    // Empty results under --items --jsonl print zero bytes.
    let empty_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .respond_with(empty_search(None))
        .mount(&empty_server)
        .await;
    let empty = ifg(
        &empty_server,
        &home,
        &["search", "issues", "nothing", "--items", "--jsonl"],
    )
    .assert()
    .success();
    assert!(empty.get_output().stdout.is_empty());
    let empty_json = ifg(
        &empty_server,
        &home,
        &["search", "issues", "nothing", "--items", "--json"],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&empty_json.get_output().stdout).unwrap();
    assert_eq!(value, json!([]));

    // Bad output combinations fail before any request.
    for args in [
        vec!["--strict-fields", "issue", "list"],
        vec!["--list-fields", "--fields", "number", "issue", "list"],
        vec!["--list-fields", "--strict-fields", "issue", "list"],
        vec!["-R", "alice/demo", "pr", "list", "--items", "--json"],
        vec!["search", "code", "x", "--items", "--json"],
    ] {
        ifg(&server, &home, &args).assert().failure().code(2);
    }
    // jq over the per-item array when jq is available.
    if std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        let filtered = ifg(
            &server,
            &home,
            &[
                "search",
                "issues",
                "alpha",
                "--items",
                "--fields",
                "number",
                "--jq",
                "map(.number)",
            ],
        )
        .assert()
        .success();
        let value: Value = serde_json::from_slice(&filtered.get_output().stdout).unwrap();
        assert_eq!(value, json!([1, 2]));
    }
}

#[tokio::test]
async fn closed_stdout_pipe_is_a_normal_exit_for_jsonl() {
    let server = Arc::new(MockServer::start().await);
    let home = TempDir::new().unwrap();
    let results: Vec<Value> = (0..50)
        .map(|i| json!({"result_type": "issue", "id": i, "number": i, "title": format!("t{i}")}))
        .collect();
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": results, "total": 50, "page": 1, "per_page": 50
        })))
        .mount(&server)
        .await;
    let url = server.uri().to_string();
    let dir = home.path().to_path_buf();
    let status = tokio::task::spawn_blocking(move || {
        let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("ifg"))
            .env("IRONFORGE_URL", &url)
            .env("IRONFORGE_PAT", "ifp_test")
            .env("XDG_CONFIG_HOME", &dir)
            .args([
                "search",
                "issues",
                "alpha",
                "--items",
                "--jsonl",
                "--fields",
                "number,title",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        child.wait().unwrap()
    })
    .await
    .unwrap();
    assert!(
        status.success(),
        "closed stdout pipe must exit 0: {status:?}"
    );
}
