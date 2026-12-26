//! Client-side recovery preconditions that must run before mutation.
use assert_cmd::Command;
use serde_json::json;
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

fn command() -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .env_remove("IFG_NO_INPUT");
    command
}

#[tokio::test]
async fn old_server_never_receives_partial_new_discussion_or_attachment_writes() {
    let server = MockServer::start().await;
    let config = tempfile::tempdir().unwrap();
    let file = config.path().join("allowed.txt");
    std::fs::write(&file, "test preflight").unwrap();
    for resource in ["issues", "pulls"] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/repos/owner/repo/{resource}/1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 31, "number":1, "repo_id":7, "state":"closed",
                "updated_at":"2026-12-26T00:00:00Z"
            })))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/owner/repo"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id":7,"default_branch":"main"})),
        )
        .mount(&server)
        .await;
    for args in [
        vec!["issue", "reopen", "1", "--comment", "will not post"],
        vec!["pr", "reopen", "1", "--comment", "will not post"],
        vec!["issue", "lock", "1", "--reason", "spam"],
        vec!["pr", "lock", "1", "--reason", "spam"],
        vec!["issue", "create", "--recover"],
        vec!["pr", "create", "--recover"],
        vec!["issue", "edit", "1", "--attach", file.to_str().unwrap()],
        vec![
            "pr",
            "create",
            "--base",
            "main",
            "--head",
            "feature",
            "--title",
            "T",
            "--attach",
            file.to_str().unwrap(),
        ],
        vec!["pr", "review", "1", "--attach", file.to_str().unwrap()],
    ] {
        command()
            .env("IRONFORGE_URL", server.uri())
            .env("IRONFORGE_PAT", "fixture-auth")
            .env("IRONFORGE_CONFIG_DIR", config.path())
            .args(["--no-input", "-R", "owner/repo"])
            .args(&args)
            .assert()
            .failure();
    }
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|request| request.method == "GET"));
}

#[test]
fn risky_combinations_are_rejected_during_local_validation() {
    for args in [
        vec!["issue", "edit", "1", "2", "--attach", "missing.txt"],
        vec![
            "pr",
            "review",
            "1",
            "--attach",
            "missing.txt",
            "--idempotency-key",
            "key",
        ],
        vec!["pr", "create", "--recover", "--idempotency-key", "key"],
        vec!["pr", "create", "--recover", "--fill"],
        vec!["pr", "create", "--recover", "--fill-first"],
        vec!["pr", "create", "--recover", "--fill-verbose"],
        vec![
            "pr",
            "comment",
            "1",
            "--delete-last",
            "--attach",
            "missing.txt",
        ],
        vec!["issue", "lock", "1", "--reason", "invalid"],
    ] {
        command()
            .args([
                "--no-input",
                "--host",
                "http://127.0.0.1:1",
                "-R",
                "owner/repo",
            ])
            .args(&args)
            .assert()
            .code(2);
    }
}

#[test]
fn recovery_attachments_are_reported_as_writes() {
    for kind in ["issue", "pr"] {
        let result = command()
            .args(["schema", kind, "attachment", "resume"])
            .assert()
            .success();
        let output: serde_json::Value =
            serde_json::from_slice(&result.get_output().stdout).unwrap();
        let command = &output["commands"][0];
        assert_eq!(command["effect"], "write");
        assert_eq!(command["jsonl_supported"], true);
        assert_eq!(command["accepts_idempotency_key"], false);
    }
}
