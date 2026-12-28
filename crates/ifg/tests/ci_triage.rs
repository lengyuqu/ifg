//! `ifg ci` triage flows: run filters, failed-log views, per-job reruns,
//! manual job release, watch and pattern downloads.
//!
//! These tests pin the CLI's server contract and local safety decisions
//! (duplicate names, cross-pipeline ids, overwrite/traversal, exit codes) with
//! a mock server; the live multi-job run is covered by the isolated Docker
//! E2E suite.

use std::time::Duration;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn ifg(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .args(["-R", "alice/demo"])
        .timeout(Duration::from_secs(20));
    cmd
}

fn page(data: Value, page: u64, has_next: bool) -> Value {
    let total = data
        .as_array()
        .map_or(0, |items| items.len() as u64)
        .max(page);
    json!({
        "data": data,
        "pagination": {
            "page": page,
            "per_page": 100,
            "total": total,
            "total_pages": page + u64::from(has_next),
            "has_next": has_next,
            "has_prev": page > 1
        }
    })
}

fn pipeline(id: i64, status: &str, ref_name: &str, sha: &str, trigger: &str) -> Value {
    json!({
        "id": id,
        "repo_id": 1,
        "commit_sha": sha,
        "ref_name": ref_name,
        "status": status,
        "trigger_type": trigger,
        "workflow_id": ".gitea/workflows/release.yml",
        "triggered_by": 1,
        "started_at": null,
        "finished_at": null,
        "created_at": "2026-12-22T10:00:00Z"
    })
}

fn detail(pipeline_status: &str, jobs: Value) -> Value {
    json!({
        "pipeline": {
            "id": 7,
            "repo_id": 1,
            "commit_sha": SHA,
            "ref_name": "refs/heads/main",
            "status": pipeline_status,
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
                "status": pipeline_status, "started_at": null, "finished_at": null
            },
            "jobs": jobs
        }]
    })
}

fn job(id: i64, name: &str, status: &str, exit_code: Option<i64>, log: Value) -> Value {
    json!({
        "id": id, "stage_id": 1, "name": name, "status": status,
        "exit_code": exit_code, "log": log, "failure_summary": null
    })
}

fn stdout(assert: &assert_cmd::assert::Assert) -> String {
    String::from_utf8(assert.get_output().stdout.clone()).unwrap()
}

fn stderr(assert: &assert_cmd::assert::Assert) -> String {
    String::from_utf8(assert.get_output().stderr.clone()).unwrap()
}

#[tokio::test]
async fn runs_sends_every_filter_before_pagination_and_trusts_server_order() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    // Only the filtered response is returned; the server sees all five query
    // parameters and page/per_page alongside them.
    let build = Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines"))
        .and(query_param("ref", "refs/heads/feature/ship+qa"))
        .and(query_param("status", "failed"))
        .and(query_param("trigger", "workflow_dispatch"))
        .and(query_param("commit", SHA))
        .and(query_param("workflow", ".gitea/workflows/release.yml"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(
            json!([pipeline(
                7,
                "failed",
                "refs/heads/feature/ship+qa",
                SHA,
                "workflow_dispatch"
            )]),
            1,
            false,
        )))
        .expect(1);
    build.mount(&server).await;

    let out = ifg(&server, &home)
        .args([
            "--json",
            "ci",
            "runs",
            "--branch",
            "refs/heads/feature/ship+qa",
            "--status",
            "failed",
            "--event",
            "workflow_dispatch",
            "--commit",
            SHA,
            "--workflow",
            ".gitea/workflows/release.yml",
            "--limit",
            "5",
        ])
        .assert()
        .success();
    let items: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["id"], 7);
    assert_eq!(items[0]["workflow_id"], ".gitea/workflows/release.yml");
}

#[tokio::test]
async fn runs_commit_filter_never_matches_another_commit_on_the_same_branch() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let same_branch_newer = "f".repeat(40);
    // Simulate an older server that ignores `commit` and returns two runs of
    // the same branch: the CLI must filter locally, not print the other SHA.
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines"))
        .and(query_param("commit", SHA))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(
            json!([
                pipeline(2, "success", "refs/heads/main", &same_branch_newer, "push"),
                pipeline(1, "failed", "refs/heads/main", SHA, "push")
            ]),
            1,
            false,
        )))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["--json", "ci", "runs", "--commit", SHA])
        .assert()
        .success();
    let items: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["id"], 1);
    assert_eq!(items[0]["commit_sha"], SHA);
    assert!(
        stderr(&out).contains("filtered locally"),
        "{}",
        stderr(&out)
    );
}

