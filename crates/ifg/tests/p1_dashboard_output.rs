//! P1 D: cross-repository status, structured output flags and events watch.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path, query_param},
    Mock, MockServer, Request, ResponseTemplate,
};

fn command(server: &MockServer, home: &TempDir, args: &[&str]) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .args(args);
    cmd
}

fn page(data: Vec<Value>, page_no: u64, has_next: bool, total: u64) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "data": data,
        "pagination": {
            "page": page_no,
            "per_page": 100,
            "total": total,
            "total_pages": 1,
            "has_next": has_next,
            "has_prev": page_no > 1
        }
    }))
}

fn work_item(section: &str, number: i64, title: &str) -> Value {
    json!({
        "section": section,
        "owner": "alice",
        "repo": "demo",
        "number": number,
        "title": title,
        "state": "open",
        "updated_at": "2026-01-01 00:00:00"
    })
}

async fn mount_work_items(server: &MockServer, section: &str, data: Vec<Value>, total: u64) {
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me/work-items"))
        .and(query_param("section", section))
        .respond_with(page(data, 1, false, total))
        .mount(server)
        .await;
}

#[tokio::test]
async fn status_all_works_outside_a_checkout_and_aggregates_by_repo_and_org() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_work_items(
        &server,
        "assigned_issues",
        vec![work_item("assigned_issues", 1, "Fix bug")],
        1,
    )
    .await;
    mount_work_items(&server, "requested_reviews", vec![], 0).await;
    mount_work_items(
        &server,
        "authored_pulls",
        vec![work_item("authored_pulls", 2, "Add feature")],
        1,
    )
    .await;
    mount_work_items(&server, "failed_ci", vec![], 0).await;
    mount_work_items(&server, "pending_ci", vec![], 0).await;
    mount_work_items(
        &server,
        "unread_notifications",
        vec![
            json!({"section":"unread_notifications","id":7,"title":"Mention","event_type":"issue"}),
        ],
        1,
    )
    .await;

    let out = command(&server, &home, &["status", "--all", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["scope"], "all");
    assert_eq!(value["complete"], true);
    assert_eq!(value["sections"]["assigned_issues"]["status"], "ok");
    assert_eq!(
        value["sections"]["assigned_issues"]["items"][0]["number"],
        1
    );
    assert_eq!(value["sections"]["requested_reviews"]["empty"], true);
    assert_eq!(
        value["sections"]["unread_notifications"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(value["repositories"][0]["repository"], "alice/demo");
    assert_eq!(value["repositories"][0]["counts"]["assigned_issues"], 1);
    assert_eq!(value["organizations"][0]["org"], "alice");
    assert!(out.get_output().stderr.is_empty());

    // Human output works without --json too.
    let human = command(&server, &home, &["status", "--all"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&human.get_output().stdout);
    assert!(text.contains("Assigned issues (1)"), "{text}");
    assert!(text.contains("alice/demo"), "{text}");
    assert!(text.contains("Fix bug"), "{text}");
}

#[tokio::test]
async fn status_all_distinguishes_forbidden_partial_and_old_server_preview() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_work_items(
        &server,
        "assigned_issues",
        vec![work_item("assigned_issues", 1, "Visible")],
        1,
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me/work-items"))
        .and(query_param("section", "requested_reviews"))
        .respond_with(
            ResponseTemplate::new(403).set_body_json(json!({"error":{"message":"forbidden"}})),
        )
        .mount(&server)
        .await;
    for section in [
        "authored_pulls",
        "failed_ci",
        "pending_ci",
        "unread_notifications",
    ] {
        mount_work_items(&server, section, vec![], 0).await;
    }
    let out = command(&server, &home, &["issue", "status", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["section"], "assigned_issues");
    assert_eq!(value["status"], "ok");
    assert_eq!(value["items"][0]["number"], 1);

    let partial = command(
        &server,
        &home,
        &["status", "--all", "--org", "alice", "--json"],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&partial.get_output().stdout).unwrap();
    assert_eq!(value["scope"], "org");
    assert_eq!(value["org"], "alice");
    assert_eq!(value["complete"], false);
    assert_eq!(
        value["sections"]["requested_reviews"]["status"],
        "forbidden"
    );
    assert_eq!(value["sections"]["assigned_issues"]["status"], "ok");
    assert!(String::from_utf8_lossy(&partial.get_output().stderr).contains("partial results"));
    // The org filter is passed to the server.
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .any(|request| request
            .url
            .query_pairs()
            .any(|(k, v)| k == "org" && v == "alice")));

    // Old server: work-items missing; dashboard preview is marked incomplete.
    let old = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me/work-items"))
        .respond_with(
            ResponseTemplate::new(404).set_body_json(json!({"error":{"message":"not found"}})),
        )
        .mount(&old)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me/work"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "assigned_issues": [
                {"owner":"alice","repo":"demo","number":1,"title":"Preview issue"},
                {"owner":"alice","repo":"other","number":2,"title":"Second"}
            ],
            "requested_reviews": [],
            "failed_runs": []
        })))
        .mount(&old)
        .await;
    let legacy = command(&old, &home, &["status", "--all", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&legacy.get_output().stdout).unwrap();
    assert_eq!(value["complete"], false);
    assert_eq!(value["sections"]["assigned_issues"]["status"], "incomplete");
    assert_eq!(
        value["sections"]["assigned_issues"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        value["sections"]["unread_notifications"]["status"],
        "unavailable"
    );
    let stderr = String::from_utf8_lossy(&legacy.get_output().stderr);
    assert!(stderr.contains("incomplete"), "{stderr}");
    // Only one work-items request is made when the route is missing.
    let work_items_calls = old
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path().ends_with("/work-items"))
        .count();
    assert_eq!(work_items_calls, 1);
}

