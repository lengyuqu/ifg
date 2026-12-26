//! P1 C: search filters, scoped search and output compatibility.

use assert_cmd::Command;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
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

fn repo_response(name: &str, id: i64) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"id":id,"owner_id":1,"name":name,"is_private":true,"default_branch":"main","stars_count":0,"forks_count":0}))
}

async fn mount_repo(server: &MockServer, owner: &str, name: &str) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/repos/{owner}/{name}")))
        .respond_with(repo_response(name, 1))
        .mount(server)
        .await;
}

struct Replies(Arc<Mutex<VecDeque<ResponseTemplate>>>);
impl wiremock::Respond for Replies {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| ResponseTemplate::new(500))
    }
}

#[tokio::test]
async fn legacy_single_repo_search_preserves_raw_json_and_jq_input() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let jq_available = std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    for (kind, endpoint, body, expression) in [
        (
            "code",
            "ai/repos/alice/demo/search/code",
            json!([{"file_path":"src/lib.rs","custom:key":42}]),
            ".[0][\"custom:key\"]",
        ),
        (
            "commits",
            "repos/alice/demo/search/commits",
            json!({"commits":[],"total":0,"custom:key":42}),
            ".[\"custom:key\"]",
        ),
    ] {
        Mock::given(path(format!("/api/v1/{endpoint}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .expect(if jq_available { 2 } else { 1 })
            .mount(&server)
            .await;
        let output = command(
            &server,
            &home,
            &["-R", "alice/demo", "search", kind, "hit", "--json"],
        )
        .assert()
        .success();
        assert_eq!(
            serde_json::from_slice::<Value>(&output.get_output().stdout).unwrap(),
            body
        );
        if jq_available {
            command(
                &server,
                &home,
                &[
                    "-R",
                    "alice/demo",
                    "search",
                    kind,
                    "hit",
                    "--jq",
                    expression,
                ],
            )
            .assert()
            .success()
            .stdout("42\n");
        }
    }
    for request in server.received_requests().await.unwrap() {
        assert!(!request
            .url
            .query_pairs()
            .any(|(key, _)| matches!(key.as_ref(), "bounded" | "scoped")));
    }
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
    for (name, id) in [("one", 1), ("two", 2)] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/ai/repos/alice/{name}/search/code")))
            .and(query_param("source", "git"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-code-search-source", "git")
                    .insert_header("x-code-search-repo-id", id.to_string())
                    .insert_header("x-code-search-scoped", "true")
                    .insert_header(
                        "x-code-search-commit",
                        "0123456789012345678901234567890123456789",
                    )
                    .insert_header("x-total-count", "1")
                    .set_body_json(
                        json!([{"repo_id":id, "file_path": format!("{name}.rs"), "snippet":"hit"}]),
                    ),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET")).and(path(format!("/api/v1/repos/alice/{name}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": id, "owner_id": 1, "name": name, "is_private":true, "default_branch":"main", "stars_count":0, "forks_count":0})))
            .expect(2).mount(&server).await;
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
                .insert_header("x-code-search-repo-id", "1")
                .insert_header("x-code-search-scoped", "true")
                .insert_header(
                    "x-code-search-commit",
                    "0123456789012345678901234567890123456789",
                )
                .insert_header("x-total-count", "1")
                .set_body_json(json!([{"repo_id":1, "file_path":"secret.rs", "snippet":"secret"}])),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/private"))
        .respond_with(Replies(Arc::new(Mutex::new(VecDeque::from([
            repo_response("private", 1),
            ResponseTemplate::new(404),
        ])))))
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
async fn multi_code_search_rejects_html_on_access_recheck() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/private/search/code"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-code-search-source", "git")
                .insert_header("x-code-search-repo-id", "1")
                .insert_header("x-code-search-scoped", "true")
                .insert_header(
                    "x-code-search-commit",
                    "0123456789012345678901234567890123456789",
                )
                .insert_header("x-total-count", "1")
                .set_body_json(
                    json!([{"repo_id":1, "file_path":"private.rs","snippet":"private"}]),
                ),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/private"))
        .respond_with(Replies(Arc::new(Mutex::new(VecDeque::from([
            repo_response("private", 1),
            ResponseTemplate::new(200).set_body_raw("<html>login</html>", "text/html"),
        ])))))
        .mount(&server)
        .await;
    command(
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
}

#[tokio::test]
async fn multi_code_search_rejects_a_same_name_repository_replacement() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/private"))
        .respond_with(Replies(Arc::new(Mutex::new(VecDeque::from([
            repo_response("private", 1),
            repo_response("private", 2),
        ])))))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/private/search/code"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-code-search-source", "git")
                .insert_header("x-code-search-repo-id", "1")
                .insert_header("x-code-search-scoped", "true")
                .insert_header(
                    "x-code-search-commit",
                    "0123456789012345678901234567890123456789",
                )
                .insert_header("x-total-count", "1")
                .set_body_json(json!([{"repo_id":1,"file_path":"private.rs","snippet":"private"}])),
        )
        .mount(&server)
        .await;
    command(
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
}

#[tokio::test]
async fn multi_code_search_rejects_a_different_repository_even_without_hits() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_repo(&server, "alice", "private").await;
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/private/search/code"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-code-search-source", "git")
                .insert_header("x-code-search-repo-id", "2")
                .insert_header("x-code-search-scoped", "true")
                .insert_header(
                    "x-code-search-commit",
                    "0123456789012345678901234567890123456789",
                )
                .insert_header("x-total-count", "0")
                .set_body_json(json!([])),
        )
        .mount(&server)
        .await;
    command(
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
}