#[tokio::test]
async fn runs_workflow_name_resolves_uniquely_and_ambiguous_name_is_refused() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let workflow = |id: &str, name: &str| {
        json!({
            "id": id, "path": id, "name": name, "format": "gitea_actions",
            "triggers": {"events": ["workflow_dispatch"]}, "manual": "dispatch",
            "inputs": [], "jobs": ["build"], "enabled": true, "version": 0,
            "can_run": true
        })
    };
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/workflows"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "commit_sha": SHA,
            "workflows": [
                workflow(".gitea/workflows/a.yml", "CI"),
                workflow(".gitea/workflows/b.yml", "CI")
            ]
        })))
        .mount(&server)
        .await;
    let ambiguous = ifg(&server, &home)
        .args(["ci", "runs", "--workflow", "CI"])
        .assert()
        .code(2);
    assert!(
        stderr(&ambiguous).contains("ambiguous"),
        "{}",
        stderr(&ambiguous)
    );
    assert!(stderr(&ambiguous).contains(".gitea/workflows/a.yml"));

    // A stable id is sent straight through without listing definitions.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines"))
        .and(query_param("workflow", ".gitea/workflows/a.yml"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(json!([]), 1, false)))
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home)
        .args(["ci", "runs", "--workflow", ".gitea/workflows/a.yml"])
        .assert()
        .success();
}

#[tokio::test]
async fn runs_workflow_without_metadata_is_an_explicit_old_server_error() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let mut old = pipeline(1, "success", "refs/heads/main", SHA, "workflow_dispatch");
    old.as_object_mut().unwrap().remove("workflow_id");
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(json!([old]), 1, false)))
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["ci", "runs", "--workflow", ".gitea/workflows/ci.yml"])
        .assert()
        .failure();
    let err = stderr(&out);
    assert!(
        err.contains("workflow_id") && err.contains("predate"),
        "{err}"
    );
}

#[tokio::test]
async fn view_log_failed_uses_failure_summary_and_sanitizes_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let mut failed = job(11, "test\u{1b}[2J", "failed", Some(1), json!("full log"));
    failed["failure_summary"] = json!({
        "exit_code": 1,
        "tail": ["\u{1b}[31mboom\u{1b}[0m", "last line"],
        "truncated": true,
        "error_lines": ["error: broke"]
    });
    let success = job(12, "build", "success", Some(0), json!("ok"));
    let no_log = job(13, "deploy", "error", None, Value::Null);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(detail("failed", json!([failed, success, no_log]))),
        )
        .expect(1)
        .mount(&server)
        .await;

    let out = ifg(&server, &home)
        .args(["ci", "view", "7", "--log-failed"])
        .assert()
        .success();
    let text = stdout(&out);
    assert!(text.contains("job 11"), "{text}");
    assert!(
        text.contains("test[2J") && !text.contains('\u{1b}'),
        "{text:?}"
    );
    assert!(text.contains("exit 1"), "{text}");
    assert!(text.contains("error: broke"), "{text}");
    assert!(text.contains("bloom") || text.contains("boom"), "{text}");
    assert!(
        text.contains("job 13") && text.contains("no log recorded"),
        "{text}"
    );
    assert!(
        !text.contains("job 12"),
        "successful jobs are not failure sections: {text}"
    );
}

#[tokio::test]
async fn view_log_failed_falls_back_to_log_when_server_has_no_summary() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let failed = job(
        11,
        "unit",
        "failed",
        Some(2),
        json!("compiling\n\u{1b}[31merror: assertion failed\u{1b}[0m\nfailed now\n"),
    );
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail("failed", json!([failed]))))
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["ci", "view", "7", "--log-failed"])
        .assert()
        .success();
    let text = stdout(&out);
    assert!(text.contains("error: assertion failed"), "{text}");
    assert!(text.contains("failed now"), "{text}");
    assert!(!text.contains('\u{1b}'), "{text:?}");
}