#[tokio::test]
async fn pr_status_all_uses_cross_repo_sections() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_work_items(
        &server,
        "requested_reviews",
        vec![work_item("requested_reviews", 3, "Please review")],
        1,
    )
    .await;
    mount_work_items(
        &server,
        "authored_pulls",
        vec![work_item("authored_pulls", 4, "My PR")],
        1,
    )
    .await;
    let out = command(&server, &home, &["pr", "status", "--all", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["complete"], true);
    assert_eq!(
        value["sections"]["requested_reviews"]["items"][0]["number"],
        3
    );
    assert_eq!(value["sections"]["authored_pulls"]["items"][0]["number"], 4);
}

#[tokio::test]
async fn structured_flags_project_fields_jsonl_and_jq_centrally() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let pulls = json!([
        {"number": 1, "title": "One", "state": "open", "future": true},
        {"number": 2, "title": "Two", "state": "closed"}
    ]);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(page(pulls.as_array().unwrap().clone(), 1, false, 2))
        .mount(&server)
        .await;

    let projected = command(
        &server,
        &home,
        &[
            "-R",
            "alice/demo",
            "pr",
            "list",
            "--fields",
            "number,missing",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&projected.get_output().stdout).unwrap();
    assert_eq!(
        value,
        json!([{"number": 1, "missing": null}, {"number": 2, "missing": null}])
    );

    let jsonl = command(
        &server,
        &home,
        &[
            "-R",
            "alice/demo",
            "pr",
            "list",
            "--jsonl",
            "--fields",
            "number,title",
        ],
    )
    .assert()
    .success();
    let lines: Vec<&str> = std::str::from_utf8(&jsonl.get_output().stdout)
        .unwrap()
        .lines()
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0], r#"{"number":1,"title":"One"}"#);
    assert_eq!(lines[1], r#"{"number":2,"title":"Two"}"#);

    if std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        let filtered = command(
            &server,
            &home,
            &["-R", "alice/demo", "pr", "list", "--jq", "map(.number)"],
        )
        .assert()
        .success();
        let value: Value = serde_json::from_slice(&filtered.get_output().stdout).unwrap();
        assert_eq!(value, json!([1, 2]));
    }

    // Object projection works for status as well.
    mount_work_items(&server, "assigned_issues", vec![], 0).await;
    let status = command(
        &server,
        &home,
        &["issue", "status", "--fields", "section,complete"],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert_eq!(
        value,
        json!({"section": "assigned_issues", "complete": true})
    );

    // Empty arrays print nothing under --jsonl.
    mount_work_items(&server, "requested_reviews", vec![], 0).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .respond_with(page(vec![], 1, false, 0))
        .mount(&server)
        .await;
    let empty = command(
        &server,
        &home,
        &["-R", "alice/demo", "issue", "list", "--jsonl"],
    )
    .assert()
    .success();
    assert!(empty.get_output().stdout.is_empty());
}

