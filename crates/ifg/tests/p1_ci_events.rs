//! P1 C-group regressions: workflow source view, CI view/run/delete
//! extensions, environment/retention config, secret batch import, cache
//! filters and `events wait`. All tests use a local mock server and assert
//! both the wire contract and the safety decisions before any write.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_partial_json, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

struct Seq {
    responses: Mutex<VecDeque<ResponseTemplate>>,
    last: ResponseTemplate,
}

impl Seq {
    fn new(mut items: Vec<ResponseTemplate>) -> Self {
        let last = items.pop().unwrap_or_else(|| ResponseTemplate::new(200));
        Self {
            responses: Mutex::new(items.into_iter().collect()),
            last,
        }
    }
}

impl Respond for Seq {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        let mut queue = self.responses.lock().unwrap();
        queue.pop_front().unwrap_or_else(|| self.last.clone())
    }
}

fn ifg(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .timeout(Duration::from_secs(20))
        .args(["-R", "alice/demo"]);
    cmd
}

fn stdout(assert: &assert_cmd::assert::Assert) -> String {
    String::from_utf8_lossy(&assert.get_output().stdout).into_owned()
}

fn stderr(assert: &assert_cmd::assert::Assert) -> String {
    String::from_utf8_lossy(&assert.get_output().stderr).into_owned()
}

fn workflow(id: &str, name: &str) -> Value {
    json!({
        "id": id,
        "path": id,
        "name": name,
        "format": "gitea_actions",
        "triggers": {"events": ["workflow_dispatch"], "schedules": [], "push_branches": []},
        "manual": "dispatch",
        "inputs": [],
        "jobs": ["build"],
        "enabled": true,
        "version": 1,
        "can_run": true
    })
}

fn blob_body(path: &str, content: &str, encoding: &str, binary: bool) -> Value {
    json!({
        "path": path,
        "sha": "blobsha",
        "commit_sha": SHA,
        "size": if encoding == "base64" { 3 } else { content.len() },
        "content": content,
        "encoding": encoding,
        "is_binary": binary
    })
}

fn page(data: Value) -> Value {
    json!({
        "data": data,
        "pagination": {
            "page": 1, "per_page": 100, "total": 1, "total_pages": 1,
            "has_next": false, "has_prev": false
        },
        "applied_filters": ["user", "created_after", "created_before"]
    })
}

fn pipeline(id: i64, status: &str) -> Value {
    json!({
        "id": id,
        "repo_id": 1,
        "commit_sha": SHA,
        "ref_name": "refs/heads/main",
        "status": status,
        "trigger_type": "push",
        "workflow_id": null,
        "triggered_by": 7,
        "triggered_by_username": "alice",
        "started_at": null,
        "finished_at": null,
        "created_at": "2026-12-22T10:00:00Z",
        "attempt": 1,
        "attempt_source": {"kind": "initial"},
        "attempt_count": 1
    })
}

fn detail_with_log(status: &str, log: &str) -> Value {
    json!({
        "pipeline": {
            "id": 7,
            "repo_id": 1,
            "commit_sha": SHA,
            "ref_name": "refs/heads/main",
            "status": status,
            "trigger_type": "push",
            "workflow_id": null,
            "triggered_by": null,
            "started_at": null,
            "finished_at": null,
            "created_at": "2026-12-22T10:00:00Z"
        },
        "stages": [{
            "stage": {
                "id": 1, "pipeline_id": 7, "name": "test", "stage_order": 0,
                "status": status, "started_at": null, "finished_at": null
            },
            "jobs": [
                {"id": 10, "stage_id": 1, "name": "build", "status": "failed",
                 "exit_code": 1, "log": log, "failure_summary": null},
                {"id": 11, "stage_id": 1, "name": "build", "status": "success",
                 "exit_code": 0, "log": "second", "failure_summary": null},
                {"id": 12, "stage_id": 1, "name": "lint", "status": "success",
                 "exit_code": 0, "log": "lint-log\n", "failure_summary": null}
            ]
        }]
    })
}

