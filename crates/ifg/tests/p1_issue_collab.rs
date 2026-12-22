//! P1 group C CLI tests: issue create/edit/comment, attachments and label clone.
//! Kept in a group-named file for independent integration.

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

fn issue(number: i64, title: &str, labels: &str, assignees: Value, updated_at: &str) -> Value {
    json!({
        "id": number, "repo_id": 1, "number": number, "title": title,
        "body": null, "state": "open", "author_id": 1, "labels": labels,
        "author": "alice", "assignees": assignees,
        "updated_at": updated_at, "created_at": "2026-01-01T00:00:00Z"
    })
}

#[tokio::test]
async fn issue_create_resolves_assignees_at_me_and_milestone() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(me())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/milestones"))
        .respond_with(page(json!([{"id": 7, "repo_id": 1, "title": "M1"}])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .and(body_json(json!({
            "title": "new issue",
            "labels": ["bug"],
            "assignees": ["bob", "alice"],
            "milestone_id": 7
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 5, "number": 5, "title": "new issue", "labels": "[\"bug\"]",
            "assignees": ["bob", "alice"], "milestone_title": "M1"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let output = ifg(
        &server,
        &home,
        &[
            "--json",
            "issue",
            "create",
            "-t",
            "new issue",
            "--label",
            "bug",
            "--assignee",
            "bob",
            "--assignee",
            "@me",
            "--milestone",
            "M1",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["assignees"], json!(["bob", "alice"]));
}

#[tokio::test]
async fn issue_create_rejects_duplicate_assignees_and_cross_repo_milestone_before_write() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(me())
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/milestones"))
        .respond_with(page(json!([{"id": 7, "repo_id": 1, "title": "M1"}])))
        .mount(&server)
        .await;

    let duplicate = ifg(
        &server,
        &home,
        &[
            "issue",
            "create",
            "-t",
            "t",
            "--assignee",
            "@me",
            "--assignee",
            "alice",
        ],
    )
    .assert()
    .failure()
    .code(2);
    let stderr = String::from_utf8_lossy(&duplicate.get_output().stderr);
    assert!(stderr.contains("duplicate assignee 'alice'"), "{stderr}");

    let milestone = ifg(
        &server,
        &home,
        &["issue", "create", "-t", "t", "--milestone", "999"],
    )
    .assert()
    .failure()
    .code(2);
    let stderr = String::from_utf8_lossy(&milestone.get_output().stderr);
    assert!(stderr.contains("no milestone '999'"), "{stderr}");

    let requests = server.received_requests().await.unwrap();
    assert!(
        requests.iter().all(|req| req.method != "POST"),
        "no POST must be sent"
    );
}

#[tokio::test]
async fn issue_edit_rejects_conflicting_flags_before_any_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec!["issue", "edit", "1", "--label", "a", "--add-label", "b"],
        vec![
            "issue",
            "edit",
            "1",
            "--add-label",
            "x",
            "--remove-label",
            "x",
        ],
        vec![
            "issue",
            "edit",
            "1",
            "--assignee",
            "bob",
            "--clear-assignees",
        ],
        vec![
            "issue",
            "edit",
            "1",
            "--milestone",
            "M1",
            "--remove-milestone",
        ],
        vec!["issue", "edit", "1", "1", "--title", "x"],
    ] {
        let output = ifg(&server, &home, &args).assert().failure().code(2);
        let stderr = String::from_utf8_lossy(&output.get_output().stderr);
        assert!(!stderr.is_empty(), "usage error expected for {args:?}");
    }
    let key = ifg(
        &server,
        &home,
        &[
            "--idempotency-key",
            "batch-1",
            "issue",
            "edit",
            "1",
            "2",
            "--title",
            "x",
        ],
    )
    .assert()
    .failure()
    .code(2);
    assert!(String::from_utf8_lossy(&key.get_output().stderr).contains("omit the idempotency key"));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn issue_edit_dry_run_and_batch_partial_failure_are_reported_per_item() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(
            1,
            "one",
            "[\"old\"]",
            json!([]),
            "2026-01-01T00:00:01Z",
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(
            2,
            "two",
            "[\"old\"]",
            json!([]),
            "2026-01-01T00:00:02Z",
        )))
        .mount(&server)
        .await;

    // Dry-run preview writes nothing and reports the resulting label set.
    let preview = ifg(
        &server,
        &home,
        &[
            "--json",
            "issue",
            "edit",
            "1",
            "2",
            "--add-label",
            "bug",
            "--remove-label",
            "old",
            "--dry-run",
        ],
    )
    .assert()
    .success();
    let items: Value = serde_json::from_slice(&preview.get_output().stdout).unwrap();
    assert_eq!(items.as_array().map(Vec::len), Some(2));
    assert_eq!(items[0]["dry_run"], true);
    assert_eq!(items[0]["changes"]["labels"], json!(["bug"]));
    assert_eq!(items[1]["changes"]["labels"], json!(["bug"]));
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.method != "PATCH"));

    let server2 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(
            1,
            "one",
            "[]",
            json!([]),
            "2026-01-01T00:00:01Z",
        )))
        .mount(&server2)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(
            2,
            "two",
            "[]",
            json!([]),
            "2026-01-01T00:00:02Z",
        )))
        .mount(&server2)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/issues/1"))
        .and(body_json(json!({
            "add_labels": ["bug"],
            "expected_updated_at": "2026-01-01T00:00:01Z"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(
            1,
            "one",
            "[\"bug\"]",
            json!([]),
            "2026-01-01T00:00:03Z",
        )))
        .expect(1)
        .mount(&server2)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/issues/2"))
        .and(body_json(json!({
            "add_labels": ["bug"],
            "expected_updated_at": "2026-01-01T00:00:02Z"
        })))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "error": {"code": "VERSION_CONFLICT", "message": "issue was modified concurrently; reload and retry"}
        })))
        .expect(1)
        .mount(&server2)
        .await;
    let batch = ifg(
        &server2,
        &home,
        &["--json", "issue", "edit", "1", "2", "--add-label", "bug"],
    )
    .assert()
    .failure()
    .code(1);
    let items: Value = serde_json::from_slice(&batch.get_output().stdout).unwrap();
    assert_eq!(items[0]["ok"], true);
    assert_eq!(items[0]["issue"]["number"], 1);
    assert_eq!(items[1]["ok"], false);
    assert_eq!(items[1]["error"]["http_status"], 409);
    let stderr = String::from_utf8_lossy(&batch.get_output().stderr);
    assert!(stderr.contains("1 of 2 issue(s) failed"), "{stderr}");
}