#[tokio::test]
async fn structured_args_are_validated_before_any_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec!["-R", "alice/demo", "pr", "list", "--json", "--jsonl"],
        vec!["-R", "alice/demo", "pr", "list", "--jsonl", "--jq", "."],
        vec![
            "-R",
            "alice/demo",
            "pr",
            "list",
            "-q",
            "{{.number}}",
            "--fields",
            "number",
        ],
        vec!["-R", "alice/demo", "pr", "list", "--fields", "number,"],
        vec!["version", "--jsonl"],
        vec![
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "1",
            "--fields",
            "number",
        ],
    ] {
        command(&server, &home, &args).assert().code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn missing_jq_and_write_failures_keep_machine_error_objects() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(page(vec![json!({"number":1})], 1, false, 1))
        .mount(&server)
        .await;
    let missing = command(
        &server,
        &home,
        &["-R", "alice/demo", "pr", "list", "--jq", "."],
    )
    .env("PATH", home.path())
    .assert()
    .failure();
    let stderr = String::from_utf8_lossy(&missing.get_output().stderr);
    assert!(stderr.contains("could not start jq"), "{stderr}");
    let last = stderr.lines().last().unwrap();
    let error: Value = serde_json::from_str(last).unwrap();
    assert_eq!(error["error"]["kind"], "other");

    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "error": {"message": "boom"}
        })))
        .mount(&server)
        .await;
    let failed = command(
        &server,
        &home,
        &["-R", "alice/demo", "issue", "create", "-t", "x", "--jsonl"],
    )
    .assert()
    .failure();
    assert!(failed.get_output().stdout.is_empty());
    let stderr = String::from_utf8_lossy(&failed.get_output().stderr);
    let last = stderr.lines().last().unwrap();
    let error: Value = serde_json::from_str(last).unwrap();
    assert_eq!(error["error"]["kind"], "server");
}

#[tokio::test]
async fn search_new_conditions_are_sent_to_the_server() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 10, "username": "alice", "email": null, "display_name": null,
            "avatar_url": null, "is_admin": false, "created_at": "2026-01-01T00:00:00Z"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("type", "prs"))
        .and(query_param("review_requested", "alice"))
        .and(query_param("checks", "pending"))
        .and(query_param("no_label", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "applied_filters": ["review_requested","checks","no_label"], "results": [], "total": 0, "page": 1, "per_page": 30
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("type", "issues"))
        .and(query_param("no_assignee", "true"))
        .and(query_param("no_label", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "applied_filters": ["no_assignee","no_label"], "results": [], "total": 0, "page": 1, "per_page": 30
        })))
        .mount(&server)
        .await;
    command(
        &server,
        &home,
        &[
            "search",
            "prs",
            "--review-requested",
            "@me",
            "--checks",
            "pending",
            "--no-label",
            "--json",
        ],
    )
    .assert()
    .success();
    command(
        &server,
        &home,
        &["search", "issues", "--no-assignee", "--no-label", "--json"],
    )
    .assert()
    .success();
}