#[tokio::test]
async fn multi_search_bounds_error_bodies_and_keeps_status() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_repo(&server, "alice", "private").await;
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/private/search/code"))
        .respond_with(
            ResponseTemplate::new(403).set_body_raw(vec![b'x'; 8 * 1024 * 1024 + 1], "text/plain"),
        )
        .mount(&server)
        .await;
    command(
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
}

#[tokio::test]
async fn multi_code_search_hides_invalid_response_snippets_on_failure() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_repo(&server, "alice", "private").await;
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/private/search/code"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-code-search-source", "git")
                .insert_header("x-code-search-repo-id", "1")
                .insert_header("x-code-search-scoped", "true")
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
    mount_repo(&server, "alice", "private").await;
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
    mount_repo(&server, "alice", "demo").await;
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
    mount_repo(&server, "alice", "busy").await;
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/busy/search/code"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-code-search-source", "git")
                .insert_header("x-code-search-repo-id", "1")
                .insert_header("x-code-search-scoped", "true")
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
async fn multi_code_search_rejects_a_server_ignoring_page_size() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_repo(&server, "alice", "busy").await;
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/busy/search/code"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-code-search-source", "git")
                .insert_header("x-code-search-repo-id", "1")
                .insert_header("x-code-search-scoped", "true")
                .insert_header(
                    "x-code-search-commit",
                    "0123456789012345678901234567890123456789",
                )
                .insert_header("x-total-count", "101")
                .set_body_json(json!(vec![json!({"repo_id":1,"file_path":"x"}); 101])),
        )
        .mount(&server)
        .await;
    command(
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
                .insert_header("x-code-search-repo-id", "1")
                .insert_header("x-code-search-scoped", "true")
                .insert_header(
                    "x-code-search-commit",
                    "0123456789012345678901234567890123456789",
                )
                .insert_header("x-total-count", "101")
                .set_body_json(
                    (0..100)
                        .map(|index| json!({"repo_id":1,"file_path":format!("{index:03}.rs")}))
                        .collect::<Vec<_>>(),
                ),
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
async fn scoped_search_rejects_incomplete_or_duplicate_pages() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_repo(&server, "alice", "demo").await;
    let hit = json!({"sha":"a".repeat(40),"date":"2026-01-01T12:00:00Z"});
    for (total, commits) in [(101, vec![]), (2, vec![hit.clone(), hit])] {
        Mock::given(path("/api/v1/repos/alice/demo/search/commits"))
            .and(query_param("q", total.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "commits": commits, "total": total, "truncated": false,
                "scan_bounded": true, "scope_guarded": true, "repository_id": 1
            })))
            .mount(&server)
            .await;
        command(
            &server,
            &home,
            &[
                "search",
                "commits",
                &total.to_string(),
                "--scope-repo",
                "alice/demo",
                "--json",
            ],
        )
        .assert()
        .failure()
        .stdout("");
    }
}

