//! P1 group A mock-server regressions: PR edit/milestone/body-file, labels and
//! assignees, general comment editing, server-side list filters with old-server
//! fallback, timeline/commits pagination, bound auto-merge/queue, and revert.

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const BASE_SHA: &str = "1111111111111111111111111111111111111111";
const MERGE_SHA: &str = "2222222222222222222222222222222222222222";
const NEW_SHA: &str = "3333333333333333333333333333333333333333";
const NEW_SHA2: &str = "4444444444444444444444444444444444444444";

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(url: &str, home: &TempDir, args: &[&str]) -> Run {
    run_with(url, home, args, &[])
}

fn run_with(url: &str, home: &TempDir, args: &[&str], extra_env: &[(&str, &str)]) -> Run {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .env("IRONFORGE_URL", url)
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["-R", "a/r"])
        .args(args);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let output = command.output().unwrap();
    Run {
        code: output.status.code().unwrap(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

fn pr_json(extra: Value) -> Value {
    let mut value = json!({
        "id": 50,
        "repo_id": 1,
        "number": 5,
        "title": "Fix things",
        "body": "old body",
        "state": "open",
        "is_draft": false,
        "auto_merge_enabled": false,
        "auto_merge_strategy": null,
        "auto_merge_enabled_by_id": null,
        "auto_merge_enabled_at": null,
        "auto_merge_expected_head_sha": null,
        "author_id": 1,
        "reviewer_id": null,
        "head_branch": "feature",
        "base_branch": "main",
        "head_sha": BASE_SHA,
        "merge_strategy": null,
        "merge_commit_sha": null,
        "head_repo_id": null,
        "milestone_id": null,
        "labels": null,
        "created_at": "2026-12-01T00:00:00Z",
        "updated_at": "2026-12-01T00:00:00Z",
        "closed_at": null,
        "merged_at": null
    });
    for (key, val) in extra.as_object().unwrap() {
        value[key] = val.clone();
    }
    value
}

async fn mount(server: &MockServer, verb: &str, route: &str, status: u16, body: Value) {
    Mock::given(method(verb))
        .and(path(route))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(server)
        .await;
}

async fn mount_empty(server: &MockServer, verb: &str, route: &str, status: u16) {
    Mock::given(method(verb))
        .and(path(route))
        .respond_with(ResponseTemplate::new(status))
        .mount(server)
        .await;
}

async fn requests_to(server: &MockServer, verb: &str, route: &str) -> Vec<Request> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|req| req.url.path() == route && req.method.as_str() == verb)
        .collect()
}

fn request_body(request: &Request) -> Value {
    serde_json::from_slice(&request.body).expect("request body is JSON")
}

fn stdout_json(run: &Run) -> Value {
    serde_json::from_str(&run.stdout)
        .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {}", run.stdout))
}

// ── pr edit ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn edit_milestone_tri_state_and_body_file() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let file = home.path().join("body.md");
    std::fs::write(&file, "\u{FEFF}from file").unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        pr_json(json!({})),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/milestones",
        200,
        json!([{"id": 7, "repo_id": 1, "title": "v1", "state": "open"}]),
    )
    .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/a/r/pulls/5"))
        .and(body_json(json!({"body": "from file", "milestone_id": 7})))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr_json(json!({
            "body": "from file",
            "milestone_id": 7
        }))))
        .expect(1)
        .mount(&server)
        .await;
    let result = run(
        &server.uri(),
        &home,
        &[
            "pr",
            "edit",
            "5",
            "--body-file",
            file.to_str().unwrap(),
            "--milestone",
            "v1",
            "--json",
        ],
    );
    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    assert_eq!(stdout_json(&result)["milestone_id"], 7);

    // --remove-milestone sends JSON null (clear), not an absent field.
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        pr_json(json!({"milestone_id": 7})),
    )
    .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/a/r/pulls/5"))
        .and(body_json(json!({"milestone_id": null})))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(pr_json(json!({"milestone_id": null}))),
        )
        .expect(1)
        .mount(&server)
        .await;
    let result = run(
        &server.uri(),
        &home,
        &["pr", "edit", "5", "--remove-milestone", "--json"],
    );
    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    assert!(stdout_json(&result)["milestone_id"].is_null());
}

#[tokio::test]
async fn edit_reports_old_server_ignoring_base_and_milestone() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        pr_json(json!({})),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/branches",
        200,
        json!(["main", "dev"]),
    )
    .await;
    // An old server answers 200 but leaves base_branch unchanged.
    mount(
        &server,
        "PATCH",
        "/api/v1/repos/a/r/pulls/5",
        200,
        pr_json(json!({})),
    )
    .await;
    let result = run(
        &server.uri(),
        &home,
        &["pr", "edit", "5", "--base", "dev", "--json"],
    );
    assert_ne!(result.code, 0);
    assert!(
        result.stderr.contains("did not apply base_branch"),
        "stderr: {}",
        result.stderr
    );
}