#[tokio::test]
async fn pr_assignee_search_requires_and_accepts_acknowledgment() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("type", "prs"))
        .and(query_param("assignee", "alice"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "applied_filters": ["pr_assignee"], "results": [], "total": 0,
            "page": 1, "per_page": 30
        })))
        .expect(1)
        .mount(&server)
        .await;
    command(
        &server,
        &home,
        &["search", "prs", "--assignee", "alice", "--json"],
    )
    .assert()
    .success();
}

#[tokio::test]
async fn search_rejects_legacy_success_without_filter_acknowledgment() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(path("/api/v1/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results":[{"title":"unfiltered"}],"total":1
        })))
        .mount(&server)
        .await;
    for args in [
        vec!["search", "issues", "work", "--no-assignee", "--json"],
        vec!["search", "prs", "work", "--checks", "success", "--json"],
        vec!["search", "prs", "work", "--assignee", "alice", "--json"],
        vec!["search", "repos", "--stars", ">=10", "--json"],
        vec!["search", "repos", "stars:>=10", "--json"],
        vec!["search", "repos", "--topic", "rust", "--json"],
        vec!["search", "repos", "--language", "rust", "--json"],
        vec!["search", "prs", "--reviewed-by", "alice", "--json"],
        vec!["search", "prs", "--review-status", "approved", "--json"],
    ] {
        let out = command(&server, &home, &args).assert().failure().stdout("");
        assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("did not confirm"));
    }
}

#[tokio::test]
async fn multi_code_search_buffers_until_all_repositories_are_rechecked() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for name in ["one", "two"] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/ai/repos/alice/{name}/search/code")))
            .and(query_param("source", "git"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-code-search-source", "git")
                    .insert_header(
                        "x-code-search-commit",
                        "0123456789012345678901234567890123456789",
                    )
                    .insert_header("x-total-count", "1")
                    .set_body_json(json!([{"file_path": format!("{name}.rs"), "snippet":"hit"}])),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET")).and(path(format!("/api/v1/repos/alice/{name}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 1, "owner_id": 1, "name": name, "is_private":true, "default_branch":"main", "stars_count":0, "forks_count":0})))
            .expect(1).mount(&server).await;
    }
    let out = command(
        &server,
        &home,
        &[
            "search",
            "code",
            "hit",
            "--scope-repo",
            "alice/two",
            "--scope-repo",
            "alice/one",
            "--json",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["total"], 2);
    assert_eq!(value["results"][0]["repository"], "alice/one");
    assert_eq!(
        value["results"][0]["commit_sha"],
        "0123456789012345678901234567890123456789"
    );
}

#[tokio::test]
async fn multi_code_search_does_not_print_hits_when_access_is_revoked() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/private/search/code"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-code-search-source", "git")
                .insert_header(
                    "x-code-search-commit",
                    "0123456789012345678901234567890123456789",
                )
                .insert_header("x-total-count", "1")
                .set_body_json(json!([{"file_path":"secret.rs", "snippet":"secret"}])),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/private"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    command(
        &server,
        &home,
        &[
            "search",
            "code",
            "hit",
            "--scope-repo",
            "alice/private",
            "--json",
        ],
    )
    .assert()
    .failure()
    .stdout("");
}

#[tokio::test]
async fn multi_code_search_hides_invalid_response_snippets_on_failure() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/private/search/code"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-code-search-source", "git")
                .set_body_raw("private/path sensitive excerpt", "application/json"),
        )
        .mount(&server)
        .await;
    let out = command(
        &server,
        &home,
        &[
            "search",
            "code",
            "x",
            "--scope-repo",
            "alice/private",
            "--json",
        ],
    )
    .assert()
    .failure()
    .stdout("");
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(!stderr.contains("private/path"));
    assert!(!stderr.contains("sensitive excerpt"));
}