#[tokio::test]
async fn workflow_view_yaml_pins_commit_encodes_path_and_refuses_ambiguous_names() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "commit_sha": SHA,
            "workflows": [
                workflow(".gitea/workflows/a b.yml", "CI"),
                workflow(".gitea/workflows/c.yml", "CI")
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/demo/blob/.gitea/workflows/a%20b.yml",
        ))
        .and(query_param("ref", SHA))
        .respond_with(ResponseTemplate::new(200).set_body_json(blob_body(
            ".gitea/workflows/a b.yml",
            "name: CI\non: push\n",
            "utf-8",
            false,
        )))
        .expect(1)
        .mount(&server)
        .await;

    // Duplicate display names are refused; no blob read is attempted.
    let ambiguous = ifg(&server, &home)
        .args(["workflow", "view", "CI", "--yaml"])
        .assert()
        .code(2);
    assert!(
        stderr(&ambiguous).contains("ambiguous"),
        "{}",
        stderr(&ambiguous)
    );
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .all(|request| !request.url.path().contains("/blob/")),
        "blob read happened for an ambiguous name"
    );

    // The stable path wins; source bytes come from the parsed commit, even
    // though the workflow was requested by name/id without --ref.
    let output = ifg(&server, &home)
        .args(["workflow", "view", ".gitea/workflows/a b.yml", "--yaml"])
        .assert()
        .success();
    assert_eq!(stdout(&output), "name: CI\non: push\n");

    // Structured flags are rejected before any request.
    let server2 = MockServer::start().await;
    let rejected = ifg(&server2, &home)
        .args([
            "--json",
            "workflow",
            "view",
            ".gitea/workflows/a b.yml",
            "--yaml",
        ])
        .assert()
        .code(2);
    assert!(
        stderr(&rejected).contains("--yaml"),
        "{}",
        stderr(&rejected)
    );
    assert!(server2.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn workflow_view_yaml_uses_same_commit_on_branch_advance_and_refuses_binary() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let commit_a = "a".repeat(40);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .and(query_param("ref", "main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "commit_sha": commit_a,
            "workflows": [workflow(".ironforge-ci.yml", "CI")]
        })))
        .expect(1)
        .mount(&server)
        .await;
    // Only commit_a is served; asking the blob endpoint with `ref=main` would
    // not match and fail the test.
    let mut pinned_blob = blob_body(".ironforge-ci.yml", "stages: []\n", "utf-8", false);
    pinned_blob["commit_sha"] = json!(commit_a);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/blob/.ironforge-ci.yml"))
        .and(query_param("ref", &commit_a))
        .respond_with(ResponseTemplate::new(200).set_body_json(pinned_blob))
        .expect(1)
        .mount(&server)
        .await;
    let output = ifg(&server, &home)
        .args(["workflow", "view", "CI", "--ref", "main", "--yaml"])
        .assert()
        .success();
    assert_eq!(stdout(&output), "stages: []\n");

    // Binary content is refused rather than written to the terminal/pipe.
    let server2 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "commit_sha": SHA,
            "workflows": [workflow(".ironforge-ci.yml", "CI")]
        })))
        .mount(&server2)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/blob/.ironforge-ci.yml"))
        .respond_with(ResponseTemplate::new(200).set_body_json(blob_body(
            ".ironforge-ci.yml",
            "AAEC",
            "base64",
            true,
        )))
        .mount(&server2)
        .await;
    let binary = ifg(&server2, &home)
        .args(["workflow", "view", ".ironforge-ci.yml", "--yaml"])
        .assert()
        .code(1);
    assert!(stderr(&binary).contains("not text"), "{}", stderr(&binary));
    assert!(binary.get_output().stdout.is_empty());

    // Missing ref/list errors are explicit (exit 8).
    let server3 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(json!({"error": {"code": "NOT_FOUND", "message": "ref not found"}})),
        )
        .mount(&server3)
        .await;
    let missing = ifg(&server3, &home)
        .args(["workflow", "view", "CI", "--ref", "gone", "--yaml"])
        .assert()
        .code(8);
    assert!(stderr(&missing).contains("predate") || stderr(&missing).contains("no workflow"));
}