#[tokio::test]
async fn edit_labels_and_assignees_are_incremental_and_verified() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        pr_json(json!({})),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/labels",
        200,
        json!([{"id": 1, "repo_id": 1, "name": "bug", "color": "ff0000"}]),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/users/bob",
        200,
        json!({"id": 2, "username": "bob"}),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/users/me",
        200,
        json!({"id": 1, "username": "alice"}),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/users/alice",
        200,
        json!({"id": 1, "username": "alice"}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/pulls/5/labels"))
        .and(body_json(json!({"labels": ["bug"]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"labels": ["bug"]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/a/r/pulls/5/labels/old"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"labels": ["bug"]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/pulls/5/assignees"))
        .and(body_json(json!({"assignees": ["bob", "alice"]})))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"assignees": ["bob", "alice"]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/a/r/pulls/5/assignees/carol"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"assignees": ["bob", "alice"]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let result = run(
        &server.uri(),
        &home,
        &[
            "pr",
            "edit",
            "5",
            "--add-label",
            "bug",
            "--remove-label",
            "old",
            "--add-assignee",
            "bob",
            "--add-assignee",
            "@me",
            "--remove-assignee",
            "carol",
            "--json",
        ],
    );
    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    let value = stdout_json(&result);
    assert_eq!(value["label_names"], json!(["bug"]));
    assert_eq!(value["assignees"], json!(["bob", "alice"]));
}

#[tokio::test]
async fn edit_unknown_label_fails_before_any_write() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        pr_json(json!({})),
    )
    .await;
    mount(&server, "GET", "/api/v1/repos/a/r/labels", 200, json!([])).await;
    let result = run(
        &server.uri(),
        &home,
        &["pr", "edit", "5", "--add-label", "missing"],
    );
    assert_eq!(result.code, 2, "stderr: {}", result.stderr);
    assert!(result.stderr.contains("does not exist"));
    assert!(
        requests_to(&server, "POST", "/api/v1/repos/a/r/pulls/5/labels")
            .await
            .is_empty()
    );
}

// ── pr comment ───────────────────────────────────────────────────────────

fn general_review(id: i64, reviewer: i64, body: &str, created: &str) -> Value {
    json!({
        "id": id, "pr_id": 50, "repo_id": 1, "reviewer_id": reviewer,
        "action": "comment", "body": body, "commit_id": BASE_SHA, "created_at": created
    })
}

#[tokio::test]
async fn edit_last_targets_own_general_comment_not_thread_or_other_user() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/users/me",
        200,
        json!({"id": 1, "username": "alice"}),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/reviews",
        200,
        json!([
            general_review(10, 1, "mine", "2026-12-01T00:00:00Z"),
            general_review(11, 2, "inline review body", "2026-12-02T00:00:00Z"),
            general_review(12, 2, "newer other", "2026-12-03T00:00:00Z")
        ]),
    )
    .await;
    // Review 11 is actually a review thread (has an inline comment).
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/comments",
        200,
        json!([{"id": 100, "pr_id": 50, "review_id": 11, "body": "thread", "path": "a.rs"}]),
    )
    .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/a/r/pulls/5/reviews/10"))
        .and(body_json(json!({"body": "new text"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(general_review(
            10,
            1,
            "new text",
            "2026-12-01T00:00:00Z",
        )))
        .expect(1)
        .mount(&server)
        .await;
    let result = run(
        &server.uri(),
        &home,
        &[
            "pr",
            "comment",
            "5",
            "--edit-last",
            "-b",
            "new text",
            "--json",
        ],
    );
    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    assert_eq!(stdout_json(&result)["body"], "new text");
}

#[tokio::test]
async fn edit_last_refuses_when_only_others_commented() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/users/me",
        200,
        json!({"id": 1, "username": "alice"}),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/reviews",
        200,
        json!([general_review(
            12,
            2,
            "other's comment",
            "2026-12-03T00:00:00Z"
        )]),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/comments",
        200,
        json!([]),
    )
    .await;
    let result = run(
        &server.uri(),
        &home,
        &["pr", "comment", "5", "--edit-last", "-b", "hijack"],
    );
    assert_eq!(result.code, 8, "stderr: {}", result.stderr);
    assert!(result.stderr.contains("another user"));
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.method.as_str() != "PATCH"));
}