#[tokio::test]
async fn multi_search_sanitizes_server_errors_but_keeps_http_status() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/private/search/code"))
        .respond_with(ResponseTemplate::new(403).set_body_json(
            json!({"error":{"code":"FORBIDDEN","message":"private/path sensitive excerpt"}}),
        ))
        .mount(&server)
        .await;
    let out = command(
        &server,
        &home,
        &[
            "search",
            "code",
            "x",
            "--scope-repo",
            "alice/private",
            "--json",
        ],
    )
    .assert()
    .failure()
    .code(4)
    .stdout("");
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(!stderr.contains("private/path"));
    let json: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(json["error"]["kind"], "auth");
    assert_eq!(json["error"]["http_status"], 403);
}

#[tokio::test]
async fn multi_commit_reports_safe_qualifier_conflicts() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/search/commits"))
        .respond_with(ResponseTemplate::new(400).set_body_json(
            json!({"error":{"message":"the sort parameter conflicts with the sort: qualifier"}}),
        ))
        .mount(&server)
        .await;
    let out = command(
        &server,
        &home,
        &[
            "search",
            "commits",
            "sort:created",
            "--sort",
            "updated",
            "--scope-repo",
            "alice/demo",
            "--json",
        ],
    )
    .assert()
    .failure()
    .stdout("");
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("sort parameter conflicts"));
}

#[tokio::test]
async fn multi_code_search_rejects_oversized_response_without_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/busy/search/code"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-code-search-source", "git")
                .set_body_raw(vec![b'x'; 8 * 1024 * 1024 + 1], "application/json"),
        )
        .mount(&server)
        .await;
    let out = command(
        &server,
        &home,
        &[
            "search",
            "code",
            "x",
            "--scope-repo",
            "alice/busy",
            "--json",
        ],
    )
    .assert()
    .failure()
    .stdout("");
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("byte budget"));
}

#[tokio::test]
async fn multi_code_search_marks_server_results_over_the_budget_as_truncated() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/busy/search/code"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-code-search-source", "git")
                .insert_header(
                    "x-code-search-commit",
                    "0123456789012345678901234567890123456789",
                )
                .insert_header("x-total-count", "101")
                .set_body_json(json!([])),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/repos/alice/busy"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1,"owner_id":1,"name":"busy","is_private":false,"default_branch":"main","stars_count":0,"forks_count":0}))).mount(&server).await;
    let out = command(
        &server,
        &home,
        &[
            "search",
            "code",
            "hit",
            "--scope-repo",
            "alice/busy",
            "--json",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["total"], 101);
    assert_eq!(value["truncated"], true);
}

#[tokio::test]
async fn multi_code_search_rejects_oversized_scope_before_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let out = command(
        &server,
        &home,
        &[
            "search",
            "code",
            "x",
            "--scope-repo",
            "a/a",
            "--scope-repo",
            "a/b",
            "--scope-repo",
            "a/c",
            "--scope-repo",
            "a/d",
            "--scope-repo",
            "a/e",
            "--scope-repo",
            "a/f",
            "--scope-repo",
            "a/g",
            "--scope-repo",
            "a/h",
            "--scope-repo",
            "a/i",
            "--json",
        ],
    )
    .assert()
    .failure()
    .stdout("");
    assert_eq!(out.get_output().status.code(), Some(2));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
#[ignore = "takes 60 seconds to exercise the complete cross-repository timeout"]
async fn multi_code_search_timeout_has_no_partial_stdout() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for name in ["a", "b", "c"] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/ai/repos/alice/{name}/search/code")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_secs(22))
                    .insert_header("x-code-search-source", "git")
                    .insert_header(
                        "x-code-search-commit",
                        "0123456789012345678901234567890123456789",
                    )
                    .insert_header("x-total-count", "1")
                    .set_body_json(json!([{"file_path":"private.rs","snippet":"private"}])),
            )
            .mount(&server)
            .await;
    }
    let out = command(
        &server,
        &home,
        &[
            "search",
            "code",
            "x",
            "--scope-repo",
            "alice/a",
            "--scope-repo",
            "alice/b",
            "--scope-repo",
            "alice/c",
            "--json",
        ],
    )
    .assert()
    .failure()
    .stdout("");
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("60 second budget"));
    let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(error["error"]["kind"], "network");
    assert_eq!(error["error"]["retryable"], true);
}

