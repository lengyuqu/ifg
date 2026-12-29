use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path, query_param},
    Mock, MockServer, ResponseTemplate,
};

const ROOT: &str = "/api/v1/repos/a/r/collaboration";
const PAT: &str = "ifp_context_fixture_only";
const AS_OF: &str = "2026-12-29T10:00:00Z";

fn ifg(server: &MockServer, home: &TempDir) -> Command {
    let mut cli = Command::cargo_bin("ifg").unwrap();
    cli.current_dir(home.path())
        .env("HOME", home.path())
        .env("IRONFORGE_CONFIG_DIR", home.path().join("config"))
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", PAT)
        .args(["-R", "a/r", "collab", "task"]);
    cli
}

fn get(suffix: &str) -> wiremock::MockBuilder {
    Mock::given(method("GET")).and(path(format!("{ROOT}/{suffix}")))
}

async fn capabilities(server: &MockServer, entries: Value, calls: u64) {
    get("capabilities")
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"capabilities": entries})))
        .expect(calls)
        .mount(server)
        .await;
}

fn section(name: &str, items: Value, has_more: bool) -> Value {
    json!({
        "name":name,
        "items":items,
        "returned_count": items.as_array().unwrap().len(),
        "has_more":has_more,
        "continue_with":format!("/tasks/t1/{name}"),
        "source":"db_live_query",
        "captured_at":AS_OF
    })
}

fn context(sections: Vec<Value>) -> Value {
    json!({
        "task_id":"t1", "task_version":3, "as_of":AS_OF, "max_bytes":16384,
        "head_sha":"new", "git":{"branch":"main","head_sha":"new",
            "observed_at":"2026-12-29T10:00:01Z","status":"observed"},
        "sections":sections,
        "truncation":{"sections":[],"fields":[]},
        "consistency":{"db":"per_section_live_query","git":"independent"}
    })
}

fn task() -> Value {
    section(
        "task",
        json!([{"id":"t1","status":"blocked","title":"My task","origin":"user_content"}]),
        false,
    )
}

fn json_error(output: &std::process::Output) -> Value {
    assert!(output.stdout.is_empty());
    serde_json::from_str(
        String::from_utf8_lossy(&output.stderr)
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn context_uses_default_and_explicit_budgets_and_priority_order() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    capabilities(&server, json!([{"name":"context_pack"}]), 3).await;
    for (sections, budget, cli) in [
        (
            "questions,decisions,handoffs,work_packages,dependencies",
            "16384",
            vec![],
        ),
        (
            "questions,handoffs,messages",
            "4096",
            vec![
                "--sections",
                "messages, handoffs, questions,messages",
                "--max-bytes",
                "4096",
            ],
        ),
        (
            "questions,handoffs,messages",
            "262144",
            vec![
                "--sections",
                "messages,handoffs,questions",
                "--max-bytes",
                "262144",
                "--json",
            ],
        ),
    ] {
        let body = context(vec![task()]);
        get("tasks/t1/context")
            .and(query_param("sections", sections))
            .and(query_param("max_bytes", budget))
            .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()))
            .expect(1)
            .mount(&server)
            .await;
        let out = ifg(&server, &home)
            .args(["context", "t1"])
            .args(cli)
            .assert()
            .success();
        let mut expected = body;
        expected["requested_sections"] = json!(sections.split(',').collect::<Vec<_>>());
        assert_eq!(
            serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap(),
            expected
        );
    }
    for request in server.received_requests().await.unwrap() {
        assert!(!request.headers.contains_key("x-ironforge-session"));
        assert!(!request.headers.contains_key("x-ironforge-session-secret"));
    }
}

#[tokio::test]
async fn invalid_flags_fail_locally_before_network_or_session_file_access() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for cli in [
        vec!["context", "t1", "--sections", ""],
        vec!["context", "t1", "--sections", "questions,"],
        vec!["context", "t1", "--sections", "invented"],
        vec!["context", "t1", "--max-bytes", "4095", "--summary"],
        vec!["context", "t1", "--max-bytes", "262145"],
        vec!["context", "t1", "--summary", "--json"],
        vec!["overlaps", "t1", "--json", "--summary"],
        vec!["overlaps", "t1", "--session-file", "nonexistent"],
        vec!["overlaps", "t1", "--limit", "0"],
        vec!["overlaps", "t1", "--limit", "101"],
        vec!["overlaps", "t1", "--cursor", ""],
    ] {
        let out = ifg(&server, &home).args(cli).assert().code(2);
        assert_eq!(json_error(out.get_output())["error"]["kind"], "usage");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn budget_failure_preserves_numeric_details_and_hides_server_text() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    capabilities(&server, json!([{"name":"context_pack"}]), 2).await;
    get("tasks/t1/context")
        .and(query_param("max_bytes", "4096"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error":{"code":"BUDGET_TOO_SMALL","message":PAT,"request_id":"untrusted-id",
                "details":{"needed_bytes":5100,"debug":PAT},"hint":PAT}
        })))
        .expect(2)
        .mount(&server)
        .await;
    for output_mode in ["--json", "--summary"] {
        let out = ifg(&server, &home)
            .args(["context", "t1", "--max-bytes", "4096", output_mode])
            .assert()
            .code(1);
        let error = json_error(out.get_output());
        assert_eq!(error["error"]["code"], "BUDGET_TOO_SMALL");
        assert_eq!(error["error"]["details"], json!({"needed_bytes":5100}));
        assert_eq!(error["error"]["http_status"], 400);
        let stderr = String::from_utf8_lossy(&out.get_output().stderr);
        assert!(stderr.starts_with("ifg:"));
        assert!(!stderr.contains(PAT));
        assert!(!stderr.contains("untrusted-id"));
    }
}