#[tokio::test]
async fn ci_view_job_log_web_and_attempt_contracts() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let log = "\u{1b}[31mfailed error\u{1b}[0m\nsecret=***\n";
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail_with_log("failed", log)))
        .mount(&server)
        .await;

    // --job selects by unique name and prints only that job.
    let by_job = ifg(&server, &home)
        .args(["ci", "view", "7", "--job", "lint"])
        .assert()
        .success();
    let text = stdout(&by_job);
    assert!(
        text.contains("| lint") && text.contains("| success"),
        "{text}"
    );
    assert!(!text.contains("build"), "{text}");

    // Duplicate names are refused before any mutation; --log uses ci logs'
    // header/sanitizer and exits 0 for a failed job's log, like ci logs does.
    let ambiguous = ifg(&server, &home)
        .args(["ci", "view", "7", "--job", "build"])
        .assert()
        .code(2);
    assert!(
        stderr(&ambiguous).contains("ambiguous"),
        "{}",
        stderr(&ambiguous)
    );

    let logged = ifg(&server, &home)
        .args(["ci", "view", "7", "--job", "10", "--log"])
        .assert()
        .success();
    let out = stdout(&logged);
    let err = stderr(&logged);
    assert!(
        out.contains("failed error") && out.contains("secret=***"),
        "{out:?}"
    );
    assert!(!out.contains('\u{1b}'), "{out:?}");
    assert!(err.contains("==> job 10 (build): failed, exit 1"), "{err}");
    assert!(
        !err.contains("failed error"),
        "log belongs on stdout: {err}"
    );
    assert!(!out.contains("second"));

    // --log with several jobs and no --job mirrors ci logs' selection error.
    let multi = ifg(&server, &home)
        .args(["ci", "view", "7", "--log"])
        .assert()
        .code(2);
    assert!(stderr(&multi).contains("pass --job"), "{}", stderr(&multi));

    // --log cannot be mixed with structured output; rejected before requests.
    let server_struct = MockServer::start().await;
    let rejected = ifg(&server_struct, &home)
        .args(["--json", "ci", "view", "7", "--log"])
        .assert()
        .code(2);
    assert!(stderr(&rejected).contains("--log"), "{}", stderr(&rejected));
    assert!(server_struct.received_requests().await.unwrap().is_empty());

    // --web prints the SPA URL and performs no HTTP request.
    let web = ifg(&server_struct, &home)
        .env("PATH", home.path())
        .args(["ci", "view", "7", "--web"])
        .assert()
        .success();
    assert!(
        stdout(&web).contains(&format!(
            "{}/alice/demo/pipelines?run=7",
            server_struct.uri()
        )),
        "{}",
        stdout(&web)
    );
    assert!(server_struct.received_requests().await.unwrap().is_empty());

    // --attempt selects a frozen snapshot and preserves old log/artifacts.
    let server2 = MockServer::start().await;
    let mut old = detail_with_log("failed", "old-attempt-log\n");
    old["pipeline"]["attempt"] = json!(1);
    old["pipeline"]["attempt_count"] = json!(2);
    old["pipeline"]["attempt_source"] =
        json!({"kind": "job_rerun", "job_id": 10, "job_name": "build", "pipeline_id": 7});
    old["historical"] = json!(true);
    old["artifacts"] = json!([{"id": 3, "job_id": 10, "name": "a.txt", "attempt": 1}]);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .and(query_param("attempt", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(old.clone()))
        .expect(2)
        .mount(&server2)
        .await;
    let attempt = ifg(&server2, &home)
        .args(["--json", "ci", "view", "7", "--attempt", "1"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout(&attempt)).unwrap();
    assert_eq!(value, old);

    let human = ifg(&server2, &home)
        .args(["ci", "view", "7", "--attempt", "1", "--job", "10", "--log"])
        .assert()
        .success();
    assert_eq!(stdout(&human), "old-attempt-log\n");
    assert!(stderr(&human).contains("==> job 10 (build): failed, exit 1"));

    // An old server ignores ?attempt= and omits pipeline.attempt: refuse.
    let server3 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail_with_log("success", "now")))
        .mount(&server3)
        .await;
    let ignored = ifg(&server3, &home)
        .args(["ci", "view", "7", "--attempt", "2"])
        .assert()
        .code(8);
    assert!(
        stderr(&ignored).contains("predate") && stderr(&ignored).contains("attempt"),
        "{}",
        stderr(&ignored)
    );
}