#[tokio::test]
async fn multi_commit_search_sorts_and_pages_after_collecting_each_repository() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for owner in ["alice", "bob"] {
        Mock::given(method("GET")).and(path(format!("/api/v1/repos/{owner}/same/search/commits")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "commits":[{"sha":format!("{owner}-sha"), "date":"2026-01-01T12:00:00Z", "message":"hit"}],
                "total":1, "truncated":false, "scan_bounded":true
            }))).mount(&server).await;
        Mock::given(method("GET")).and(path(format!("/api/v1/repos/{owner}/same")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1,"owner_id":1,"name":"same","is_private":false,"default_branch":"main","stars_count":0,"forks_count":0}))).mount(&server).await;
    }
    let out = command(
        &server,
        &home,
        &[
            "search",
            "commits",
            "hit",
            "--scope-repo",
            "bob/same",
            "--scope-repo",
            "alice/same",
            "--limit",
            "1",
            "--page",
            "2",
            "--items",
            "--fields",
            "repository,sha",
            "--strict-fields",
            "--json",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value[0]["repository"], "bob/same");
    assert_eq!(value[0]["sha"], "bob-sha");
}

#[tokio::test]
async fn multi_commit_order_accepts_case_insensitive_direction() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (owner, date) in [
        ("alice", "2026-02-01T00:00:00Z"),
        ("bob", "2026-01-01T00:00:00Z"),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/repos/{owner}/same/search/commits")))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"commits":[{"sha":owner,"date":date}],"total":1,"truncated":false,"scan_bounded":true}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET")).and(path(format!("/api/v1/repos/{owner}/same")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1,"owner_id":1,"name":"same","is_private":false,"default_branch":"main","stars_count":0,"forks_count":0}))).mount(&server).await;
    }
    let output = command(
        &server,
        &home,
        &[
            "search",
            "commits",
            "--scope-repo",
            "alice/same",
            "--scope-repo",
            "bob/same",
            "--order",
            "ASC",
            "--limit",
            "1",
            "--items",
            "--json",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value[0]["repository"], "bob/same");
}

#[tokio::test]
async fn multi_commit_rejects_oversized_response_before_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/busy/search/commits"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(vec![b'x'; 8 * 1024 * 1024 + 1], "application/json"),
        )
        .mount(&server)
        .await;
    let out = command(
        &server,
        &home,
        &["search", "commits", "--scope-repo", "alice/busy", "--json"],
    )
    .assert()
    .failure()
    .stdout("");
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("byte budget"));
}

#[tokio::test]
async fn multi_commit_rejects_server_without_scan_budget_acknowledgment() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/old/search/commits"))
        .and(query_param("bounded", "true"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"commits":[], "total":0, "truncated":false})),
        )
        .mount(&server)
        .await;
    let out = command(
        &server,
        &home,
        &["search", "commits", "--scope-repo", "alice/old", "--json"],
    )
    .assert()
    .failure()
    .stdout("");
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("scan budget"));
}

fn events_path() -> &'static str {
    "/api/v1/repos/alice/demo/events"
}

struct Sequence(Arc<Mutex<VecDeque<ResponseTemplate>>>);

impl wiremock::Respond for Sequence {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.0.lock().unwrap().pop_front().unwrap_or_else(|| {
            ResponseTemplate::new(200).set_body_json(json!({"events":[],"next_cursor":99}))
        })
    }
}