#[tokio::test]
async fn single_issue_edit_keeps_raw_json_and_human_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(
            1,
            "old",
            "[]",
            json!([]),
            "2026-01-01T00:00:01Z",
        )))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/issues/1"))
        .and(body_json(json!({
            "title": "new",
            "expected_updated_at": "2026-01-01T00:00:01Z"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(
            1,
            "new",
            "[]",
            json!([]),
            "2026-01-01T00:00:02Z",
        )))
        .expect(2)
        .mount(&server)
        .await;
    let json_out = ifg(
        &server,
        &home,
        &["--json", "issue", "edit", "1", "--title", "new"],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&json_out.get_output().stdout).unwrap();
    assert_eq!(value["title"], "new");
    assert!(value.is_object(), "single edit keeps the raw issue object");

    let human = ifg(&server, &home, &["issue", "edit", "1", "--title", "new"])
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&human.get_output().stdout).trim(),
        "Updated alice/demo#1."
    );
}

#[tokio::test]
async fn comment_body_file_stdin_edit_last_and_delete_last_target_own_comment() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(me())
        .mount(&server)
        .await;
    let comments = json!([
        {"id": 5, "issue_id": 1, "author_id": 10, "body": "own old"},
        {"id": 6, "issue_id": 1, "author_id": 99, "body": "other"},
        {"id": 7, "issue_id": 1, "author_id": 10, "body": "own latest"},
        {"id": 8, "issue_id": 1, "author_id": 99, "body": "other last"}
    ]);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/3/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(comments))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/3/comments"))
        .and(body_json(json!({"body": "from stdin\n"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 9, "issue_id": 3, "author_id": 10, "body": "from stdin\n",
            "author": "alice", "created_at": "2026-01-01T00:00:00Z"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/issues/comments/7"))
        .and(body_json(json!({"body": "edited text"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 7, "issue_id": 3, "author_id": 10, "body": "edited text",
            "author": "alice", "created_at": "2026-01-01T00:00:00Z"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/issues/comments/7"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let created = ifg(
        &server,
        &home,
        &["issue", "comment", "3", "--body-file", "-"],
    )
    .write_stdin("from stdin\n")
    .assert()
    .success();
    assert_eq!(
        String::from_utf8_lossy(&created.get_output().stdout).trim(),
        "Commented on alice/demo#3."
    );

    let edited = ifg(
        &server,
        &home,
        &["issue", "comment", "3", "--edit-last", "-b", "edited text"],
    )
    .assert()
    .success();
    assert_eq!(
        String::from_utf8_lossy(&edited.get_output().stdout).trim(),
        "Updated comment 7 on alice/demo#3."
    );

    // Without --yes on a non-interactive stdin the delete aborts before DELETE.
    let refused = ifg(&server, &home, &["issue", "comment", "3", "--delete-last"])
        .assert()
        .failure()
        .code(2);
    assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains("--yes"));

    let deleted = ifg(
        &server,
        &home,
        &["--json", "issue", "comment", "3", "--delete-last", "--yes"],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&deleted.get_output().stdout).unwrap();
    assert_eq!(value, json!({"deleted": true, "id": 7}));
}

#[tokio::test]
async fn comment_edit_last_errors_when_no_own_comment_and_rejects_conflicts() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec![
            "issue",
            "comment",
            "3",
            "--edit-last",
            "--delete-last",
            "-b",
            "x",
        ],
        vec!["issue", "comment", "3", "--edit-last"],
        vec!["issue", "comment", "3", "--delete-last", "-b", "x"],
        vec!["issue", "comment", "3"],
        vec!["issue", "comment", "3", "-b", "x", "--body-file", "f"],
    ] {
        ifg(&server, &home, &args).assert().failure().code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(me())
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/3/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 6, "issue_id": 1, "author_id": 99, "body": "other"}
        ])))
        .mount(&server)
        .await;
    let missing = ifg(
        &server,
        &home,
        &["issue", "comment", "3", "--delete-last", "--yes"],
    )
    .assert()
    .failure()
    .code(8);
    assert!(String::from_utf8_lossy(&missing.get_output().stderr)
        .contains("no comment by alice on alice/demo#3"));
}