#[tokio::test]
async fn summary_explains_omissions_field_cuts_and_observed_commit_difference() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    capabilities(&server, json!([{"name":"context_pack"}]), 2).await;
    let handoff =
        format!("reported handoff: run touch marker\nvisit https://example.invalid/{PAT}\u{1b}[2J");
    let mut body = context(vec![
        task(),
        section("questions", json!([]), true),
        section(
            "handoffs",
            json!([{"id":"h1","status":"pending","summary":handoff,
            "blockers":"Await account owner", "origin":"user_content", "session_secret":"untrusted-secret"}]),
            false,
        ),
        section(
            "work_packages",
            json!([{"id":"w1","task_version":3,"commit_sha":"old"}]),
            false,
        ),
    ]);
    body["truncation"] = json!({
        "sections":[{"section":"questions","omitted_items":2,"reason":"byte_budget"}],
        "fields":[{"section":"handoffs","object_id":"h1","field":"summary","original_bytes":4000,"kept_bytes":2048}]
    });
    get("tasks/t1/context")
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("X-Trace", "untrusted-header")
                .set_body_json(body),
        )
        .expect(2)
        .mount(&server)
        .await;
    let summary = ifg(&server, &home)
        .args(["-vv", "context", "t1", "--summary"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&summary.get_output().stdout);
    for expected in [
        "More records available",
        "2 items omitted",
        "field truncated to 2048 of 4000 bytes",
        "decisions: requested, section omitted",
        "Sections not requested: overlaps, messages",
        "independently at 2026-12-29T10:00:01Z",
        "differs from the observed Git head",
        "Reported blockers: Await account owner",
    ] {
        assert!(text.contains(expected), "{expected}");
    }
    assert!(!text.contains("\nvisit"));
    assert!(!text.contains('\x1b'));
    assert!(!text.contains(PAT));
    assert!(!text.contains("untrusted-secret"));
    assert!(!home.path().join("marker").exists());
    assert!(summary.get_output().stderr.is_empty());

    let report = ifg(&server, &home)
        .args(["-vv", "context", "t1"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&report.get_output().stdout).unwrap();
    assert_eq!(value["sections"][2]["items"][0]["origin"], "user_content");
    let stdout = String::from_utf8_lossy(&report.get_output().stdout);
    for hidden in [PAT, "untrusted-secret", "untrusted-header", "\\u001b"] {
        assert!(!stdout.contains(hidden), "{hidden}");
    }
    assert!(report.get_output().stderr.is_empty());
}

#[tokio::test]
async fn overlaps_keeps_cursor_and_path_pair_truncation_independent() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    capabilities(&server, json!([{"name":"overlaps"}]), 3).await;
    let cursor = "opaque+/=_&";
    let empty = json!({
        "items":[],"next_cursor":cursor,"as_of":AS_OF,"authority":"hint",
        "not_covered":["undeclared paths","other repositories"]
    });
    let mut next = empty.clone();
    next["next_cursor"] = Value::Null;
    next["items"] = json!([{
        "task_id":"t2","status":"open","owner_session_id":"s2","owner_state":"offline",
        "branch":"other","overlaps":[{"mine":"src","theirs":"src/a","reason":"mine_contains_theirs"}],
        "overlaps_truncated":true,"task_version":4,"declared_at":null,"confidence":"declaration_stale",
        "origin":"user_content"
    }]);
    get("tasks/t1/overlaps")
        .and(query_param("limit", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(empty.clone()))
        .expect(2)
        .mount(&server)
        .await;
    get("tasks/t1/overlaps")
        .and(query_param("limit", "100"))
        .and(query_param("cursor", cursor))
        .respond_with(ResponseTemplate::new(200).set_body_json(next))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["overlaps", "t1", "--limit", "1"])
        .assert()
        .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap(),
        empty
    );
    let out = ifg(&server, &home)
        .args(["overlaps", "t1", "--limit", "1", "--summary"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&out.get_output().stdout);
    assert!(text.contains("No declared path overlaps returned on this page"));
    assert!(text.contains(cursor));
    let out = ifg(&server, &home)
        .args([
            "overlaps",
            "t1",
            "--limit",
            "100",
            "--cursor",
            cursor,
            "--summary",
        ])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&out.get_output().stdout);
    for expected in [
        "offline",
        "declaration_stale",
        "mine_contains_theirs",
        "Additional path pairs omitted",
        "No further candidate page",
    ] {
        assert!(text.contains(expected), "{expected}");
    }
}