#[tokio::test]
async fn events_watch_jsonl_dedupes_reconnects_and_stops_at_max_events() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let queue = Arc::new(Mutex::new(VecDeque::from(vec![
        // Initial cursor discovery (no --since).
        ResponseTemplate::new(200).set_body_json(json!({"events": [], "next_cursor": 10})),
        // First poll.
        ResponseTemplate::new(200).set_body_json(json!({
            "events": [
                {"id": 11, "type": "issue", "created_at": "2026-01-01T00:00:00Z", "payload": {"n": 1}},
                {"id": 12, "type": "push", "created_at": "2026-01-01T00:00:01Z", "payload": {"n": 2}, "future": true}
            ],
            "next_cursor": 12
        })),
        // Reconnect returns the duplicate 12 plus a new 13.
        ResponseTemplate::new(200).set_body_json(json!({
            "events": [
                {"id": 12, "type": "push", "created_at": "2026-01-01T00:00:01Z", "payload": {"n": 2}},
                {"id": 13, "type": "issue", "created_at": "2026-01-01T00:00:02Z", "payload": {"n": 3}}
            ],
            "next_cursor": 13
        })),
        ResponseTemplate::new(500).set_body_json(json!({"error": {"message": "transient"}})),
        // Retry from cursor 13 succeeds with 14.
        ResponseTemplate::new(200).set_body_json(json!({
            "events": [
                {"id": 14, "type": "issue", "created_at": "2026-01-01T00:00:03Z", "payload": {"n": 4}}
            ],
            "next_cursor": 14
        })),
        ResponseTemplate::new(200).set_body_json(json!({"events": [], "next_cursor": 14})),
    ])));
    Mock::given(method("GET"))
        .and(path(events_path()))
        .respond_with(Sequence(queue.clone()))
        .mount(&server)
        .await;
    let out = command(
        &server,
        &home,
        &[
            "-R",
            "alice/demo",
            "events",
            "watch",
            "--jsonl",
            "--fields",
            "id,type",
            "--interval",
            "0.01",
            "--max-events",
            "4",
        ],
    )
    .assert()
    .success();
    let lines: Vec<Value> = String::from_utf8_lossy(&out.get_output().stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines,
        vec![
            json!({"id": 11, "type": "issue"}),
            json!({"id": 12, "type": "push"}),
            json!({"id": 13, "type": "issue"}),
            json!({"id": 14, "type": "issue"}),
        ]
    );
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("retrying from cursor 13"), "{stderr}");
    let requests = server.received_requests().await.unwrap();
    let since_values: Vec<String> = requests
        .iter()
        .filter_map(|request| {
            request
                .url
                .query_pairs()
                .find(|(key, _)| key == "since")
                .map(|(_, value)| value.into_owned())
        })
        .collect();
    assert_eq!(since_values, vec!["10", "12", "13", "13"]);
}