#[tokio::test]
async fn delete_last_requires_confirmation_and_reports_deleted_id() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/users/me",
        200,
        json!({"id": 1, "username": "alice"}),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/reviews",
        200,
        json!([general_review(10, 1, "mine", "2026-12-01T00:00:00Z")]),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/comments",
        200,
        json!([]),
    )
    .await;
    mount_empty(
        &server,
        "DELETE",
        "/api/v1/repos/a/r/pulls/5/reviews/10",
        204,
    )
    .await;
    let blocked = run_with(
        &server.uri(),
        &home,
        &["pr", "comment", "5", "--delete-last"],
        &[("IFG_NO_INPUT", "1")],
    );
    assert_eq!(blocked.code, 2, "stderr: {}", blocked.stderr);
    assert!(
        requests_to(&server, "DELETE", "/api/v1/repos/a/r/pulls/5/reviews/10")
            .await
            .is_empty()
    );
    let result = run(
        &server.uri(),
        &home,
        &["pr", "comment", "5", "--delete-last", "--yes", "--json"],
    );
    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    assert_eq!(stdout_json(&result), json!({"deleted": true, "id": 10}));
}

#[tokio::test]
async fn create_if_none_ignores_threads_and_skips_existing_general_comment() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    // Only an inline review thread exists: create the general comment.
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/reviews",
        200,
        json!([general_review(11, 2, "inline", "2026-12-01T00:00:00Z")]),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/comments",
        200,
        json!([{"id": 100, "pr_id": 50, "review_id": 11, "body": "thread", "path": "a.rs"}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/pulls/5/reviews"))
        .and(body_json(json!({"action": "comment", "body": "hello"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(general_review(
            20,
            1,
            "hello",
            "2026-12-04T00:00:00Z",
        )))
        .expect(1)
        .mount(&server)
        .await;
    let created = run(
        &server.uri(),
        &home,
        &[
            "pr",
            "comment",
            "5",
            "--create-if-none",
            "-b",
            "hello",
            "--json",
        ],
    );
    assert_eq!(created.code, 0, "stderr: {}", created.stderr);
    assert_eq!(stdout_json(&created)["id"], 20);

    // Now a general comment exists: skip without POST.
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/reviews",
        200,
        json!([general_review(20, 1, "hello", "2026-12-04T00:00:00Z")]),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/comments",
        200,
        json!([]),
    )
    .await;
    let skipped = run(
        &server.uri(),
        &home,
        &[
            "pr",
            "comment",
            "5",
            "--create-if-none",
            "-b",
            "again",
            "--json",
        ],
    );
    assert_eq!(skipped.code, 0, "stderr: {}", skipped.stderr);
    let value = stdout_json(&skipped);
    assert_eq!(value["created"], false);
    assert_eq!(value["skipped"], true);
    assert_eq!(value["comment"]["id"], 20);
    assert!(
        requests_to(&server, "POST", "/api/v1/repos/a/r/pulls/5/reviews")
            .await
            .is_empty()
    );
}

// ── pr list filters ──────────────────────────────────────────────────────

#[tokio::test]
async fn list_pushes_filters_and_requires_server_confirmation() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/users/me",
        200,
        json!({"id": 1, "username": "alice"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls"))
        .and(query_param("author", "alice"))
        .and(query_param("base", "main"))
        .and(query_param("head", "feature"))
        .and(query_param("draft", "true"))
        .and(query_param("assignee", "bob"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [pr_json(json!({"is_draft": true}))],
            "pagination": {"page": 1, "per_page": 5, "total": 1, "total_pages": 1, "has_next": false, "has_prev": false},
            "applied_filters": ["author", "base", "head", "draft", "label", "q", "assignee"]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = run(
        &server.uri(),
        &home,
        &[
            "pr",
            "list",
            "--author",
            "@me",
            "--base",
            "main",
            "--head",
            "feature",
            "--draft",
            "--label",
            "bug",
            "--label",
            "ui",
            "--search",
            "fix",
            "--assignee",
            "bob",
            "--limit",
            "5",
            "--json",
        ],
    );
    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    assert_eq!(stdout_json(&result).as_array().unwrap().len(), 1);
    let requests = requests_to(&server, "GET", "/api/v1/repos/a/r/pulls").await;
    assert_eq!(requests.len(), 1);
    let query = requests[0].url.query().unwrap();
    for needle in [
        "author=alice",
        "base=main",
        "head=feature",
        "draft=true",
        "label=bug",
        "label=ui",
        "q=fix",
        "assignee=bob",
        "per_page=5",
    ] {
        assert!(query.contains(needle), "missing {needle} in {query}");
    }
}

#[tokio::test]
async fn list_old_server_falls_back_to_client_filtering_across_pages() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/users/me",
        200,
        json!({"id": 1, "username": "alice"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                pr_json(json!({"number": 1, "author_id": 1, "base_branch": "main", "title": "Fix it", "labels": "[\"bug\"]"})),
                pr_json(json!({"number": 2, "author_id": 2, "base_branch": "main", "title": "Fix other", "labels": "[\"bug\"]"}))
            ],
            "pagination": {"page": 1, "per_page": 100, "total": 3, "total_pages": 2, "has_next": true, "has_prev": false}
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                pr_json(json!({"number": 3, "author_id": 1, "base_branch": "main", "title": "FIX again", "labels": "[\"bug\"]"}))
            ],
            "pagination": {"page": 2, "per_page": 100, "total": 3, "total_pages": 2, "has_next": false, "has_prev": true}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = run(
        &server.uri(),
        &home,
        &[
            "pr", "list", "--author", "@me", "--label", "bug", "--search", "fix", "--json",
        ],
    );
    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    let items = stdout_json(&result);
    let numbers: Vec<i64> = items
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["number"].as_i64().unwrap())
        .collect();
    assert_eq!(numbers, vec![1, 3]);
    assert!(result.stderr.contains("filtered locally"));
}

#[tokio::test]
async fn list_assignee_filter_is_not_silently_dropped_on_old_server() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(&server, "GET", "/api/v1/repos/a/r/pulls", 200, json!({
        "data": [pr_json(json!({}))],
        "pagination": {"page": 1, "per_page": 100, "total": 1, "total_pages": 1, "has_next": false, "has_prev": false}
    }))
    .await;
    let result = run(
        &server.uri(),
        &home,
        &["pr", "list", "--assignee", "bob", "--json"],
    );
    assert_ne!(result.code, 0);
    assert!(
        result.stderr.contains("assignee"),
        "stderr: {}",
        result.stderr
    );
    assert!(result.stdout.trim().is_empty());
}

// ── timeline / commits ───────────────────────────────────────────────────

#[tokio::test]
async fn timeline_merges_paginated_events_and_reports_fork_source() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls/5/timeline"))
        .and(query_param("paginated", "true"))
        .and(query_param("offset", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [
                {"id": "e1", "kind": "pull_request_opened", "created_at": "2026-12-01T00:00:00Z",
                 "metadata": {"is_fork": true, "head_repo_owner": "bob", "head_repo_name": "fork"}},
                {"id": "e2", "kind": "review_comment", "created_at": "2026-12-02T00:00:00Z", "metadata": {}}
            ],
            "total": 3, "offset": 0, "limit": 2, "next_offset": 2
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls/5/timeline"))
        .and(query_param("paginated", "true"))
        .and(query_param("offset", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [{"id": "e3", "kind": "pull_request_merged", "created_at": "2026-12-03T00:00:00Z", "metadata": {}}],
            "total": 3, "offset": 2, "limit": 2, "next_offset": null
        })))
        .mount(&server)
        .await;
    let result = run(
        &server.uri(),
        &home,
        &["pr", "timeline", "5", "--limit", "2", "--json"],
    );
    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    let events = stdout_json(&result);
    assert_eq!(events.as_array().unwrap().len(), 2);
    assert_eq!(events[0]["metadata"]["head_repo_owner"], "bob");

    // Old server ignores paginated=true and returns a flat array: explicit notice.
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/timeline",
        200,
        json!([{"id": "e1", "kind": "pull_request_opened", "metadata": {}}]),
    )
    .await;
    let old = run(&server.uri(), &home, &["pr", "timeline", "5", "--json"]);
    assert_eq!(old.code, 0, "stderr: {}", old.stderr);
    assert!(old.stderr.contains("paginated"));
    assert_eq!(stdout_json(&old).as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn commits_merges_pages_with_snapshot_and_shows_fork_source() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let commit = |sha: &str, msg: &str| json!({"sha": sha, "parents": [BASE_SHA], "author": "Alice", "date": "2026-12-01T00:00:00Z", "message": msg});
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls/5/commits"))
        .and(query_param("offset", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "base_sha": BASE_SHA, "head_sha": NEW_SHA,
            "commits": [commit(NEW_SHA, "one")], "next_offset": 1,
            "is_fork": true, "head_repo_owner": "bob", "head_repo_name": "fork",
            "head_repo_id": 9
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls/5/commits"))
        .and(query_param("offset", "1"))
        .and(query_param("snapshot", format!("{BASE_SHA}:{NEW_SHA}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "base_sha": BASE_SHA, "head_sha": NEW_SHA,
            "commits": [commit(NEW_SHA2, "two")], "next_offset": null,
            "is_fork": true, "head_repo_owner": "bob", "head_repo_name": "fork"
        })))
        .mount(&server)
        .await;
    let result = run(&server.uri(), &home, &["pr", "commits", "5", "--json"]);
    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    assert_eq!(stdout_json(&result).as_array().unwrap().len(), 2);
    let human = run(&server.uri(), &home, &["pr", "commits", "5"]);
    assert_eq!(human.code, 0, "stderr: {}", human.stderr);
    assert!(human.stdout.contains("fork bob/fork"), "{}", human.stdout);

    // A changed revision between pages is refused instead of mixing commits.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls/5/commits"))
        .and(query_param("offset", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "base_sha": BASE_SHA, "head_sha": NEW_SHA,
            "commits": [commit(NEW_SHA, "one")], "next_offset": 1
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls/5/commits"))
        .and(query_param("offset", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "base_sha": BASE_SHA, "head_sha": NEW_SHA2,
            "commits": [commit(NEW_SHA2, "two")], "next_offset": null
        })))
        .mount(&server)
        .await;
    let changed = run(&server.uri(), &home, &["pr", "commits", "5"]);
    assert_ne!(changed.code, 0);
    assert!(
        changed.stderr.contains("changed"),
        "stderr: {}",
        changed.stderr
    );
}

// ── bound auto-merge / merge queue ───────────────────────────────────────

#[tokio::test]
async fn bound_merge_operations_never_write_to_a_server_without_support() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        pr_json(json!({})),
    )
    .await;
    for args in [
        ["pr", "merge", "5", "--auto", "--expected-head", NEW_SHA],
        ["pr", "queue", "add", "5", "--expected-head", NEW_SHA],
    ] {
        let result = run(&server.uri(), &home, &args);
        assert_ne!(result.code, 0);
        assert!(
            result.stderr.contains("expected-head binding"),
            "{}",
            result.stderr
        );
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|req| req.method.as_str() == "GET"));
}

