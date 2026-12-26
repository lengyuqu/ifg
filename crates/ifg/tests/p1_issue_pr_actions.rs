use assert_cmd::Command;
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn command(server: &MockServer, home: &TempDir, args: &[&str]) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["-R", "alice/demo", "--no-input"])
        .args(args);
    cmd
}

#[tokio::test]
async fn batch_issue_body_stdin_is_read_once_and_bom_removed() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for number in 1..=2 {
        let route = format!("/api/v1/repos/alice/demo/issues/{number}");
        let issue = json!({"id":number,"repo_id":1,"number":number,"title":"issue", "body":"text", "state":"open", "author_id":1, "labels":"[]", "assignees":[], "updated_at":"2026-01-01T00:00:01Z", "created_at":"2026-01-01T00:00:00Z"});
        Mock::given(method("GET"))
            .and(path(&route))
            .respond_with(ResponseTemplate::new(200).set_body_json(issue.clone()))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path(&route))
            .and(body_json(
                json!({"body":"text", "expected_updated_at":"2026-01-01T00:00:01Z"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(issue))
            .expect(1)
            .mount(&server)
            .await;
    }
    command(
        &server,
        &home,
        &["issue", "edit", "1", "2", "--body-file", "-"],
    )
    .write_stdin("\u{feff}text")
    .assert()
    .success();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/6/reviews"))
        .and(body_json(json!({"action":"approve", "body":""})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":2})))
        .expect(1)
        .mount(&server)
        .await;
    command(
        &server,
        &home,
        &["pr", "review", "6", "--approve", "--body-file", "-"],
    )
    .write_stdin("")
    .assert()
    .success();
}

#[tokio::test]
async fn review_file_and_invalid_inputs_never_write() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let file = home.path().join("review");
    std::fs::write(&file, "\u{feff}hello").unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/reviews"))
        .and(body_json(json!({"action":"approve", "body":"hello"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":1})))
        .expect(1)
        .mount(&server)
        .await;
    command(
        &server,
        &home,
        &[
            "pr",
            "review",
            "5",
            "--approve",
            "--body-file",
            file.to_str().unwrap(),
        ],
    )
    .assert()
    .success();
    std::fs::write(&file, [0xff]).unwrap();
    command(
        &server,
        &home,
        &["pr", "review", "5", "--body-file", file.to_str().unwrap()],
    )
    .assert()
    .failure();
    command(
        &server,
        &home,
        &["issue", "edit", "1", "--body-file", file.to_str().unwrap()],
    )
    .assert()
    .failure();
    command(
        &server,
        &home,
        &[
            "pr",
            "review",
            "5",
            "--body-file",
            "/definitely-not-a-p1b-file",
        ],
    )
    .assert()
    .failure();
    command(
        &server,
        &home,
        &["issue", "edit", "1", "--body", "x", "--body-file", "-"],
    )
    .assert()
    .failure();
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method != "GET")
            .count(),
        1
    );
}

#[tokio::test]
async fn discussion_lock_requires_capability_and_sends_only_supported_writes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"supports_discussion_lock": true})),
        )
        .mount(&server)
        .await;
    for (verb, locked, name) in [("PUT", true, "lock"), ("DELETE", false, "unlock")] {
        Mock::given(method(verb))
            .and(path("/api/v1/repos/alice/demo/pulls/5/lock"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"discussion_locked": locked, "changed": true})),
            )
            .expect(1)
            .mount(&server)
            .await;
        command(&server, &home, &["pr", name, "5", "--json"])
            .assert()
            .success();
    }
    let legacy = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&legacy)
        .await;
    command(&legacy, &home, &["pr", "lock", "5"])
        .assert()
        .failure();
    assert!(legacy
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.method == "GET"));
}

#[tokio::test]
async fn close_branch_refuses_server_without_repository_identity_guard() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let sha = "1111111111111111111111111111111111111111";
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number":5, "repo_id":1, "state":"open", "head_repo_id":null,
            "head_branch":"feature", "head_sha":sha
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":1, "archived":false, "default_branch":"main",
            "viewer_can_write":true, "supports_guarded_branch_delete":true
        })))
        .mount(&server)
        .await;
    command(
        &server,
        &home,
        &["pr", "close", "5", "--delete-branch", "--yes"],
    )
    .assert()
    .failure();
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.method == "GET"));
}

#[tokio::test]
async fn close_branch_targets_the_fork_and_pins_the_commit() {
    use wiremock::matchers::query_param;
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let sha = "1111111111111111111111111111111111111111";
    let pr = json!({"number":5, "repo_id":1, "state":"open", "head_repo_id":2, "head_repo_owner":"bob", "head_repo_name":"fork", "head_branch":"feature/x", "head_sha":sha});
    let mut closed = pr.clone();
    closed["state"] = json!("closed");
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr))
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/repos/bob/fork"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":2,"archived":false,"default_branch":"main","viewer_can_write":true,"supports_guarded_branch_delete":true,"supports_branch_delete_repo_id":true}))).mount(&server).await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .and(body_json(json!({"state":"closed"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(closed))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/bob/fork/branches/feature/x"))
        .and(query_param("expected_sha", sha))
        .and(query_param("expected_repo_id", "2"))
        .and(query_param("dry_run", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dry_run":true})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/bob/fork/branches/feature/x"))
        .and(query_param("expected_sha", sha))
        .and(query_param("expected_repo_id", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"deleted":true})))
        .expect(1)
        .up_to_n_times(1)
        .with_priority(10)
        .mount(&server)
        .await;
    command(
        &server,
        &home,
        &["pr", "close", "5", "--delete-branch", "--yes", "--json"],
    )
    .assert()
    .success();
    let requests = server.received_requests().await.unwrap();
    assert!(!requests.iter().any(|r| r.method == "DELETE"
        && r.url
            .path()
            .starts_with("/api/v1/repos/alice/demo/branches")));
}