#[tokio::test]
async fn logs_failed_prints_each_failed_job_with_id_name_reason_and_full_log() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let first = job(
        11,
        "lint",
        "failed",
        Some(1),
        json!("lint line 1\nlint failed\n"),
    );
    let second = job(
        12,
        "test",
        "failure",
        Some(2),
        json!("test trace\u{1b}[31m red\u{1b}[0m"),
    );
    let no_log = job(13, "deploy", "error", None, Value::Null);
    let success = job(14, "build", "success", Some(0), json!("build ok\n"));
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(detail("failed", json!([first, second, no_log, success]))),
        )
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["ci", "logs", "7", "--failed"])
        .assert()
        .success();
    let text = stdout(&out);
    let err = stderr(&out);
    assert!(text.contains("lint line 1\nlint failed\n"), "{text:?}");
    assert!(text.contains("test trace[31m red[0m"), "{text:?}");
    assert!(
        !text.contains("build ok"),
        "successful job log must not print: {text}"
    );
    assert!(!text.contains('\u{1b}'), "{text:?}");
    assert!(err.contains("job 11 (lint): failed, exit 1"), "{err}");
    assert!(err.contains("job 12 (test): failure, exit 2"), "{err}");
    assert!(err.contains("job 13 (deploy): error"), "{err}");
    assert!(err.contains("no log recorded"), "{err}");
}

#[tokio::test]
async fn logs_failed_without_any_failed_job_is_not_silent_success() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail(
            "success",
            json!([job(14, "build", "success", Some(0), json!("ok"))]),
        )))
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["ci", "logs", "7", "--failed"])
        .assert()
        .failure();
    assert!(stderr(&out).contains("no failed jobs"), "{}", stderr(&out));
}

#[tokio::test]
async fn retry_job_requires_a_unique_name_and_rejects_cross_pipeline_ids() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let jobs = json!([
        job(11, "test", "failed", Some(1), json!("one")),
        job(12, "test", "failed", Some(1), json!("two")),
        job(13, "lint", "failed", Some(1), json!("lint"))
    ]);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail("failed", jobs)))
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/jobs/12/rerun"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "job_id": 12, "pipeline_id": 7, "status": "pending"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/retry"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 7})))
        .expect(0)
        .mount(&server)
        .await;

    // Duplicate name: refused before any POST.
    let dup = ifg(&server, &home)
        .args(["ci", "retry", "7", "--job", "test"])
        .assert()
        .code(2);
    assert!(stderr(&dup).contains("ambiguous"), "{}", stderr(&dup));
    assert!(stderr(&dup).contains("11, 12"), "{}", stderr(&dup));

    // A job id that exists in another pipeline is simply not in this one.
    let cross = ifg(&server, &home)
        .args(["ci", "retry", "7", "--job", "999"])
        .assert()
        .code(2);
    assert!(
        stderr(&cross).contains("no job '999'"),
        "{}",
        stderr(&cross)
    );

    // A numbered id disambiguates the duplicate name and calls rerun only.
    let ok = ifg(&server, &home)
        .args(["--json", "ci", "retry", "7", "--job", "12"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout(&ok)).unwrap();
    assert_eq!(value["job_id"], 12);

    // A successful/blocked job is refused before the rerun endpoint.
    let waiting = json!([job(15, "gate", "waiting_approval", None, Value::Null)]);
    let server2 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail("waiting_approval", waiting)))
        .mount(&server2)
        .await;
    let refused = ifg(&server2, &home)
        .args(["ci", "retry", "7", "--job", "15"])
        .assert()
        .failure();
    assert!(
        stderr(&refused).contains("ifg ci approve"),
        "{}",
        stderr(&refused)
    );
}