#[tokio::test]
async fn ci_runs_sends_user_and_created_filters_with_existing_filters_before_pagination() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let mut run = pipeline(7, "failed");
    run["workflow_id"] = json!(".ironforge-ci.yml");
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines"))
        .and(query_param("ref", "refs/heads/main"))
        .and(query_param("status", "failed"))
        .and(query_param("trigger", "push"))
        .and(query_param("commit", SHA))
        .and(query_param("workflow", ".ironforge-ci.yml"))
        .and(query_param("user", "alice"))
        .and(query_param("created_after", "2026-12-22T00:00:00Z"))
        .and(query_param("created_before", "2026-12-23T00:00:00Z"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(json!([run]))))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args([
            "--json",
            "ci",
            "runs",
            "--branch",
            "refs/heads/main",
            "--status",
            "failed",
            "--event",
            "push",
            "--commit",
            SHA,
            "--workflow",
            ".ironforge-ci.yml",
            "--user",
            "alice",
            "--created",
            "2026-12-22",
        ])
        .assert()
        .success();
    let items: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(items.as_array().unwrap().len(), 1);

    // Old server: missing triggered_by_username makes --user impossible to
    // verify; it must fail instead of showing possibly unfiltered rows.
    let server2 = MockServer::start().await;
    let mut old = pipeline(1, "success");
    old.as_object_mut().unwrap().remove("triggered_by_username");
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(json!([old]))))
        .mount(&server2)
        .await;
    let failed = ifg(&server2, &home)
        .args(["--json", "ci", "runs", "--user", "alice"])
        .assert()
        .code(8);
    assert!(
        stderr(&failed).contains("triggered_by_username") && stderr(&failed).contains("predate"),
        "{}",
        stderr(&failed)
    );

    // Old server ignoring --created: rows are filtered locally and a note is
    // printed; the wrong-day run never appears.
    let server3 = MockServer::start().await;
    let mut other_day = pipeline(2, "success");
    other_day["created_at"] = json!("2026-12-21T10:00:00Z");
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(page(json!([other_day, pipeline(1, "success")]))),
        )
        .mount(&server3)
        .await;
    let local = ifg(&server3, &home)
        .args(["--json", "ci", "runs", "--created", "2026-12-22"])
        .assert()
        .success();
    let items: Value = serde_json::from_str(&stdout(&local)).unwrap();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["id"], 1);
    assert!(
        stderr(&local).contains("filtered locally"),
        "{}",
        stderr(&local)
    );

    // Invalid date is a usage error before any request.
    let server4 = MockServer::start().await;
    let invalid = ifg(&server4, &home)
        .args(["ci", "runs", "--created", "yesterday"])
        .assert()
        .code(2);
    assert!(
        stderr(&invalid).contains("invalid date"),
        "{}",
        stderr(&invalid)
    );
    assert!(server4.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn ci_delete_requires_confirmation_refuses_active_and_maps_permissions() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let no_yes = ifg(&server, &home)
        .args(["--no-input", "ci", "delete", "7"])
        .assert()
        .code(2);
    assert!(stderr(&no_yes).contains("--yes"), "{}", stderr(&no_yes));
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 7, "deleted": true, "artifacts_deleted": 2
        })))
        .expect(1)
        .mount(&server)
        .await;
    let deleted = ifg(&server, &home)
        .args(["ci", "delete", "7", "--yes", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout(&deleted)).unwrap();
    assert_eq!(value["deleted"], true);
    assert_eq!(value["artifacts_deleted"], 2);

    for (status, code, body, needle) in [
        (
            409,
            1,
            json!({"error": {"code": "CONFLICT", "message": "pipeline is still active"}}),
            "still active",
        ),
        (
            403,
            4,
            json!({"error": {"code": "FORBIDDEN", "message": "write access denied"}}),
            "403",
        ),
        (
            405,
            8,
            json!({"error": {"code": "METHOD_NOT_ALLOWED", "message": "no"}}),
            "predate",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/api/v1/repos/alice/demo/pipelines/8"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
        let out = ifg(&server, &home)
            .args(["ci", "delete", "8", "--yes"])
            .assert()
            .code(code);
        assert!(
            stderr(&out).contains(needle),
            "status {status}: {}",
            stderr(&out)
        );
    }
}

#[tokio::test]
async fn ci_environment_and_retention_commands_wrap_existing_routes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let env = json!({
        "id": 4, "name": "prod", "protected": true,
        "required_approvals": 2, "allowed_approver_ids": [1, 2],
        "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z"
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/environments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([env])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/actions/environments"))
        .and(body_partial_json(json!({
            "name": "staging", "protected": true,
            "required_approvals": 1, "allowed_approver_ids": [1]
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 5, "name": "staging", "protected": true,
            "required_approvals": 1, "allowed_approver_ids": [1]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let created = ifg(&server, &home)
        .args([
            "ci",
            "environment",
            "create",
            "staging",
            "--protected",
            "--approver",
            "1",
            "--json",
        ])
        .assert()
        .success();
    assert!(stdout(&created).contains("\"id\": 5") || stdout(&created).contains("\"id\":5"));

    // Update resolves by name and PUTs the complete merged configuration.
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/actions/environments/4"))
        .and(body_partial_json(json!({
            "name": "production", "protected": true,
            "required_approvals": 2, "allowed_approver_ids": [1, 2]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 4, "name": "production", "protected": true,
            "required_approvals": 2, "allowed_approver_ids": [1, 2]
        })))
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home)
        .args([
            "ci",
            "environment",
            "update",
            "prod",
            "--name",
            "production",
        ])
        .assert()
        .success();

    // Client-side validation happens before any write.
    let server2 = MockServer::start().await;
    let bad = ifg(&server2, &home)
        .args([
            "ci",
            "environment",
            "create",
            "bad",
            "--protected",
            "--required-approvals",
            "2",
            "--approver",
            "1",
        ])
        .assert()
        .code(2);
    assert!(stderr(&bad).contains("exceeds"), "{}", stderr(&bad));
    assert!(server2.received_requests().await.unwrap().is_empty());

    // Delete needs --yes and resolves the id before asking for confirmation.
    let no_yes = ifg(&server, &home)
        .args(["--no-input", "ci", "environment", "delete", "prod"])
        .assert()
        .code(2);
    assert!(stderr(&no_yes).contains("--yes"), "{}", stderr(&no_yes));
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/actions/environments/4"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let deleted = ifg(&server, &home)
        .args(["ci", "environment", "delete", "4", "--yes", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout(&deleted)).unwrap();
    assert_eq!(value, json!({"id": 4, "deleted": true}));

    // Retention show / merged set / preview / cleanup.
    let server3 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/retention"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "artifact_retention_days": 30, "cache_retention_days": 7
        })))
        .mount(&server3)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/actions/retention"))
        .and(body_partial_json(json!({
            "artifact_retention_days": 30, "cache_retention_days": 14
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "artifact_retention_days": 30, "cache_retention_days": 14
        })))
        .expect(1)
        .mount(&server3)
        .await;
    let set = ifg(&server3, &home)
        .args(["--json", "ci", "retention", "set", "--cache-days", "14"])
        .assert()
        .success();
    assert!(stdout(&set).contains("14"));
    let missing_flag = ifg(&server3, &home)
        .args(["ci", "retention", "set"])
        .assert()
        .code(2);
    assert!(
        stderr(&missing_flag).contains("needs"),
        "{}",
        stderr(&missing_flag)
    );

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/retention/expired"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "artifact_retention_days": 30, "cache_retention_days": 14,
            "artifacts": [{"id": 9, "job_id": 2, "name": "old.bin", "size": 12, "expires_at": "2026-01-01T00:00:00Z"}],
            "caches": [], "artifact_count": 1, "cache_count": 0,
            "artifact_bytes": 12, "cache_bytes": 0
        })))
        .expect(1)
        .mount(&server3)
        .await;
    let preview = ifg(&server3, &home)
        .args(["ci", "retention", "preview", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout(&preview)).unwrap();
    assert_eq!(value["artifact_count"], 1);

    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/actions/retention/expired"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "artifacts_deleted": 1, "caches_deleted": 0, "failures": 0
        })))
        .expect(1)
        .mount(&server3)
        .await;
    let no_yes = ifg(&server3, &home)
        .args(["--no-input", "ci", "retention", "cleanup"])
        .assert()
        .code(2);
    assert!(stderr(&no_yes).contains("--yes"));
    ifg(&server3, &home)
        .args(["ci", "retention", "cleanup", "--yes"])
        .assert()
        .success();
}