#[tokio::test]
async fn events_watch_rejects_non_jsonl_structured_modes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for extra in [
        vec!["--json"],
        vec!["--jsonl", "--jq", "."],
        vec!["-q", "{{.id}}"],
    ] {
        let mut args = vec!["-R", "alice/demo", "events", "watch"];
        args.extend(extra);
        command(&server, &home, &args).assert().code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn events_watch_stops_cleanly_on_sigint() {
    use std::io::{BufRead, BufReader};
    use std::time::Duration;
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path(events_path()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [{"id": 1, "type": "push", "created_at": "2026-01-01T00:00:00Z", "payload": {}}],
            "next_cursor": 1
        })))
        .mount(&server)
        .await;
    let binary = assert_cmd::cargo::cargo_bin("ifg");
    let mut child = std::process::Command::new(binary)
        .current_dir(home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .args([
            "-R",
            "alice/demo",
            "events",
            "watch",
            "--since",
            "0",
            "--jsonl",
            "--interval",
            "0.05",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let event: Value = serde_json::from_str(first.trim()).unwrap();
    assert_eq!(event["id"], 1);
    let status = std::process::Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(
                status.success(),
                "watch should exit cleanly on SIGINT: {status}"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "watch did not stop after SIGINT"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn issue_list_and_ci_runs_support_structured_flags() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .respond_with(page(
            vec![
                json!({"number":1,"title":"One","state":"open","extra":"x"}),
                json!({"number":2,"title":"Two","state":"closed"}),
            ],
            1,
            false,
            2,
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines"))
        .respond_with(page(
            vec![
                json!({"id":10,"status":"failed","ref_name":"main","trigger_type":"push"}),
                json!({"id":11,"status":"success","ref_name":"main","trigger_type":"push"}),
            ],
            1,
            false,
            2,
        ))
        .mount(&server)
        .await;

    let issues = command(
        &server,
        &home,
        &[
            "-R",
            "alice/demo",
            "issue",
            "list",
            "--fields",
            "number,state",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&issues.get_output().stdout).unwrap();
    assert_eq!(
        value,
        json!([
            {"number":1,"state":"open"},
            {"number":2,"state":"closed"}
        ])
    );

    let runs = command(
        &server,
        &home,
        &[
            "-R",
            "alice/demo",
            "ci",
            "runs",
            "--jsonl",
            "--fields",
            "id,status",
        ],
    )
    .assert()
    .success();
    assert_eq!(
        String::from_utf8_lossy(&runs.get_output().stdout),
        "{\"id\":10,\"status\":\"failed\"}\n{\"id\":11,\"status\":\"success\"}\n"
    );

    let schema = command(&server, &home, &["schema", "events", "watch"])
        .assert()
        .success();
    let doc: Value = serde_json::from_slice(&schema.get_output().stdout).unwrap();
    let node = &doc["commands"][0];
    assert_eq!(node["json_supported"], false);
    assert_eq!(node["jsonl_supported"], true);
    assert_eq!(node["fields_supported"], true);
    assert_eq!(node["jq_supported"], false);
    let schema = command(&server, &home, &["schema", "status"])
        .assert()
        .success();
    let doc: Value = serde_json::from_slice(&schema.get_output().stdout).unwrap();
    let node = &doc["commands"][0];
    assert_eq!(node["json_supported"], true);
    assert_eq!(node["jsonl_supported"], true);
    let globals = doc["global_args"].as_array().unwrap();
    for flag in ["--fields", "--jq", "--jsonl"] {
        assert!(
            globals.iter().any(|arg| arg["long"] == flag),
            "missing global {flag}"
        );
    }
}

#[tokio::test]
async fn writes_check_jq_before_sending_any_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let args = [
        "-R",
        "alice/demo",
        "issue",
        "create",
        "--title",
        "task",
        "--jq",
        ".",
    ];
    let out = command(&server, &home, &args)
        .env("PATH", home.path())
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("could not start jq"));
    if std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_ok()
    {
        let mut bad = args;
        bad[7] = ".[";
        command(&server, &home, &bad).assert().code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn api_field_selection_precedes_jq_for_single_and_paginated_results() {
    if std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(path("/api/v1/items"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"id":7,"other":9}])))
        .mount(&server)
        .await;
    for paged in [false, true] {
        let mut cmd = command(
            &server,
            &home,
            &[
                "api",
                "items",
                "--fields",
                "id",
                "--jq",
                r#".[0] | keys | join(",")"#,
                "--jq-raw",
            ],
        );
        if paged {
            cmd.arg("--paginate");
        }
        let out = cmd.assert().success();
        assert_eq!(
            String::from_utf8_lossy(&out.get_output().stdout).trim(),
            "id"
        );
    }
}

#[tokio::test]
async fn api_raw_modifier_needs_a_filter() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    command(&server, &home, &["api", "items", "--jq-raw"])
        .assert()
        .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
}