#[tokio::test]
async fn auto_merge_binds_expected_head_and_rolls_back_when_ignored() {
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        pr_json(json!({"supports_expected_head_binding":true})),
    )
    .await;
    let home = TempDir::new().unwrap();
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/a/r/pulls/5/auto-merge"))
        .and(body_json(
            json!({"strategy": "merge", "use_repository_default": true, "expected_head_sha": NEW_SHA}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "pending", "reason": null, "merge": null, "expected_head_sha": NEW_SHA
        })))
        .expect(1)
        .mount(&server)
        .await;
    let ok = run(
        &server.uri(),
        &home,
        &[
            "pr",
            "merge",
            "5",
            "--auto",
            "--expected-head",
            NEW_SHA,
            "--json",
        ],
    );
    assert_eq!(ok.code, 0, "stderr: {}", ok.stderr);
    assert_eq!(stdout_json(&ok)["expected_head_sha"], NEW_SHA);

    // An inconsistent server advertises support but fails to echo the binding. Turn
    // auto-merge off again and fails.
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        pr_json(json!({"supports_expected_head_binding":true})),
    )
    .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/a/r/pulls/5/auto-merge"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "pending", "reason": null, "merge": null
        })))
        .mount(&server)
        .await;
    mount_empty(
        &server,
        "DELETE",
        "/api/v1/repos/a/r/pulls/5/auto-merge",
        200,
    )
    .await;
    let ignored = run(
        &server.uri(),
        &home,
        &["pr", "merge", "5", "--auto", "--expected-head", NEW_SHA],
    );
    assert_ne!(ignored.code, 0);
    assert!(ignored.stderr.contains("did not confirm"));
    assert_eq!(
        requests_to(&server, "DELETE", "/api/v1/repos/a/r/pulls/5/auto-merge")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn queue_add_binds_expected_head_and_rolls_back_when_ignored() {
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        pr_json(json!({"supports_expected_head_binding":true})),
    )
    .await;
    let home = TempDir::new().unwrap();
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/a/r/pulls/5/merge-queue"))
        .and(body_json(
            json!({"strategy": "squash", "expected_head_sha": NEW_SHA}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "entry": {"id": 1, "expected_head_sha": NEW_SHA, "strategy": "squash"},
            "process": {"merged": [], "failed": [], "waiting_reason": null}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let ok = run(
        &server.uri(),
        &home,
        &[
            "pr",
            "queue",
            "add",
            "5",
            "--squash",
            "--expected-head",
            NEW_SHA,
            "--json",
        ],
    );
    assert_eq!(ok.code, 0, "stderr: {}", ok.stderr);
    assert_eq!(stdout_json(&ok)["entry"]["expected_head_sha"], NEW_SHA);

    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        pr_json(json!({"supports_expected_head_binding":true})),
    )
    .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/a/r/pulls/5/merge-queue"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "entry": {"id": 1, "strategy": "squash"},
            "process": {"merged": [], "failed": [], "waiting_reason": null}
        })))
        .mount(&server)
        .await;
    mount_empty(
        &server,
        "DELETE",
        "/api/v1/repos/a/r/pulls/5/merge-queue",
        204,
    )
    .await;
    let ignored = run(
        &server.uri(),
        &home,
        &[
            "pr",
            "queue",
            "add",
            "5",
            "--squash",
            "--expected-head",
            NEW_SHA,
        ],
    );
    assert_ne!(ignored.code, 0);
    assert!(ignored.stderr.contains("did not confirm"));
    assert_eq!(
        requests_to(&server, "DELETE", "/api/v1/repos/a/r/pulls/5/merge-queue")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn multi_write_binding_variants_refuse_idempotency_key_before_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec!["pr", "merge", "5", "--auto", "--expected-head", NEW_SHA],
        vec!["pr", "queue", "add", "5", "--expected-head", NEW_SHA],
        vec!["pr", "comment", "5", "--delete-last", "--yes"],
        vec!["pr", "edit", "5", "--add-label", "bug"],
    ] {
        let mut full = args.clone();
        full.extend(["--idempotency-key", "idem-1"]);
        let result = run(&server.uri(), &home, &full);
        assert_eq!(result.code, 2, "{args:?}: {}", result.stderr);
        assert!(result.stderr.contains("idempotency"), "{}", result.stderr);
    }
    assert!(server
        .received_requests()
        .await
        .unwrap_or_default()
        .is_empty());
}