#[tokio::test]
async fn retry_failed_reruns_only_failed_jobs_and_reports_partial_failures() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let jobs = json!([
        job(11, "build", "success", Some(0), json!("ok")),
        job(12, "test", "failed", Some(1), json!("one")),
        job(13, "deploy", "failed", Some(1), json!("two")),
        job(14, "canceled", "canceled", None, Value::Null)
    ]);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail("failed", jobs)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/jobs/12/rerun"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "job_id": 12, "pipeline_id": 7, "status": "pending"
        })))
        .expect(1)
        .mount(&server)
        .await;
    // The second failed job hits a dependency/state refusal from the server.
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/jobs/13/rerun"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": {"code": "BAD_REQUEST",
                "message": "cannot rerun job 13: earlier stage 'test' is pending, so the job could not be scheduled"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    // Unselected successful/canceled jobs and whole-pipeline retry are never called.
    for id in [11, 14] {
        Mock::given(method("POST"))
            .and(path(format!(
                "/api/v1/repos/alice/demo/pipelines/7/jobs/{id}/rerun"
            )))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/retry"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;

    let out = ifg(&server, &home)
        .args(["--json", "ci", "retry", "7", "--failed"])
        .assert()
        .failure();
    let summary: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(summary["pipeline_id"], 7);
    assert_eq!(summary["requested"], 2);
    assert_eq!(summary["partial"], true);
    assert_eq!(summary["complete"], false);
    assert_eq!(summary["succeeded"][0]["job_id"], 12);
    assert_eq!(summary["failed"][0]["job_id"], 13);
    assert_eq!(summary["failed"][0]["kind"], "dependency");
    let err = stderr(&out);
    assert!(err.contains("earlier stage"), "{err}");
}

#[tokio::test]
async fn retry_failed_classifies_concurrent_state_change() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail(
            "failed",
            json!([job(12, "test", "failed", Some(1), json!("one"))]),
        )))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/jobs/12/rerun"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": {"code": "BAD_REQUEST", "message": "job 12 was already reset"}
        })))
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["ci", "retry", "7", "--failed"])
        .assert()
        .failure();
    let err = stderr(&out);
    assert!(err.contains("state changed concurrently"), "{err}");
}

#[tokio::test]
async fn retry_without_flags_keeps_whole_pipeline_retry() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/retry"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 8, "status": "pending", "original_pipeline_id": 7
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["--json", "ci", "retry", "7"])
        .assert()
        .success();
    assert_eq!(
        serde_json::from_str::<Value>(&stdout(&out)).unwrap()["id"],
        8
    );
}

#[tokio::test]
async fn play_calls_play_only_and_refuses_to_treat_approval_gate_as_manual() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail(
            "manual",
            json!([job(21, "release", "manual", None, Value::Null)]),
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/jobs/21/play"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 21, "pipeline_id": 7, "status": "pending"
        })))
        .expect(1)
        .mount(&server)
        .await;
    for wrong in ["approve", "rerun"] {
        Mock::given(method("POST"))
            .and(path(format!(
                "/api/v1/repos/alice/demo/pipelines/7/jobs/21/{wrong}"
            )))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
    }
    let out = ifg(&server, &home)
        .args(["--json", "ci", "play", "7", "21"])
        .assert()
        .success();
    assert_eq!(
        serde_json::from_str::<Value>(&stdout(&out)).unwrap()["status"],
        "pending"
    );

    // Waiting for environment approval is an approval gate, not manual play.
    let server2 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail(
            "waiting_approval",
            json!([job(22, "prod", "waiting_approval", None, Value::Null)]),
        )))
        .mount(&server2)
        .await;
    for endpoint in ["play", "approve"] {
        Mock::given(method("POST"))
            .and(path(format!(
                "/api/v1/repos/alice/demo/pipelines/7/jobs/22/{endpoint}"
            )))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server2)
            .await;
    }
    let refused = ifg(&server2, &home)
        .args(["ci", "play", "7", "22"])
        .assert()
        .failure();
    assert!(
        stderr(&refused).contains("ifg ci approve"),
        "{}",
        stderr(&refused)
    );
}

#[tokio::test]
async fn watch_compact_is_plain_text_and_matches_wait_exit_codes_and_json() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail(
            "failed",
            json!([
                job(11, "build", "success", Some(0), json!("ok")),
                job(12, "test", "failed", Some(1), json!("bad"))
            ]),
        )))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["--json", "ci", "watch", "7", "--compact"])
        .assert()
        .code(1);
    let value: Value =
        serde_json::from_str(&stdout(&out)).expect("watch stdout is final pipeline JSON");
    assert_eq!(value["pipeline"]["status"], "failed");
    let err = stderr(&out);
    assert!(err.contains("pipeline 7: failed"), "{err}");
    assert!(err.contains("job 12 (test): failed, exit 1"), "{err}");
    assert!(
        !err.contains("job 11"),
        "compact omits successful jobs: {err}"
    );
    assert!(!err.contains('\u{1b}') && !err.contains('\r'), "{err:?}");
}