#[tokio::test]
async fn issue_close_metadata_is_one_write_and_legacy_server_is_not_written() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"supports_issue_close_metadata":true,"updated_at":"2026-01-01T00:00:00Z"}),
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST")).and(path("/api/v1/repos/alice/demo/issues/1/close"))
        .and(body_json(json!({"expected_updated_at":"2026-01-01T00:00:00Z","expected_snapshot":{"supports_issue_close_metadata":true,"updated_at":"2026-01-01T00:00:00Z"},"reason":"duplicate","duplicate_of":{"owner":"bob","repo":"other","number":7},"comment":"duplicate"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"number":1,"state":"closed","close_reason":"duplicate"}))).expect(1).mount(&server).await;
    command(
        &server,
        &home,
        &[
            "issue",
            "close",
            "1",
            "--duplicate-of",
            "bob/other#7",
            "--comment",
            "duplicate",
            "--json",
        ],
    )
    .assert()
    .success();
    let legacy = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/issues/1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"updated_at":"2026-01-01T00:00:00Z"})),
        )
        .mount(&legacy)
        .await;
    command(&legacy, &home, &["issue", "close", "1", "--comment", "x"])
        .assert()
        .failure();
    assert!(legacy
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.method == "GET"));
}

#[tokio::test]
async fn pr_close_comment_uses_atomic_endpoint_only_after_capability_check() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"supports_close_with_comment":true,"updated_at":"2026-01-01T00:00:00Z"}),
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/close"))
        .and(body_json(
            json!({"expected_updated_at":"2026-01-01T00:00:00Z","expected_snapshot":{"supports_close_with_comment":true,"updated_at":"2026-01-01T00:00:00Z"},"comment":"done"}),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"number":5,"state":"closed"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    command(
        &server,
        &home,
        &["pr", "close", "5", "--comment", "done", "--json"],
    )
    .assert()
    .success();
    let legacy = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"updated_at":"2026-01-01T00:00:00Z"})),
        )
        .mount(&legacy)
        .await;
    command(&legacy, &home, &["pr", "close", "5", "--comment", "done"])
        .assert()
        .failure();
    assert!(legacy
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.method == "GET"));
}

#[tokio::test]
async fn branch_advance_keeps_closed_pr_and_reports_recovery_without_deleting() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let sha = "1111111111111111111111111111111111111111";
    let pr = json!({"number":5,"repo_id":1,"state":"open","head_repo_id":null,"head_branch":"topic","head_sha":sha});
    let mut closed = pr.clone();
    closed["state"] = json!("closed");
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr))
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/repos/alice/demo")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1,"archived":false,"default_branch":"main","viewer_can_write":true,"supports_guarded_branch_delete":true,"supports_branch_delete_repo_id":true}))).mount(&server).await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(closed))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/branches/topic"))
        .respond_with(ResponseTemplate::new(409).set_body_json(
            json!({"error":{"code":"CONFLICT","reason":"REF_ADVANCED","message":"branch moved"}}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let result = command(
        &server,
        &home,
        &["pr", "close", "5", "--delete-branch", "--yes", "--json"],
    )
    .assert()
    .failure();
    let stdout: serde_json::Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(stdout["pull_request"]["state"], "closed");
    assert_eq!(stdout["branch_deletion"]["ok"], false);
    assert!(stdout["branch_deletion"]["recovery"]
        .as_str()
        .unwrap()
        .contains("retry"));
    let deletes: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method == "DELETE")
        .collect();
    assert_eq!(deletes.len(), 1);
    assert!(deletes[0].url.query().unwrap().contains("dry_run=true"));
}

#[tokio::test]
async fn branch_cleanup_refuses_a_single_idempotency_key_before_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    command(
        &server,
        &home,
        &[
            "--idempotency-key",
            "retry-1",
            "pr",
            "close",
            "5",
            "--delete-branch",
            "--yes",
        ],
    )
    .assert()
    .failure()
    .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn fork_source_without_write_access_refuses_before_closing() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let pr = json!({"number":5,"repo_id":1,"state":"open","head_repo_id":2,"head_repo_owner":"bob","head_repo_name":"fork","head_branch":"topic","head_sha":"1111111111111111111111111111111111111111"});
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr))
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/repos/bob/fork"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":2,"archived":false,"default_branch":"main","viewer_can_write":false,"supports_guarded_branch_delete":true,"supports_branch_delete_repo_id":true}))).mount(&server).await;
    command(
        &server,
        &home,
        &["pr", "close", "5", "--delete-branch", "--yes"],
    )
    .assert()
    .failure()
    .code(4);
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|request| request.method == "GET"));
}

#[tokio::test]
async fn discussion_lock_supports_jsonl_fields_and_jq() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"supports_discussion_lock":true})),
        )
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/lock"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"discussion_locked":true,"changed":true})),
        )
        .mount(&server)
        .await;
    let out = command(
        &server,
        &home,
        &[
            "pr",
            "lock",
            "5",
            "--jsonl",
            "--fields",
            "discussion_locked",
        ],
    )
    .assert()
    .success();
    let value: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value, json!({"discussion_locked":true}));
    if std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        let out = command(
            &server,
            &home,
            &["pr", "lock", "5", "--jq", ".discussion_locked"],
        )
        .assert()
        .success();
        assert_eq!(
            String::from_utf8_lossy(&out.get_output().stdout).trim(),
            "true"
        );
    }
}