#[tokio::test]
async fn secret_batch_import_validates_first_and_never_leaks_values() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let secret_a = "super-secret-value-A";
    let secret_b = "another-secret-B";
    let inputs = TempDir::new().unwrap();
    let file = inputs.path().join("secrets.env");
    std::fs::write(
        &file,
        format!("# comment\n\nexport SECRET_A=\"{secret_a}\"\nSECRET_B='{secret_b}'\n"),
    )
    .unwrap();
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/actions/secrets/SECRET_A"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "name": "SECRET_A", "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/actions/secrets/SECRET_B"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "name": "SECRET_B", "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args([
            "secret",
            "import",
            "--file",
            file.to_str().unwrap(),
            "--json",
        ])
        .assert()
        .success();
    let printed = format!("{}\n{}", stdout(&out), stderr(&out));
    assert!(!printed.contains(secret_a), "leaked A: {printed}");
    assert!(!printed.contains(secret_b), "leaked B: {printed}");
    let value: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(value["requested"], 2);
    assert_eq!(value["complete"], true);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    let bodies: String = requests
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    assert!(bodies.contains(secret_a) && bodies.contains(secret_b));
    // No local file written by the import contains a plaintext value.
    for entry in std::fs::read_dir(home.path()).unwrap().flatten() {
        if entry.path().is_file() {
            let bytes = std::fs::read(entry.path()).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(
                !text.contains(secret_a) && !text.contains(secret_b),
                "value leaked into {}",
                entry.path().display()
            );
        }
    }

    // An invalid second line aborts the whole import before any request; the
    // error never echoes the first value or the raw line.
    let server2 = MockServer::start().await;
    let bad = inputs.path().join("bad.env");
    std::fs::write(&bad, format!("FIRST={secret_a}\nnot a secret line\n")).unwrap();
    let rejected = ifg(&server2, &home)
        .args(["secret", "import", "--file", bad.to_str().unwrap()])
        .assert()
        .code(2);
    let text = format!("{}\n{}", stdout(&rejected), stderr(&rejected));
    assert!(!text.contains(secret_a), "leaked value: {text}");
    assert!(text.contains("line 2"), "{text}");
    assert!(server2.received_requests().await.unwrap().is_empty());

    // Duplicate names and short values are rejected completely as well.
    for (body, needle) in [
        ("A=value-one\nA=value-two\n", "more than once"),
        ("A=abc\n", "at least 4"),
        ("A=value-one\nBAD-NAME=value-two\n", "invalid"),
    ] {
        let server = MockServer::start().await;
        let path = inputs.path().join("invalid.env");
        std::fs::write(&path, body).unwrap();
        let out = ifg(&server, &home)
            .args(["secret", "import", "--file", path.to_str().unwrap()])
            .assert()
            .code(2);
        assert!(stderr(&out).contains(needle), "{}", stderr(&out));
        assert!(!stderr(&out).contains("value-one"));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    // Partial failure: complete summary on stdout, nonzero exit, no values.
    let server3 = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/actions/secrets/ONE"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_json(json!({"error": {"code": "INTERNAL", "message": "boom"}})),
        )
        .mount(&server3)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/actions/secrets/TWO"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "name": "TWO", "created_at": null, "updated_at": null
        })))
        .mount(&server3)
        .await;
    let partial_file = inputs.path().join("partial.env");
    std::fs::write(&partial_file, format!("ONE={secret_a}\nTWO={secret_b}\n")).unwrap();
    let partial = ifg(&server3, &home)
        .args([
            "secret",
            "set",
            "--file",
            partial_file.to_str().unwrap(),
            "--json",
        ])
        .assert()
        .code(1);
    let value: Value = serde_json::from_slice(&partial.get_output().stdout).unwrap();
    assert_eq!(value["requested"], 2);
    assert_eq!(value["complete"], false);
    assert_eq!(value["partial"], true);
    assert_eq!(value["succeeded"].as_array().unwrap().len(), 1);
    assert_eq!(value["failed"][0]["kind"], "server");
    let combined = format!("{}\n{}", stdout(&partial), stderr(&partial));
    assert!(!combined.contains(secret_a) && !combined.contains(secret_b));

    // Combining organization and environment scope is rejected before requests.
    let server4 = MockServer::start().await;
    let env_flag = ifg(&server4, &home)
        .args([
            "secret",
            "set",
            "A",
            "--org",
            "team",
            "--environment",
            "prod",
            "--stdin",
        ])
        .write_stdin("value")
        .assert()
        .code(2);
    assert!(
        stderr(&env_flag).contains("--environment"),
        "{}",
        stderr(&env_flag)
    );
    assert!(server4.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn cache_filters_refuse_unstored_dimensions_and_filter_time_locally() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let entry = |id: i64, created: &str| {
        json!({
            "id": id,
            "key_hash": "a".repeat(64),
            "size": 10,
            "created_at": created,
            "last_accessed_at": created,
            "expires_at": "2026-12-30T00:00:00Z"
        })
    };
    for (args, needle) in [
        (vec!["cache", "list", "--name", "my-key"], "SHA-256"),
        (vec!["cache", "list", "--key", "my-key"], "SHA-256"),
    ] {
        let out = ifg(&server, &home).args(args).assert().code(1);
        assert!(stderr(&out).contains(needle), "{}", stderr(&out));
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/caches"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            entry(1, "2026-12-20T00:00:00Z"),
            entry(2, "2026-12-22T10:00:00Z"),
            entry(3, "2026-12-22T11:00:00Z")
        ])))
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args([
            "--json",
            "cache",
            "list",
            "--created",
            "2026-12-22",
            "--limit",
            "1",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(value.as_array().unwrap().len(), 1);
    assert_eq!(value[0]["id"], 2);

    let server2 = MockServer::start().await;
    let invalid = ifg(&server2, &home)
        .args(["cache", "list", "--created", "bad-date"])
        .assert()
        .code(2);
    assert!(stderr(&invalid).contains("invalid date"));
    assert!(server2.received_requests().await.unwrap().is_empty());

    // Entries without created_at cannot satisfy --created: explicit error.
    let server3 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/caches"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 1, "key_hash": "a".repeat(64), "size": 1}
        ])))
        .mount(&server3)
        .await;
    let out = ifg(&server3, &home)
        .args(["cache", "list", "--created", "2026-12-22"])
        .assert()
        .code(1);
    assert!(stderr(&out).contains("created_at"), "{}", stderr(&out));
}