#[tokio::test]
async fn watch_reports_manual_gate_hint_and_times_out_nonzero() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "pipeline": {"id": 7, "status": "manual", "ref_name": "main", "trigger_type": "push"},
            "stages": [{
                "stage": {"id": 1, "name": "deploy", "status": "manual"},
                "jobs": [{"id": 31, "name": "release", "status": "manual", "exit_code": null}]
            }]
        })))
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["ci", "watch", "7", "--timeout", "5"])
        .assert()
        .code(1);
    assert!(
        stderr(&out).contains("ifg ci play 7 31"),
        "{}",
        stderr(&out)
    );
    assert!(
        stderr(&out).contains("blocked (manual)"),
        "{}",
        stderr(&out)
    );

    // Timeout: pending forever must exit nonzero near the deadline.
    let server2 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "pipeline": {"id": 9, "status": "pending"},
            "stages": []
        })))
        .mount(&server2)
        .await;
    let started = std::time::Instant::now();
    let timed = ifg(&server2, &home)
        .args(["ci", "watch", "9", "--timeout", "1"])
        .assert()
        .code(1);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(
        stderr(&timed).contains("did not finish within 1s"),
        "{}",
        stderr(&timed)
    );
}

fn artifact(id: i64, name: &str, size: i64) -> Value {
    json!({
        "id": id, "job_id": 3, "name": name, "size": size,
        "created_at": "2026-01-01T00:00:00Z", "expires_at": null
    })
}

async fn mock_download(server: &MockServer, id: i64, body: &[u8]) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/artifacts/{id}/download")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body.to_vec()))
        .mount(server)
        .await;
}

#[tokio::test]
async fn download_pattern_matches_globs_and_outputs_json_array() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/artifacts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            artifact(1, "report.txt", 5),
            artifact(2, "logs.txt", 3),
            artifact(3, "binary.bin", 4)
        ])))
        .expect(1)
        .mount(&server)
        .await;
    mock_download(&server, 1, b"hello").await;
    mock_download(&server, 2, b"log").await;
    Mock::given(method("GET"))
        .and(path("/api/v1/artifacts/3/download"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .current_dir(work.path())
        .args([
            "--json",
            "ci",
            "download",
            "7",
            "--pattern",
            "*.txt",
            "--dir",
            "out",
        ])
        .assert()
        .success();
    let values: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(values.as_array().unwrap().len(), 2);
    assert_eq!(
        std::fs::read(work.path().join("out/report.txt")).unwrap(),
        b"hello"
    );
    assert_eq!(
        std::fs::read(work.path().join("out/logs.txt")).unwrap(),
        b"log"
    );
    assert!(!work.path().join("out/binary.bin").exists());
}

#[tokio::test]
async fn download_pattern_refuses_same_name_artifacts_traversal_and_partial_failure() {
    // Duplicate names among pattern matches: refused before any download.
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/artifacts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            artifact(1, "same.txt", 3),
            artifact(2, "same.txt", 3)
        ])))
        .mount(&server)
        .await;
    mock_download(&server, 1, b"one").await;
    mock_download(&server, 2, b"two").await;
    let dup = ifg(&server, &home)
        .current_dir(work.path())
        .args(["ci", "download", "7", "--pattern", "*.txt", "--dir", "out"])
        .assert()
        .code(2);
    assert!(
        stderr(&dup).contains("sharing name 'same.txt'"),
        "{}",
        stderr(&dup)
    );
    assert!(!work.path().join("out").exists());

    // Traversal in a matched server name is refused before any write.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/artifacts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([artifact(
            1,
            "../escape.txt",
            3
        )])))
        .mount(&server)
        .await;
    let escaped = ifg(&server, &home)
        .current_dir(work.path())
        .args(["ci", "download", "7", "--pattern", "*.txt", "--dir", "out2"])
        .assert()
        .failure();
    assert!(
        stderr(&escaped).contains("unsafe filename"),
        "{}",
        stderr(&escaped)
    );
    assert!(!work.path().join("escape.txt").exists());

    // One failure in a batch is reported with the failed artifact id/name and
    // leaves no partial file for it.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/artifacts"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([artifact(1, "a.txt", 2), artifact(2, "b.txt", 999)])),
        )
        .mount(&server)
        .await;
    mock_download(&server, 1, b"ok").await;
    mock_download(&server, 2, b"short").await;
    let partial = ifg(&server, &home)
        .current_dir(work.path())
        .args(["ci", "download", "7", "--pattern", "*.txt", "--dir", "out3"])
        .assert()
        .failure();
    let err = stderr(&partial);
    assert!(
        err.contains("1 of 2 artifacts failed") && err.contains("artifact 2 (b.txt)"),
        "{err}"
    );
    assert_eq!(
        std::fs::read(work.path().join("out3/a.txt")).unwrap(),
        b"ok"
    );
    assert!(!work.path().join("out3/b.txt").exists());
}

