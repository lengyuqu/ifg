//! Exercise the real CLI parser, output streams, and discovery GET requests.
use std::process::Output;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const COLLAB: &str = "/api/v1/repos/a/r/collaboration";
const PAT: &str = "ifp_private_token_for_batch_test";

fn cli(home: &TempDir) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .current_dir(home.path())
        .env("IRONFORGE_CONFIG_DIR", home.path().join("config"))
        .env_remove("IRONFORGE_PAT")
        .env_remove("IRONFORGE_URL")
        .env_remove("IRONFORGE_TOKEN")
        .env_remove("IRONFORGE_HOST")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .env_remove("RUST_LOG")
        .env("IFG_NO_INPUT", "1");
    command
}

fn remote(home: &TempDir, server: &MockServer) -> Command {
    let mut command = cli(home);
    command
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", PAT)
        .args(["-R", "a/r", "collab", "resume"]);
    command
}

fn report(out: &Output) -> Value {
    assert!(out.stderr.is_empty(), "unexpected stderr: {:?}", out.stderr);
    serde_json::from_slice(&out.stdout).expect("one JSON report")
}

fn error(out: &Output) -> Value {
    assert!(out.stdout.is_empty(), "unexpected stdout: {:?}", out.stdout);
    let stderr = std::str::from_utf8(&out.stderr).unwrap();
    let payload: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    payload["error"].clone()
}

async fn get(server: &MockServer, route: &str, status: u16, payload: Value) {
    Mock::given(method("GET"))
        .and(path(format!("{COLLAB}/{route}")))
        .and(header("authorization", format!("Bearer {PAT}")))
        .respond_with(ResponseTemplate::new(status).set_body_json(payload))
        .expect(1)
        .mount(server)
        .await;
}

#[test]
fn rejects_invalid_scopes_and_output_before_context_resolution() {
    let home = TempDir::new().unwrap();
    let bad: &[&[&str]] = &[
        &["resume"],
        &["resume", "--batch", "missing", "--group", "g1"],
        &["resume", "--task", "t1", "--group", "g1"],
        &["resume", "--task", "t1", "--stage", "combine"],
        &["resume", "--group", "g1", "--item", "A1"],
        &["resume", "--task", "t1", "--session-file", "missing"],
        &["resume", "--task", "t1", "--summary", "--json"],
        &["resume", "--batch", "missing", "--repo", "a/r"],
        &["verify", "--group", "g1"],
        &["verify", "--batch", "missing", "--stage", "wrong"],
        &["verify", "--batch", "missing", "--item", ""],
        &["verify", "--batch", "missing", "--jsonl"],
        &["verify", "--batch", "missing", "--fields", "verdict"],
        &["verify", "--batch", "missing", "--jq", ".verdict"],
        &["verify", "--batch", "missing", "--template", "{{.verdict}}"],
        &["verify", "--batch", "missing", "--items"],
        &["verify", "--batch", "missing", "--list-fields"],
        &["verify", "--batch", "missing", "--strict-fields"],
    ];
    for args in bad {
        let out = cli(&home).arg("collab").args(*args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}, stderr: {:?}",
            out.stderr
        );
        assert_eq!(error(&out)["kind"], "usage", "{args:?}");
    }
    let out = cli(&home)
        .args([
            "collab",
            "verify",
            "--batch",
            "missing",
            "--stage",
            "x\u{1b}\nsecret",
        ])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(!stderr.contains("secret") && !stderr.contains('\u{1b}'));
    assert!(!home.path().join("config").exists());
}

#[tokio::test]
async fn offline_discovery_skips_credentials_context_and_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (flag, id) in [("--task", "t1"), ("--group", "g1")] {
        let result = remote(&home, &server)
            .env("IRONFORGE_PAT", "")
            .args([flag, id, "--offline", "--no-input", "--json"])
            .assert()
            .success();
        let report = report(result.get_output());
        assert_eq!(report["schema"], "ifg.collab.report/1");
        assert_eq!(report["discovery"]["id"], id);
        assert_eq!(report["scope"]["kind"], "discovery");
        assert_eq!(report["scope"]["known"], false);
        assert_eq!(report["verdict"], "unknown");
        assert_eq!(report["complete"], false);
        assert_eq!(report["counts"]["required"], Value::Null);
        assert_eq!(report["counts"]["located"], 0);
        assert_eq!(report["reasons"][1]["code"], "OFFLINE");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(!home.path().join("config").exists());
}