// ── pr revert ────────────────────────────────────────────────────────────

fn merged_pr(strategy: &str) -> Value {
    pr_json(json!({
        "state": "merged",
        "merge_strategy": strategy,
        "merge_commit_sha": MERGE_SHA,
        "merged_at": "2026-12-02T00:00:00Z",
        "closed_at": "2026-12-02T00:00:00Z"
    }))
}

async fn mount_compare(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls/compare"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "base_sha": BASE_SHA, "head_sha": BASE_SHA, "commits": [], "commits_truncated": false,
            "diff": {"base_branch": "main", "head_branch": "main", "files_changed": [],
                     "stats": {"total_additions": 0, "total_deletions": 0, "files_changed": 0}}
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn revert_squash_creates_branch_reverts_there_and_opens_pr() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        merged_pr("squash"),
    )
    .await;
    mount_compare(&server).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/refs/branches"))
        .and(body_json(
            json!({"name": "revert-pr-5", "source": "refs/heads/main"}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "name": "revert-pr-5", "sha": BASE_SHA, "dry_run": false
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!(
            "/api/v1/repos/a/r/commits/{MERGE_SHA}/revert"
        )))
        .and(body_json(
            json!({"branch": "revert-pr-5", "expected_sha": BASE_SHA, "dry_run": true}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "dry_run": true, "operation": "revert", "would": [], "not_evaluated": []
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!(
            "/api/v1/repos/a/r/commits/{MERGE_SHA}/revert"
        )))
        .and(body_json(
            json!({"branch": "revert-pr-5", "expected_sha": BASE_SHA}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "dry_run": false, "operation": "revert", "branch": "revert-pr-5",
            "tip_before": BASE_SHA, "commit_sha": NEW_SHA, "source_sha": MERGE_SHA
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/pulls"))
        .and(body_json(json!({
            "title": "Revert \"Fix things\"",
            "body": format!("Reverts pull request #5.\n\nReverts commit {MERGE_SHA}."),
            "head": "revert-pr-5",
            "base": "main",
            "draft": false
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 60, "number": 6, "title": "Revert \"Fix things\"", "state": "open"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = run(&server.uri(), &home, &["pr", "revert", "5", "--json"]);
    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    let value = stdout_json(&result);
    assert_eq!(value["ok"], true);
    assert_eq!(value["branch"], "revert-pr-5");
    assert_eq!(value["reverted"][0]["source_sha"], MERGE_SHA);
    assert_eq!(value["reverted"][0]["commit_sha"], NEW_SHA);
    assert_eq!(value["pull_request"]["number"], 6);
    // The base branch is never the revert target.
    let reverts = requests_to(
        &server,
        "POST",
        &format!("/api/v1/repos/a/r/commits/{MERGE_SHA}/revert"),
    )
    .await;
    assert!(reverts
        .iter()
        .all(|req| request_body(req)["branch"] == "revert-pr-5"));
}

#[tokio::test]
async fn revert_merge_requires_mainline_and_passes_it_through() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        merged_pr("merge"),
    )
    .await;
    let missing = run(&server.uri(), &home, &["pr", "revert", "5"]);
    assert_eq!(missing.code, 2, "stderr: {}", missing.stderr);
    assert!(missing.stderr.contains("--mainline"), "{}", missing.stderr);
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.url.path() == "/api/v1/repos/a/r/pulls/5"));

    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        merged_pr("merge"),
    )
    .await;
    mount_compare(&server).await;
    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/refs/branches",
        201,
        json!({
            "name": "revert-pr-5", "sha": BASE_SHA, "dry_run": false
        }),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!(
            "/api/v1/repos/a/r/commits/{MERGE_SHA}/revert"
        )))
        .and(body_json(json!({
            "branch": "revert-pr-5", "expected_sha": BASE_SHA, "mainline": 1, "dry_run": true
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dry_run": true})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!(
            "/api/v1/repos/a/r/commits/{MERGE_SHA}/revert"
        )))
        .and(body_json(json!({
            "branch": "revert-pr-5", "expected_sha": BASE_SHA, "mainline": 1
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "dry_run": false, "commit_sha": NEW_SHA, "source_sha": MERGE_SHA
        })))
        .expect(1)
        .mount(&server)
        .await;
    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/pulls",
        201,
        json!({"id": 60, "number": 6}),
    )
    .await;
    let ok = run(
        &server.uri(),
        &home,
        &["pr", "revert", "5", "--mainline", "1", "--json"],
    );
    assert_eq!(ok.code, 0, "stderr: {}", ok.stderr);
}

#[tokio::test]
async fn revert_rebase_with_several_commits_requires_explicit_commits() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        merged_pr("rebase"),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/commits",
        200,
        json!({
            "base_sha": BASE_SHA, "head_sha": NEW_SHA2,
            "commits": [
                {"sha": NEW_SHA, "message": "one"},
                {"sha": NEW_SHA2, "message": "two"}
            ],
            "next_offset": null
        }),
    )
    .await;
    let refused = run(&server.uri(), &home, &["pr", "revert", "5"]);
    assert_eq!(refused.code, 2, "stderr: {}", refused.stderr);
    assert!(refused.stderr.contains("--commit"), "{}", refused.stderr);
    assert!(refused.stderr.contains("2 commits"), "{}", refused.stderr);
    assert!(
        requests_to(&server, "POST", "/api/v1/repos/a/r/refs/branches")
            .await
            .is_empty()
    );

    // Explicit commits are reverted in order with a chained expected SHA.
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        merged_pr("rebase"),
    )
    .await;
    mount_compare(&server).await;
    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/refs/branches",
        201,
        json!({
            "name": "revert-pr-5", "sha": BASE_SHA, "dry_run": false
        }),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!("/api/v1/repos/a/r/commits/{NEW_SHA2}/revert")))
        .and(body_json(
            json!({"branch": "revert-pr-5", "expected_sha": BASE_SHA, "dry_run": true}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dry_run": true})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/api/v1/repos/a/r/commits/{NEW_SHA2}/revert")))
        .and(body_json(
            json!({"branch": "revert-pr-5", "expected_sha": BASE_SHA}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "dry_run": false, "commit_sha": NEW_SHA, "source_sha": NEW_SHA2
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/api/v1/repos/a/r/commits/{NEW_SHA}/revert")))
        .and(body_json(
            json!({"branch": "revert-pr-5", "expected_sha": NEW_SHA}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "dry_run": false, "commit_sha": NEW_SHA2, "source_sha": NEW_SHA
        })))
        .expect(1)
        .mount(&server)
        .await;
    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/pulls",
        201,
        json!({"id": 60, "number": 6}),
    )
    .await;
    let ok = run(
        &server.uri(),
        &home,
        &[
            "pr", "revert", "5", "--commit", NEW_SHA2, "--commit", NEW_SHA, "--json",
        ],
    );
    assert_eq!(ok.code, 0, "stderr: {}", ok.stderr);
    assert_eq!(stdout_json(&ok)["reverted"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn revert_conflict_cleans_up_branch_and_dry_run_keeps_nothing() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        merged_pr("squash"),
    )
    .await;
    mount_compare(&server).await;
    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/refs/branches",
        201,
        json!({
            "name": "revert-pr-5", "sha": BASE_SHA, "dry_run": false
        }),
    )
    .await;
    mount(
        &server,
        "POST",
        &format!("/api/v1/repos/a/r/commits/{MERGE_SHA}/revert"),
        409,
        json!({
            "error": {"code": "CONFLICT", "reason": "MERGE_CONFLICT", "message": "conflict"}
        }),
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/a/r/branches/revert-pr-5"))
        .and(query_param("expected_sha", BASE_SHA))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"sha": BASE_SHA})))
        .expect(1)
        .mount(&server)
        .await;
    let conflict = run(&server.uri(), &home, &["pr", "revert", "5"]);
    assert_ne!(conflict.code, 0);
    assert_eq!(
        requests_to(&server, "DELETE", "/api/v1/repos/a/r/branches/revert-pr-5")
            .await
            .len(),
        1
    );
    assert!(requests_to(&server, "POST", "/api/v1/repos/a/r/pulls")
        .await
        .is_empty());

    // Dry run previews and removes the temporary branch, creating no commit or PR.
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        merged_pr("squash"),
    )
    .await;
    mount_compare(&server).await;
    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/refs/branches",
        201,
        json!({
            "name": "revert-pr-5", "sha": BASE_SHA, "dry_run": false
        }),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!(
            "/api/v1/repos/a/r/commits/{MERGE_SHA}/revert"
        )))
        .and(body_json(
            json!({"branch": "revert-pr-5", "expected_sha": BASE_SHA, "dry_run": true}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dry_run": true})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/a/r/branches/revert-pr-5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"sha": BASE_SHA})))
        .expect(1)
        .mount(&server)
        .await;
    let dry = run(
        &server.uri(),
        &home,
        &["pr", "revert", "5", "--dry-run", "--json"],
    );
    assert_eq!(dry.code, 0, "stderr: {}", dry.stderr);
    assert_eq!(stdout_json(&dry)["dry_run"], true);
    assert!(requests_to(&server, "POST", "/api/v1/repos/a/r/pulls")
        .await
        .is_empty());
}

#[tokio::test]
async fn revert_pr_creation_failure_reports_partial_branch_and_commit() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        merged_pr("squash"),
    )
    .await;
    mount_compare(&server).await;
    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/refs/branches",
        201,
        json!({
            "name": "revert-pr-5", "sha": BASE_SHA, "dry_run": false
        }),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!(
            "/api/v1/repos/a/r/commits/{MERGE_SHA}/revert"
        )))
        .and(body_json(
            json!({"branch": "revert-pr-5", "expected_sha": BASE_SHA, "dry_run": true}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dry_run": true})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!(
            "/api/v1/repos/a/r/commits/{MERGE_SHA}/revert"
        )))
        .and(body_json(
            json!({"branch": "revert-pr-5", "expected_sha": BASE_SHA}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "dry_run": false, "commit_sha": NEW_SHA, "source_sha": MERGE_SHA
        })))
        .mount(&server)
        .await;
    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/pulls",
        500,
        json!({
            "error": {"code": "INTERNAL", "message": "boom"}
        }),
    )
    .await;
    let failed = run(&server.uri(), &home, &["pr", "revert", "5"]);
    assert_ne!(failed.code, 0);
    assert!(failed.stderr.contains("revert-pr-5"), "{}", failed.stderr);
    assert!(
        failed.stderr.contains("1 revert commit"),
        "{}",
        failed.stderr
    );
}