#[tokio::test]
async fn events_wait_pr_merge_reads_cursor_before_state_and_dedups_events() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .and(query_param_is_missing("since"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [],
            "next_cursor": 10,
            "timed_out": false,
            "retention_days": 7,
            "oldest_retained_at": null,
            "oldest_retained_id": null,
            "cursor_expired": false
        })))
        .expect(1)
        .mount(&server)
        .await;
    let open = json!({"id": 5, "number": 5, "state": "open", "title": "t"});
    let merged = json!({
        "id": 5, "number": 5, "state": "merged", "title": "t",
        "merged_at": "2026-12-24T00:00:00Z", "merge_commit_sha": SHA
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(Seq::new(vec![
            ResponseTemplate::new(200).set_body_json(open.clone()),
            ResponseTemplate::new(200).set_body_json(merged.clone()),
        ]))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .and(query_param("since", "10"))
        .and(query_param(
            "types",
            "pull_request.merged,pull_request.closed",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [
                {"id": 11, "type": "pull_request.merged", "created_at": "2026-12-24T00:00:00Z",
                 "payload": {"pull_request": {"number": 5, "merge_commit_sha": SHA}}}
            ],
            "next_cursor": 11,
            "timed_out": false,
            "retention_days": 7,
            "oldest_retained_at": null,
            "oldest_retained_id": 11,
            "cursor_expired": false
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["--json", "events", "wait", "--pr", "5", "--timeout", "5"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(value["state"], "merged");
    assert_eq!(value["matched"], true);
    assert_eq!(value["already_terminal"], false);
    assert_eq!(value["timed_out"], false);
    assert_eq!(value["event"]["id"], 11);
    assert_eq!(value["resource"]["kind"], "pr");
    assert_eq!(
        value["types"],
        json!(["pull_request.merged", "pull_request.closed"])
    );
    assert_eq!(value["resource_state"]["state"], "merged");

    // Ordering: cursor first, then initial PR state, then polling from cursor.
    let requests = server.received_requests().await.unwrap();
    let order: Vec<String> = requests
        .iter()
        .map(|request| request.url.path().to_string())
        .collect();
    let detail_urls: Vec<String> = requests
        .iter()
        .map(|request| request.url.to_string())
        .collect();
    assert_eq!(order.len(), 4, "{detail_urls:?}");
    assert!(order[0].ends_with("/events"));
    assert!(order[1].ends_with("/pulls/5"));
    assert!(order[2].ends_with("/events"));
    assert!(order[3].ends_with("/pulls/5"));
    assert!(!requests[0].url.query().unwrap_or("").contains("since="));
    assert!(requests[2].url.query().unwrap_or("").contains("since=10"));
    assert!(requests[2].url.query().unwrap_or("").contains("timeout="));
}

#[tokio::test]
async fn events_wait_already_terminal_and_closed_without_merge_exit_codes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [], "next_cursor": 3, "cursor_expired": false
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 5, "state": "merged"
        })))
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["--json", "events", "wait", "--pr", "5", "--timeout", "5"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(value["state"], "merged");
    assert_eq!(value["already_terminal"], true);
    assert_eq!(value["event"], Value::Null);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);

    // Closed without merge is a failure with structured result and exit 1.
    let server2 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .and(query_param_is_missing("since"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [], "next_cursor": 4, "cursor_expired": false
        })))
        .mount(&server2)
        .await;
    let closed = json!({"number": 6, "state": "open"});
    let closed_after = json!({"number": 6, "state": "closed"});
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/6"))
        .respond_with(Seq::new(vec![
            ResponseTemplate::new(200).set_body_json(closed.clone()),
            ResponseTemplate::new(200).set_body_json(closed_after.clone()),
        ]))
        .mount(&server2)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .and(query_param("since", "4"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [{"id": 5, "type": "pull_request.closed", "payload": {"pull_request": {"number": 6}}}],
            "next_cursor": 5, "cursor_expired": false
        })))
        .mount(&server2)
        .await;
    let out = ifg(&server2, &home)
        .args(["--json", "events", "wait", "--pr", "6", "--timeout", "5"])
        .assert()
        .code(1);
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["state"], "closed");
    assert_eq!(value["matched"], true);
    assert!(
        stderr(&out).contains("closed without being merged"),
        "{}",
        stderr(&out)
    );
}