#[tokio::test]
async fn view_exit_status_is_opt_in_and_uses_the_requested_job_and_attempt() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let mut snapshot = detail(
        "failed",
        json!([
            job(11, "compile", "success", Some(0), Value::Null),
            job(12, "test", "failed", Some(3), json!("failed test"))
        ]),
    );
    snapshot["pipeline"]["attempt"] = json!(2);
    snapshot["historical"] = json!(true);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .and(query_param("attempt", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(snapshot.clone()))
        .expect(6)
        .mount(&server)
        .await;
    for (args, code) in [
        (vec![], 0),
        (vec!["--exit-status"], 1),
        (vec!["--exit-status", "--job", "compile"], 0),
        (vec!["--exit-status", "--job", "12"], 1),
    ] {
        let check = ifg(&server, &home)
            .args(["ci", "view", "7", "--attempt", "2", "--json"])
            .args(args)
            .assert()
            .code(code);
        assert_eq!(
            serde_json::from_str::<Value>(&stdout(&check)).unwrap(),
            snapshot
        );
        assert!(stderr(&check).is_empty());
    }
    let logs = ifg(&server, &home)
        .args([
            "ci",
            "view",
            "7",
            "--attempt",
            "2",
            "--job",
            "test",
            "--log",
            "--exit-status",
        ])
        .assert()
        .code(1);
    assert!(stdout(&logs).contains("failed test"));
    ifg(&server, &home)
        .args([
            "ci",
            "view",
            "7",
            "--attempt",
            "2",
            "--job",
            "missing",
            "--exit-status",
        ])
        .assert()
        .code(2)
        .stdout("");
    ifg(&server, &home)
        .args(["ci", "view", "7", "--web", "--exit-status"])
        .assert()
        .code(2);
}

#[tokio::test]
async fn view_exit_status_distinguishes_unfinished_canceled_and_blocked_runs() {
    for (status, code) in [
        ("pending", 0),
        ("running", 0),
        ("success", 0),
        ("canceled", 1),
        ("error", 1),
        ("manual", 1),
        ("waiting_approval", 1),
    ] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/alice/demo/pipelines/7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(detail(status, json!([]))))
            .expect(1)
            .mount(&server)
            .await;
        let result = ifg(&server, &home)
            .args(["ci", "view", "7", "--exit-status"])
            .assert()
            .code(code);
        assert!(stdout(&result).contains(status));
    }
}