#[tokio::test]
async fn group_discovery_reads_pages_in_order_and_reports_visible_links() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let first = json!({
        "id": "g1", "version": 2, "description": format!("{PAT}\u{1b}\nprivate group notes"),
        "links": {"items": [{
            "id": "l1", "target_repo": {"owner": "a", "name": "r", "id": 12},
            "task": {"id": "t1", "status": "done", "title": "/private/repo"}
        }], "next_cursor": "page+2", "has_more": true}
    });
    get(&server, "groups/g1", 200, first).await;
    Mock::given(method("GET"))
        .and(path(format!("{COLLAB}/groups/g1/links")))
        .and(query_param("cursor", "page+2"))
        .respond_with(ResponseTemplate::new(200).append_header("x-test-secret", PAT).set_body_json(json!({
            "items": [{"id": "l2", "target_repo": {"owner": "b", "name": "other", "id": 13}}],
            "next_cursor": null, "has_more": false
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = remote(&home, &server)
        .env("RUST_LOG", "debug")
        .args(["--group", "g1", "-vv"])
        .assert()
        .success();
    let stdout = std::str::from_utf8(&result.get_output().stdout).unwrap();
    for secret in [PAT, "private group notes", "/private/repo", "page+2"] {
        assert!(!stdout.contains(secret));
    }
    let report = report(result.get_output());
    assert_eq!(report["discovery"]["links_complete"], true);
    assert_eq!(report["counts"]["located"], 2);
    assert_eq!(report["counts"]["required"], Value::Null);
    assert_eq!(report["items"][0]["id"], "l1");
    assert_eq!(report["items"][0]["task_id"], "t1");
    assert_eq!(report["items"][0]["declared_status"], "done");
    assert_eq!(report["items"][0]["verdict"], "unknown");
    assert_eq!(report["items"][1]["id"], "l2");
    assert_eq!(report["items"][1]["repo"], "b/other");
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|request| request.method.as_str() == "GET"));
}

#[tokio::test]
async fn group_discovery_retains_visible_links_when_cursor_repeats() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    get(
        &server,
        "groups/g1",
        200,
        json!({
            "id": "g1", "links": {"items": [{"id": "l1"}], "next_cursor": "next", "has_more": true}
        }),
    )
    .await;
    get(
        &server,
        "groups/g1/links",
        200,
        json!({
            "items": [{"id": "l2"}], "next_cursor": "next", "has_more": true
        }),
    )
    .await;
    let result = remote(&home, &server)
        .args(["--group", "g1"])
        .assert()
        .success();
    let report = report(result.get_output());
    assert_eq!(report["discovery"]["links_complete"], false);
    assert_eq!(report["counts"]["located"], 2);
    assert_eq!(
        report["reasons"][1],
        json!({"code": "PAGINATION_INCOMPLETE", "section": "links"})
    );
}

#[tokio::test]
async fn task_discovery_preserves_declared_state_and_partial_sections() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    get(
        &server,
        "tasks/t1",
        200,
        json!({
            "id": "t1", "status": "done", "version": 2, "owner_session_id": "session",
            "description": "private details", "branch": "/private", "session_secret": PAT,
        }),
    )
    .await;
    get(
        &server,
        "tasks/t1/completion-status",
        200,
        json!({
            "task_id": "t1", "task_version": 2, "overall": "incomplete",
            "declared_done_without_evidence": true, "conditions": [
                {"id": "ci_passed", "status": "unknown", "detail": PAT},
            ],
            "defined": {"condition_set_version": 3, "overall": "unsatisfied", "conditions": [
                {"id": "reviewed", "status": "unsatisfied", "params": {"note": "private details"}},
            ]},
        }),
    )
    .await;
    get(
        &server,
        "tasks/t1/dependencies",
        403,
        json!({
            "error": {"code": "FORBIDDEN", "message": PAT},
        }),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(format!("{COLLAB}/tasks/t1/work-packages")))
        .and(query_param("limit", "100"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{"id": "p1", "goal": "/private", "revision": 1}], "next_cursor": null,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = remote(&home, &server)
        .args(["--task", "t1", "--no-input", "--json"])
        .assert()
        .success();
    let stdout = std::str::from_utf8(&result.get_output().stdout).unwrap();
    for secret in [PAT, "private details", "/private"] {
        assert!(!stdout.contains(secret));
    }
    let report = report(result.get_output());
    let item = &report["items"][0];
    assert_eq!(item["declared_status"], "done");
    assert_eq!(item["owner"], "session");
    assert_eq!(item["verdict"], "unknown");
    assert_eq!(item["completion"]["default"]["overall"], "incomplete");
    assert_eq!(item["completion"]["defined"]["overall"], "unsatisfied");
    assert!(item["dependencies"].is_null());
    assert_eq!(item["work_packages_complete"], true);
    assert_eq!(item["work_packages"][0]["id"], "p1");
    assert_eq!(
        report["reasons"][1],
        json!({"code": "ACCESS_DENIED", "http_status": 403, "section": "dependencies"})
    );
}

#[tokio::test]
async fn discovery_entry_failure_preserves_exit_class_and_omits_server_body() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    get(
        &server,
        "tasks/t1",
        403,
        json!({
            "error": {"code": "FORBIDDEN", "message": PAT, "hint": "private text"},
        }),
    )
    .await;
    get(
        &server,
        "groups/g1",
        404,
        json!({"error": {"code": "NOT_FOUND", "message": PAT}}),
    )
    .await;
    let absent = remote(&home, &server)
        .args(["--group", "g1"])
        .assert()
        .code(8);
    assert_eq!(error(absent.get_output())["kind"], "not_found");
    let denied = remote(&home, &server)
        .args(["--task", "t1"])
        .assert()
        .code(4);
    let err = error(denied.get_output());
    assert_eq!(err["kind"], "auth");
    assert_eq!(err["http_status"], 403);
    let stderr = String::from_utf8_lossy(&denied.get_output().stderr);
    assert!(!stderr.contains(PAT) && !stderr.contains("private text"));
}

#[test]
fn summary_is_human_readable_and_default_errors_stay_machine_readable() {
    let home = TempDir::new().unwrap();
    let summary = cli(&home)
        .args([
            "collab",
            "resume",
            "--group",
            "g1",
            "--offline",
            "--summary",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&summary.get_output().stdout);
    assert!(
        stdout.contains("Visible group g1")
            && stdout.contains("scope unknown")
            && stdout.contains("OFFLINE")
    );
    assert!(serde_json::from_str::<Value>(&stdout).is_err());
    let invalid = cli(&home)
        .args(["collab", "resume", "--group", ""])
        .assert()
        .code(2);
    assert_eq!(error(invalid.get_output())["kind"], "usage");
}

#[path = "batch_p21/audit.rs"]
mod audit;

#[path = "batch_p22/bundle.rs"]
mod bundle;