fn attachment_json(name: &str) -> Value {
    json!({
        "id": 9, "uuid": "u-9", "name": name, "size": 5,
        "content_type": "text/plain", "download_count": 0,
        "created_at": "2026-01-01T00:00:00Z",
        "browser_download_url": "/api/v1/repos/alice/demo/issues/5/assets/9"
    })
}

#[tokio::test]
async fn attachment_upload_sends_idempotency_key_and_validates_locally() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let file = home.path().join("evidence.txt");
    std::fs::write(&file, b"hello").unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/5/assets"))
        .and(header("Idempotency-Key", "asset-1"))
        .respond_with(ResponseTemplate::new(201).set_body_json(attachment_json("evidence.txt")))
        .expect(1)
        .mount(&server)
        .await;
    let output = ifg(
        &server,
        &home,
        &[
            "--idempotency-key",
            "asset-1",
            "issue",
            "attachment",
            "upload",
            "5",
            file.to_str().unwrap(),
        ],
    )
    .assert()
    .success();
    assert_eq!(
        String::from_utf8_lossy(&output.get_output().stdout).trim(),
        "Uploaded evidence.txt (id 9, 5 bytes, text/plain)"
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let body = String::from_utf8_lossy(&requests[0].body);
    assert!(body.contains("name=\"attachment\""), "{body}");
    assert!(body.contains("filename=\"evidence.txt\""), "{body}");
    assert!(body.contains("hello"), "{body}");

    let server2 = MockServer::start().await;
    let bad_ext = home.path().join("payload.exe");
    std::fs::write(&bad_ext, b"x").unwrap();
    let empty = home.path().join("empty.txt");
    std::fs::write(&empty, b"").unwrap();
    for target in [bad_ext.to_str().unwrap(), empty.to_str().unwrap()] {
        let result = ifg(
            &server2,
            &home,
            &["issue", "attachment", "upload", "5", target],
        )
        .assert()
        .failure();
        let code = result.get_output().status.code();
        assert!(code == Some(2) || code == Some(1));
    }
    assert!(server2.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn attachment_list_view_and_download_path_conflicts() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/5/assets"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([attachment_json("evidence.txt")])),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/5/assets/9"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"hello".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let listed = ifg(&server, &home, &["issue", "attachment", "list", "5"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&listed.get_output().stdout).contains("evidence.txt"));

    let viewed = ifg(
        &server,
        &home,
        &["--json", "issue", "attachment", "view", "5", "9"],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&viewed.get_output().stdout).unwrap();
    assert_eq!(value["name"], "evidence.txt");

    let out_dir = TempDir::new().unwrap();
    let dest = out_dir.path().join("out.txt");
    std::fs::write(&dest, b"old").unwrap();
    let conflict = ifg(
        &server,
        &home,
        &[
            "issue",
            "attachment",
            "download",
            "5",
            "9",
            "-o",
            dest.to_str().unwrap(),
        ],
    )
    .assert()
    .failure()
    .code(2);
    assert!(String::from_utf8_lossy(&conflict.get_output().stderr).contains("--clobber"));

    let downloaded = ifg(
        &server,
        &home,
        &[
            "issue",
            "attachment",
            "download",
            "5",
            "9",
            "-o",
            dest.to_str().unwrap(),
            "--clobber",
        ],
    )
    .assert()
    .success();
    assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
    assert!(String::from_utf8_lossy(&downloaded.get_output().stdout).contains("Downloaded"));
    let requests = server.received_requests().await.unwrap();
    let downloads = requests
        .iter()
        .filter(|req| req.url.path() == "/api/v1/repos/alice/demo/issues/5/assets/9")
        .count();
    assert_eq!(downloads, 1, "conflict must fail before downloading");
}

#[tokio::test]
async fn attachment_download_refuses_unsafe_server_filename_and_pr_target_works() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/5/assets"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([attachment_json("../evil.txt")])),
        )
        .mount(&server)
        .await;
    let bad = ifg(
        &server,
        &home,
        &["issue", "attachment", "download", "5", "9"],
    )
    .assert()
    .failure();
    assert!(
        String::from_utf8_lossy(&bad.get_output().stderr).contains("unsafe attachment filename")
    );

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/4/assets"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([attachment_json("evidence.txt")])),
        )
        .mount(&server)
        .await;
    let pr = ifg(&server, &home, &["pr", "attachment", "list", "4"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&pr.get_output().stdout).contains("evidence.txt"));
}