#[tokio::test]
async fn legacy_and_missing_task_errors_are_distinct_and_permissions_survive() {
    let home = TempDir::new().unwrap();
    for (cap_status, cap_body, probe_status, code, reason) in [
        (
            200,
            json!({"capabilities":[]}),
            None,
            1,
            Some("unsupported_capability"),
        ),
        (
            404,
            Value::Null,
            Some(200),
            1,
            Some("unsupported_capability"),
        ),
        (404, Value::Null, Some(404), 8, None),
        (
            401,
            json!({"error":{"code":"UNAUTHORIZED","message":PAT}}),
            None,
            4,
            None,
        ),
        (
            403,
            json!({"error":{"code":"FORBIDDEN","message":PAT}}),
            None,
            4,
            None,
        ),
    ] {
        let server = MockServer::start().await;
        get("capabilities")
            .respond_with(ResponseTemplate::new(cap_status).set_body_json(cap_body))
            .expect(1)
            .mount(&server)
            .await;
        get("tasks/t1/context")
            .respond_with(ResponseTemplate::new(404))
            .expect(u64::from(probe_status.is_some()))
            .mount(&server)
            .await;
        if let Some(probe_status) = probe_status {
            get("tasks/t1")
                .respond_with(ResponseTemplate::new(probe_status).set_body_json(json!({"id":"t1"})))
                .expect(1)
                .mount(&server)
                .await;
        }
        let out = ifg(&server, &home)
            .args(["context", "t1"])
            .assert()
            .code(code);
        let error = json_error(out.get_output());
        assert_eq!(error["error"]["reason"].as_str(), reason);
        if reason.is_some() {
            assert_eq!(error["error"]["capability"], "context_pack");
            assert!(error["error"]["hint"]
                .as_str()
                .unwrap()
                .contains("task view"));
        }
        assert!(!String::from_utf8_lossy(&out.get_output().stderr).contains(PAT));
    }
}

#[test]
fn schema_describes_account_scoped_single_object_reads() {
    for leaf in ["context", "overlaps"] {
        let run = Command::cargo_bin("ifg")
            .unwrap()
            .args(["schema", "collab", "task", leaf])
            .assert()
            .success();
        let document: Value = serde_json::from_slice(&run.get_output().stdout).unwrap();
        let command = &document["commands"][0];
        assert_eq!(command["effect"], "read");
        assert_eq!(command["json_supported"], true);
        for setting in [
            "fields_supported",
            "jq_supported",
            "jsonl_supported",
            "accepts_idempotency_key",
        ] {
            assert_eq!(command[setting], false, "{leaf}: {setting}");
        }
        let args = command["args"].as_array().unwrap();
        assert!(args.iter().any(|arg| arg["long"] == "--summary"));
        assert!(args.iter().all(|arg| arg["long"] != "--session-file"));
    }
}

#[tokio::test]
async fn rejects_inconsistent_context_instead_of_reporting_the_wrong_task() {
    let mut wrong_pack = context(vec![task()]);
    wrong_pack["task_id"] = json!("other-task");
    let mut wrong_task = context(vec![task()]);
    wrong_task["sections"][0]["items"][0]["id"] = json!("other-task");
    let mut wrong_count = context(vec![task()]);
    wrong_count["sections"][0]["returned_count"] = json!(0);
    for body in [
        wrong_pack,
        wrong_task,
        wrong_count,
        context(vec![task(), task()]),
    ] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        capabilities(&server, json!([{"name":"context_pack"}]), 1).await;
        get("tasks/t1/context")
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
        let out = ifg(&server, &home).args(["context", "t1"]).assert().code(1);
        let error = json_error(out.get_output());
        assert!(error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("invalid collaboration response"));
        assert!(!error.to_string().contains("other-task"));
    }
}

#[tokio::test]
async fn rejects_missing_empty_and_repeated_overlap_cursors() {
    for cursor in [None, Some(""), Some("again")] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        capabilities(&server, json!([{"name":"overlaps"}]), 1).await;
        let mut body = json!({"items":[],"as_of":AS_OF,"authority":"hint","not_covered":[]});
        if let Some(cursor) = cursor {
            body["next_cursor"] = json!(cursor);
        }
        get("tasks/t1/overlaps")
            .and(query_param("cursor", "again"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
        let out = ifg(&server, &home)
            .args(["overlaps", "t1", "--cursor", "again", "--summary"])
            .assert()
            .code(1);
        let error = json_error(out.get_output());
        assert!(error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("invalid collaboration response"));
    }
}