#[tokio::test]
async fn scoped_search_rejects_duplicate_repository_ids_before_scanning() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_repo(&server, "alice", "one").await;
    mount_repo(&server, "alice", "two").await;
    command(
        &server,
        &home,
        &[
            "search",
            "code",
            "hit",
            "--scope-repo",
            "alice/one",
            "--scope-repo",
            "alice/two",
            "--json",
        ],
    )
    .assert()
    .code(2)
    .stdout("");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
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
    for (name, id) in [("a", 1), ("b", 2), ("c", 3)] {
        Mock::given(path(format!("/api/v1/repos/alice/{name}")))
            .respond_with(repo_response(name, id))
            .mount(&server)
            .await;
    }
    for (name, id) in [("a", 1), ("b", 2), ("c", 3)] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/ai/repos/alice/{name}/search/code")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_secs(22))
                    .insert_header("x-code-search-source", "git")
                    .insert_header("x-code-search-repo-id", id.to_string())
                    .insert_header("x-code-search-scoped", "true")
                    .insert_header(
                        "x-code-search-commit",
                        "0123456789012345678901234567890123456789",
                    )
                    .insert_header("x-total-count", "1")
                    .set_body_json(
                        json!([{"repo_id":id, "file_path":"private.rs","snippet":"private"}]),
                    ),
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
        let id = if owner == "alice" { 1 } else { 2 };
        Mock::given(method("GET")).and(path(format!("/api/v1/repos/{owner}/same/search/commits")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "commits":[{"sha":if owner == "alice" {"a".repeat(40)} else {"b".repeat(40)}, "date":"2026-01-01T12:00:00Z", "message":"hit"}],
                "total":1, "truncated":false, "scan_bounded":true,"repository_id":id,"scope_guarded":true
            }))).mount(&server).await;
        Mock::given(method("GET")).and(path(format!("/api/v1/repos/{owner}/same")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":id,"owner_id":1,"name":"same","is_private":false,"default_branch":"main","stars_count":0,"forks_count":0}))).mount(&server).await;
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
    assert_eq!(value[0]["sha"], "b".repeat(40));
}

#[tokio::test]
async fn multi_commit_order_accepts_case_insensitive_direction() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (owner, date) in [
        ("alice", "2026-02-01T00:00:00Z"),
        ("bob", "2026-01-01T00:00:00Z"),
    ] {
        let id = if owner == "alice" { 1 } else { 2 };
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/repos/{owner}/same/search/commits")))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"commits":[{"sha":if owner == "alice" {"a".repeat(40)} else {"b".repeat(40)},"date":date}],"total":1,"truncated":false,"scan_bounded":true,"repository_id":id,"scope_guarded":true}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET")).and(path(format!("/api/v1/repos/{owner}/same")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":id,"owner_id":1,"name":"same","is_private":false,"default_branch":"main","stars_count":0,"forks_count":0}))).mount(&server).await;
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
async fn multi_commit_query_order_controls_global_pagination() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (owner, date) in [
        ("alice", "2026-02-01T00:00:00Z"),
        ("bob", "2026-01-01T00:00:00Z"),
    ] {
        let id = if owner == "alice" { 1 } else { 2 };
        Mock::given(path(format!("/api/v1/repos/{owner}/same")))
            .respond_with(repo_response("same", id))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/repos/{owner}/same/search/commits")))
            .and(query_param("q", "ORDER:\"ASC\""))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "commits":[{"sha":if owner == "alice" {"a".repeat(40)} else {"b".repeat(40)},"date":date}],
                "total":1,"truncated":false,"scan_bounded":true,"repository_id":id,"scope_guarded":true
            })))
            .mount(&server).await;
    }
    for (page, expected) in [("1", "bob/same"), ("2", "alice/same")] {
        let output = command(
            &server,
            &home,
            &[
                "search",
                "commits",
                "ORDER:\"ASC\"",
                "--scope-repo",
                "alice/same",
                "--scope-repo",
                "bob/same",
                "--limit",
                "1",
                "--page",
                page,
                "--json",
            ],
        )
        .assert()
        .success();
        let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(value["results"][0]["repository"], expected);
        assert_eq!(value["total"], 2);
    }
}

#[tokio::test]
async fn multi_commit_rejects_oversized_response_before_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_repo(&server, "alice", "busy").await;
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
    mount_repo(&server, "alice", "old").await;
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

#[tokio::test]
async fn multi_commit_requires_a_valid_commit_identity() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_repo(&server, "alice", "demo").await;
    Mock::given(method("GET")).and(path("/api/v1/repos/alice/demo/search/commits"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"commits":[{"message":"hidden"}], "total":1, "truncated":false, "scan_bounded":true,"repository_id":1,"scope_guarded":true}))).mount(&server).await;
    let out = command(
        &server,
        &home,
        &["search", "commits", "--scope-repo", "alice/demo", "--json"],
    )
    .assert()
    .failure()
    .stdout("");
    assert!(!String::from_utf8_lossy(&out.get_output().stderr).contains("hidden"));
}