// ── structured output / schema ───────────────────────────────────────────

#[tokio::test]
async fn structured_modifiers_work_for_new_commands() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5",
        200,
        pr_json(json!({})),
    )
    .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/a/r/pulls/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr_json(json!({"title": "New"}))))
        .mount(&server)
        .await;
    let fields = run(
        &server.uri(),
        &home,
        &[
            "pr",
            "edit",
            "5",
            "--title",
            "New",
            "--json",
            "--fields",
            "title,state",
        ],
    );
    assert_eq!(fields.code, 0, "stderr: {}", fields.stderr);
    assert_eq!(
        stdout_json(&fields),
        json!({"title": "New", "state": "open"})
    );

    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/pulls/5/timeline",
        200,
        json!([{"id": "e1", "kind": "pull_request_opened", "metadata": {}}]),
    )
    .await;
    let jsonl = run(&server.uri(), &home, &["pr", "timeline", "5", "--jsonl"]);
    assert_eq!(jsonl.code, 0, "stderr: {}", jsonl.stderr);
    assert_eq!(jsonl.stdout.lines().count(), 1);
    let template = run(
        &server.uri(),
        &home,
        &["pr", "timeline", "5", "-q", "{{.kind}}"],
    );
    assert_eq!(template.code, 0, "stderr: {}", template.stderr);
    assert!(template.stdout.contains("pull_request_opened"));

    // Unsupported modifiers are rejected before any request.
    let bad = run(
        &server.uri(),
        &home,
        &["pr", "revert", "5", "--json", "--jsonl"],
    );
    assert_eq!(bad.code, 2);

    let schema = Command::cargo_bin("ifg")
        .unwrap()
        .args(["schema", "pr", "revert"])
        .output()
        .unwrap();
    let doc: Value = serde_json::from_slice(&schema.stdout).unwrap();
    let command = &doc["commands"][0];
    assert_eq!(command["effect"], "write");
    assert_eq!(command["json_supported"], true);
    assert_eq!(command["accepts_idempotency_key"], false);
}