#[tokio::test]
async fn run_watch_distinguishes_completion_from_failed_observation() {
    for (status, flags, expected_code) in [
        ("success", vec!["--exit-status"], 0),
        ("failed", vec![], 0),
        ("failed", vec!["--exit-status"], 1),
        ("canceled", vec![], 0),
        ("canceled", vec!["--exit-status"], 1),
        ("manual", vec![], 1),
        ("waiting_approval", vec![], 1),
    ] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        let response = detail(status, json!([]));
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/alice/demo/pipelines/7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&response))
            .expect(1)
            .mount(&server)
            .await;
        let out = ifg(&server, &home)
            .args(["--json", "run", "watch", "7"])
            .args(flags)
            .assert()
            .code(expected_code);
        assert_eq!(
            serde_json::from_str::<Value>(&stdout(&out)).unwrap(),
            response
        );
        assert_eq!(
            stderr(&out).contains("is blocked"),
            matches!(status, "manual" | "waiting_approval")
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn run_watch_respects_interval_timeout_and_request_failure() {
    let home = TempDir::new().unwrap();
    let server = MockServer::start().await;
    let poll_count = std::sync::atomic::AtomicUsize::new(0);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(move |_: &wiremock::Request| {
            use std::sync::atomic::Ordering;
            let status = match poll_count.fetch_add(1, Ordering::Relaxed) {
                0 => "pending",
                _ => "success",
            };
            ResponseTemplate::new(200).set_body_json(detail(status, json!([])))
        })
        .expect(2)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["--json", "run", "watch", "7", "-i", "1", "--timeout", "2"])
        .assert()
        .success();
    assert_eq!(
        serde_json::from_str::<Value>(&stdout(&out)).unwrap()["pipeline"]["status"],
        "success"
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 2);

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail("pending", json!([]))))
        .expect(1)
        .mount(&server)
        .await;
    let timeout = ifg(&server, &home)
        .args([
            "--json",
            "run",
            "watch",
            "7",
            "--interval",
            "1",
            "--timeout",
            "1",
        ])
        .assert()
        .code(1);
    assert!(stdout(&timeout).is_empty());
    assert!(stderr(&timeout).contains("did not finish within 1s"));
    ifg(&server, &home)
        .args(["run", "watch", "7", "--interval", "0"])
        .assert()
        .code(2);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    let missing = ifg(&server, &home)
        .args(["--json", "run", "watch", "7"])
        .assert()
        .code(8);
    assert!(stdout(&missing).is_empty());
    assert!(stderr(&missing).contains("404"), "{}", stderr(&missing));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn run_view_verbose_uses_the_requested_attempt_and_preserves_json() {
    let home = TempDir::new().unwrap();
    let server = MockServer::start().await;
    let mut row = job(42, "inspect", "success", Some(0), Value::Null);
    row["started_at"] = json!("2026-12-22T10:00:00Z");
    row["finished_at"] = json!("2026-12-22T10:00:01Z");
    row["allow_failure"] = json!(true);
    let mut response = detail("success", json!([row]));
    response["pipeline"]["attempt"] = json!(2);
    response["historical"] = json!(true);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .and(query_param("attempt", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&response))
        .expect(3)
        .mount(&server)
        .await;
    let plain = ifg(&server, &home)
        .args(["run", "view", "7", "-a", "2"])
        .assert()
        .success();
    assert!(!stdout(&plain).contains("JOB ID"));
    let verbose = ifg(&server, &home)
        .args(["run", "view", "7", "-a", "2", "-v"])
        .assert()
        .success();
    for expected in [
        "JOB ID",
        "42",
        "STARTED",
        "FINISHED",
        "2026-12-22T10:00:00Z",
        "2026-12-22T10:00:01Z",
        "ALLOW FAILURE",
        "yes",
        "frozen snapshot",
    ] {
        assert!(stdout(&verbose).contains(expected), "{}", stdout(&verbose));
    }
    let structured = ifg(&server, &home)
        .args([
            "run",
            "view",
            "7",
            "-a",
            "2",
            "-j",
            "42",
            "--verbose",
            "--json",
        ])
        .assert()
        .success();
    assert_eq!(
        serde_json::from_str::<Value>(&stdout(&structured)).unwrap(),
        response
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn run_rerun_scopes_job_id_and_sends_only_one_write() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail(
            "failed",
            json!([
                job(12, "test", "failed", Some(1), Value::Null),
                job(13, "test", "failed", Some(2), Value::Null)
            ]),
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/jobs/12/rerun"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 12})))
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home)
        .args(["run", "rerun", "7", "-j", "12", "--failed"])
        .assert()
        .code(2);
    let out = ifg(&server, &home)
        .args(["--json", "run", "rerun", "7", "-j", "12"])
        .assert()
        .success();
    assert_eq!(
        serde_json::from_str::<Value>(&stdout(&out)).unwrap()["id"],
        12
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}