#[tokio::test]
async fn events_wait_run_and_release_terminal_states() {
    // Run: pending -> pipeline.completed event -> success.
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .and(query_param_is_missing("since"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [], "next_cursor": 20, "cursor_expired": false
        })))
        .mount(&server)
        .await;
    let pending = json!({"pipeline": {"id": 9, "status": "pending"}, "stages": []});
    let success = json!({"pipeline": {"id": 9, "status": "success"}, "stages": []});
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/9"))
        .respond_with(Seq::new(vec![
            ResponseTemplate::new(200).set_body_json(pending),
            ResponseTemplate::new(200).set_body_json(success),
        ]))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .and(query_param("since", "20"))
        .and(query_param("types", "pipeline.completed"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [{"id": 21, "type": "pipeline.completed",
                        "payload": {"pipeline": {"id": 9, "status": "success"}}}],
            "next_cursor": 21, "cursor_expired": false
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args([
            "--json",
            "events",
            "wait",
            "--pipeline",
            "9",
            "--timeout",
            "5",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(value["state"], "success");
    assert_eq!(value["resource"]["kind"], "run");
    assert_eq!(value["types"], json!(["pipeline.completed"]));

    // Release: initially absent -> release.created wakes -> published.
    let server2 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .and(query_param_is_missing("since"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [], "next_cursor": 30, "cursor_expired": false
        })))
        .mount(&server2)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases/tags/v1"))
        .respond_with(Seq::new(vec![
            ResponseTemplate::new(404).set_body_json(
                json!({"error": {"code": "NOT_FOUND", "message": "release not found"}}),
            ),
            ResponseTemplate::new(200).set_body_json(json!({
                "id": 3, "tag_name": "v1", "is_draft": false
            })),
        ]))
        .mount(&server2)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(json!([]))))
        .mount(&server2)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .and(query_param("since", "30"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [{"id": 31, "type": "release.created",
                        "payload": {"release": {"id": 3, "tag_name": "v1"}}}],
            "next_cursor": 31, "cursor_expired": false
        })))
        .expect(1)
        .mount(&server2)
        .await;
    let out = ifg(&server2, &home)
        .args([
            "--json",
            "events",
            "wait",
            "--release",
            "v1",
            "--timeout",
            "5",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(value["state"], "published");
    assert_eq!(value["resource"]["tag"], "v1");
}

#[tokio::test]
async fn events_wait_timeout_cursor_expiry_disconnect_and_permission_revoked() {
    // Timeout returns structured timeout result and exit 1.
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .respond_with(Seq::new(vec![
            ResponseTemplate::new(200).set_body_json(json!({
                "events": [], "next_cursor": 1, "cursor_expired": false
            })),
            ResponseTemplate::new(200).set_body_json(json!({
                "events": [], "next_cursor": 1, "timed_out": true, "cursor_expired": false
            })),
        ]))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 5, "state": "open"
        })))
        .mount(&server)
        .await;
    let started = std::time::Instant::now();
    let out = ifg(&server, &home)
        .args(["--json", "events", "wait", "--pr", "5", "--timeout", "1"])
        .assert()
        .code(1);
    assert!(started.elapsed() < Duration::from_secs(10));
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["state"], "timeout");
    assert_eq!(value["timed_out"], true);
    assert_eq!(value["matched"], false);

    // Cursor expiry re-checks, re-anchors and records the flag.
    let server2 = MockServer::start().await;
    let events = Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .respond_with(Seq::new(vec![
            ResponseTemplate::new(200).set_body_json(json!({
                "events": [], "next_cursor": 5, "cursor_expired": false
            })),
            ResponseTemplate::new(200).set_body_json(json!({
                "events": [], "next_cursor": 6, "cursor_expired": true
            })),
            ResponseTemplate::new(200).set_body_json(json!({
                "events": [], "next_cursor": 20, "cursor_expired": false
            })),
            ResponseTemplate::new(200).set_body_json(json!({
                "events": [{"id": 21, "type": "pull_request.merged", "payload": {"pull_request": {"number": 8}}}],
                "next_cursor": 21, "cursor_expired": false
            })),
        ]));
    events.mount(&server2).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/8"))
        .respond_with(Seq::new(vec![
            ResponseTemplate::new(200).set_body_json(json!({"number": 8, "state": "open"})),
            ResponseTemplate::new(200).set_body_json(json!({"number": 8, "state": "open"})),
            ResponseTemplate::new(200).set_body_json(json!({"number": 8, "state": "merged"})),
        ]))
        .mount(&server2)
        .await;
    let out = ifg(&server2, &home)
        .args(["--json", "events", "wait", "--pr", "8", "--timeout", "5"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["state"], "merged");
    assert_eq!(value["cursor_expired"], true);
    assert!(stderr(&out).contains("expired"), "{}", stderr(&out));

    // Transient 500 first poll is retried from the same cursor.
    let server3 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .respond_with(Seq::new(vec![
            ResponseTemplate::new(200).set_body_json(json!({
                "events": [], "next_cursor": 40, "cursor_expired": false
            })),
            ResponseTemplate::new(500).set_body_json(
                json!({"error": {"code": "INTERNAL", "message": "temporary"}}),
            ),
            ResponseTemplate::new(200).set_body_json(json!({
                "events": [{"id": 41, "type": "pull_request.merged", "payload": {"pull_request": {"number": 4}}}],
                "next_cursor": 41, "cursor_expired": false
            })),
        ]))
        .mount(&server3)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/4"))
        .respond_with(Seq::new(vec![
            ResponseTemplate::new(200).set_body_json(json!({"number": 4, "state": "open"})),
            ResponseTemplate::new(200).set_body_json(json!({"number": 4, "state": "merged"})),
        ]))
        .mount(&server3)
        .await;
    let out = ifg(&server3, &home)
        .args(["--json", "events", "wait", "--pr", "4", "--timeout", "5"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["state"], "merged");
    assert!(stderr(&out).contains("poll failed"), "{}", stderr(&out));

    // Permission revoked while polling: exit 4 immediately, no retry loop.
    let server4 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .respond_with(Seq::new(vec![
            ResponseTemplate::new(200).set_body_json(json!({
                "events": [], "next_cursor": 50, "cursor_expired": false
            })),
            ResponseTemplate::new(403).set_body_json(
                json!({"error": {"code": "FORBIDDEN", "message": "access revoked"}}),
            ),
        ]))
        .mount(&server4)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 9, "state": "open"
        })))
        .mount(&server4)
        .await;
    let started = std::time::Instant::now();
    let out = ifg(&server4, &home)
        .args(["events", "wait", "--pr", "9", "--timeout", "5"])
        .assert()
        .code(4);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(
        stderr(&out).contains("403") || stderr(&out).contains("FORBIDDEN"),
        "{}",
        stderr(&out)
    );

    // No target / invalid combinations are usage errors before any request.
    let server5 = MockServer::start().await;
    let none = ifg(&server5, &home)
        .args(["events", "wait", "--timeout", "5"])
        .assert()
        .code(2);
    assert!(!stderr(&none).is_empty());
    let both = ifg(&server5, &home)
        .args([
            "events",
            "wait",
            "--pr",
            "1",
            "--run",
            "2",
            "--timeout",
            "5",
        ])
        .assert()
        .code(2);
    assert!(!stderr(&both).is_empty());
    let bad_kind = ifg(&server5, &home)
        .args([
            "events",
            "wait",
            "--pr",
            "1",
            "--type",
            "a,b",
            "--timeout",
            "5",
        ])
        .assert()
        .code(2);
    assert!(
        stderr(&bad_kind).contains("invalid --kind"),
        "{}",
        stderr(&bad_kind)
    );
    assert!(server5.received_requests().await.unwrap().is_empty());
}