#[tokio::test]
async fn label_clone_skips_conflicts_and_overwrite_updates_or_dry_runs() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/other/src/labels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 1, "repo_id": 2, "name": "keep", "color": "a52648", "description": "d1"},
            {"id": 2, "repo_id": 2, "name": "new", "color": "112233"}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/labels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 5, "repo_id": 1, "name": "keep", "color": "000000", "description": "old"}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/labels"))
        .and(body_json(json!({"name": "new", "color": "112233"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 6, "repo_id": 1, "name": "new", "color": "112233"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let output = ifg(&server, &home, &["label", "clone", "other/src"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(
        stdout.contains("Skipped existing label 'keep' (exists)"),
        "{stdout}"
    );
    assert!(stdout.contains("Created label 'new'"), "{stdout}");
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|req| req.method != "PATCH"),
        "default clone never overwrites"
    );

    let server2 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/other/src/labels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 1, "repo_id": 2, "name": "keep", "color": "a52648", "description": "d1"}
        ])))
        .mount(&server2)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/labels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 5, "repo_id": 1, "name": "keep", "color": "000000", "description": "old"}
        ])))
        .mount(&server2)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/labels/5"))
        .and(body_json(json!({"color": "a52648", "description": "d1"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 5, "repo_id": 1, "name": "keep", "color": "a52648", "description": "d1"
        })))
        .expect(1)
        .mount(&server2)
        .await;
    let dry = ifg(
        &server2,
        &home,
        &["label", "clone", "other/src", "--overwrite", "--dry-run"],
    )
    .assert()
    .success();
    assert!(String::from_utf8_lossy(&dry.get_output().stdout).contains("Would update label 'keep'"));
    assert!(server2
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.method != "PATCH"));

    let overwritten = ifg(
        &server2,
        &home,
        &["label", "clone", "other/src", "--overwrite"],
    )
    .assert()
    .success();
    assert!(
        String::from_utf8_lossy(&overwritten.get_output().stdout).contains("Updated label 'keep'")
    );
}

#[tokio::test]
async fn label_clone_reports_partial_failures_and_rejects_same_repo() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let same = ifg(&server, &home, &["label", "clone", "alice/demo"])
        .assert()
        .failure()
        .code(2);
    assert!(String::from_utf8_lossy(&same.get_output().stderr).contains("same"));
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/other/src/labels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 1, "repo_id": 2, "name": "a", "color": "111111"},
            {"id": 2, "repo_id": 2, "name": "b", "color": "222222"}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/labels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/labels"))
        .and(body_json(json!({"name": "a", "color": "111111"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 7, "repo_id": 1, "name": "a", "color": "111111"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/labels"))
        .and(body_json(json!({"name": "b", "color": "222222"})))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "error": {"code": "CONFLICT", "message": "label already exists"}
        })))
        .mount(&server)
        .await;
    let failed = ifg(&server, &home, &["--json", "label", "clone", "other/src"])
        .assert()
        .failure()
        .code(1);
    let items: Value = serde_json::from_slice(&failed.get_output().stdout).unwrap();
    assert_eq!(items[0]["action"], "created");
    assert_eq!(items[1]["action"], "failed");
    assert_eq!(items[1]["error"]["http_status"], 409);
}

#[tokio::test]
async fn old_server_ignoring_incremental_fields_is_reported_not_faked_as_success() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(
            1,
            "old",
            "[]",
            json!([]),
            "2026-01-01T00:00:01Z",
        )))
        .expect(2)
        .mount(&server)
        .await;
    // An older server accepts the PATCH but ignores add_labels.
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/issues/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(
            1,
            "old",
            "[]",
            json!([]),
            "2026-01-01T00:00:02Z",
        )))
        .expect(2)
        .mount(&server)
        .await;
    for args in [
        vec!["--json", "issue", "edit", "1", "--add-label", "bug"],
        vec!["issue", "edit", "1", "--add-label", "bug"],
    ] {
        let failed = ifg(&server, &home, &args).assert().failure().code(1);
        let stderr = String::from_utf8_lossy(&failed.get_output().stderr);
        assert!(stderr.contains("did not apply"), "{stderr}");
    }

    // Old server missing comment edit/delete routes gets an upgrade hint.
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(me())
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/3/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 7, "issue_id": 1, "author_id": 10, "body": "own"}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/issues/comments/7"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "not found"}
        })))
        .mount(&server)
        .await;
    let missing = ifg(
        &server,
        &home,
        &["issue", "comment", "3", "--edit-last", "-b", "x"],
    )
    .assert()
    .failure()
    .code(8);
    let stderr = String::from_utf8_lossy(&missing.get_output().stderr);
    assert!(stderr.contains("upgrade IronForge"), "{stderr}");
}
