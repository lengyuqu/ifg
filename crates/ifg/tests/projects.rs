//! CLI tests for `ifg projects` (personal cross-repository projects) and the
//! compatibility of the existing `ifg board` / `ifg project` commands.

use std::time::Duration;

use assert_cmd::{assert::Assert, Command};
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn ifg(server: &MockServer, home: &TempDir, args: &[&str]) -> Assert {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .timeout(Duration::from_secs(20))
        .args(args);
    cmd.assert()
}

fn stdout(assert: &Assert) -> String {
    String::from_utf8_lossy(&assert.get_output().stdout).into_owned()
}

fn stderr(assert: &Assert) -> String {
    String::from_utf8_lossy(&assert.get_output().stderr).into_owned()
}

fn stdout_json(assert: &Assert) -> Value {
    serde_json::from_slice(&assert.get_output().stdout).expect("stdout is one JSON document")
}

fn project(id: i64, name: &str) -> Value {
    json!({
        "id": id,
        "owner_id": 7,
        "name": name,
        "description": "project description",
        "state": "open",
        "version": 2,
        "created_at": "2026-12-24T00:00:00Z",
        "updated_at": "2026-12-24T00:00:00Z",
        "item_count": 3,
        "status_counts": {"todo": 1, "in_progress": 1, "done": 1}
    })
}

fn item(id: i64, number: i64, version: i64) -> Value {
    json!({
        "id": id,
        "project_id": 5,
        "source_repo_id": 11,
        "repo_owner": "alice",
        "repo_name": "alpha",
        "object_type": "issue",
        "object_id": 100 + number,
        "number": number,
        "title": "Cross repo issue",
        "object_state": "open",
        "status": "todo",
        "note": null,
        "version": version,
        "created_by": 7,
        "created_at": "2026-12-24T00:00:00Z",
        "updated_at": "2026-12-24T00:00:00Z"
    })
}

async fn wire_board(server: &MockServer, expect: u64) {
    let board = json!({
        "id": 1,
        "repo_id": 1,
        "org_id": null,
        "name": "Sprint",
        "description": "board description",
        "created_by": 7,
        "created_at": "2026-12-01T00:00:00Z",
        "updated_at": "2026-12-01T00:00:00Z"
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/boards"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([board.clone()])))
        .expect(expect * 2)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/boards/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "board": board,
            "columns": [
                {
                    "column": {
                        "id": 10, "board_id": 1, "name": "To Do",
                        "color": "#6366f1", "position": 0,
                        "created_at": "2026-12-01T00:00:00Z"
                    },
                    "cards": []
                }
            ]
        })))
        .expect(expect)
        .mount(server)
        .await;
}

#[tokio::test]
async fn ifg_project_alias_and_ifg_board_stay_identical() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    wire_board(&server, 2).await;

    let board_list = ifg(
        &server,
        &home,
        &["board", "list", "-R", "alice/demo", "--json"],
    );
    let project_list = ifg(
        &server,
        &home,
        &["project", "list", "-R", "alice/demo", "--json"],
    );
    let board_out = board_list.success();
    let project_out = project_list.success();
    assert_eq!(
        stdout(&board_out),
        stdout(&project_out),
        "`ifg project list` must keep behaving exactly like `ifg board list`"
    );
    assert_eq!(stdout_json(&board_out)[0]["name"], "Sprint");

    let board_view = ifg(
        &server,
        &home,
        &["board", "view", "1", "-R", "alice/demo", "--json"],
    );
    let project_view = ifg(
        &server,
        &home,
        &["project", "view", "1", "-R", "alice/demo", "--json"],
    );
    assert_eq!(
        stdout(&board_view.success()),
        stdout(&project_view.success()),
        "`ifg project view` must keep behaving exactly like `ifg board view`"
    );

    // The singular command still describes repository boards; the plural one
    // describes personal cross-repository projects and does not resolve -R.
    let project_help = ifg(&server, &home, &["project", "--help"]);
    let text = stdout(&project_help.success());
    assert!(text.contains("Alias for `ifg board`"), "{text}");
    let projects_help = ifg(&server, &home, &["projects", "--help"]);
    let text = stdout(&projects_help.success());
    assert!(
        text.contains("personal cross-repository projects"),
        "{text}"
    );
    assert!(text.contains("item"), "{text}");
}

#[tokio::test]
async fn projects_cli_json_jsonl_pagination_and_writes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let mut p1 = project(5, "Roadmap");
    p1["unknown_server_field"] = json!({"kept": true});

    Mock::given(method("POST"))
        .and(path("/api/v1/projects"))
        .and(body_json(json!({"name": "Roadmap", "description": "plan"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(p1.clone()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects"))
        .and(query_param("page", "1"))
        .and(query_param("per_page", "30"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [p1.clone(), project(6, "Second")],
            "pagination": {
                "page": 1, "per_page": 30, "total": 2, "total_pages": 1,
                "has_next": false, "has_prev": false
            }
        })))
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(p1.clone()))
        .expect(8)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/5/items"))
        .and(body_json(json!({
            "repo": "alice/alpha",
            "type": "issue",
            "number": 7,
            "status": "in_progress",
            "note": "look"
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(item(9, 7, 1)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5/items"))
        .and(query_param("page", "1"))
        .and(query_param("per_page", "30"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [item(9, 7, 3), item(10, 8, 1)],
            "pagination": {
                "page": 1, "per_page": 30, "total": 2, "total_pages": 1,
                "has_next": false, "has_prev": false
            },
            "item_count": 4,
            "status_counts": {"todo": 2, "in_progress": 1, "done": 1}
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5/items/9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(item(9, 7, 3)))
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/projects/5/items/9"))
        .and(body_json(json!({"status": "done", "expected_version": 3})))
        .respond_with(ResponseTemplate::new(200).set_body_json(item(9, 7, 4)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/projects/5/items/9"))
        .and(query_param("expected_version", "3"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/5/close"))
        .and(body_json(json!({"expected_version": 2})))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "error": {
                "code": "PROJECT_CLOSED",
                "message": "the project is closed; reopen it before changing items",
                "reason": "project_closed",
                "hint": "reopen the project with `ifg projects reopen` before changing items"
            }
        })))
        .expect(2)
        .mount(&server)
        .await;

    // create
    let created = ifg(
        &server,
        &home,
        &[
            "projects",
            "create",
            "Roadmap",
            "--description",
            "plan",
            "--json",
        ],
    )
    .success();
    assert_eq!(stdout_json(&created)["unknown_server_field"]["kept"], true);

    // list: envelope for --json, one project per line for --jsonl
    let listed = ifg(&server, &home, &["projects", "list", "--json"]).success();
    let listing = stdout_json(&listed);
    assert_eq!(listing["pagination"]["total"], 2);
    assert_eq!(listing["data"][0]["unknown_server_field"]["kept"], true);
    let jsonl = ifg(&server, &home, &["projects", "list", "--jsonl"]).success();
    let lines: Vec<Value> = stdout(&jsonl)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["id"], 5);
    let fields = ifg(
        &server,
        &home,
        &["projects", "list", "--jsonl", "--fields", "name"],
    )
    .success();
    assert_eq!(
        stdout(&fields),
        "{\"name\":\"Roadmap\"}\n{\"name\":\"Second\"}\n"
    );

    // add item
    let added = ifg(
        &server,
        &home,
        &[
            "projects",
            "item",
            "add",
            "5",
            "alice/alpha",
            "--type",
            "issue",
            "--number",
            "7",
            "--status",
            "in_progress",
            "--note",
            "look",
            "--json",
        ],
    )
    .success();
    assert_eq!(stdout_json(&added)["id"], 9);

    // item list envelope + JSONL
    let listed_items = ifg(&server, &home, &["projects", "item", "list", "5", "--json"]).success();
    let page = stdout_json(&listed_items);
    assert_eq!(page["item_count"], 4);
    assert_eq!(page["status_counts"]["done"], 1);
    assert_eq!(page["data"].as_array().unwrap().len(), 2);
    let jsonl_items = ifg(
        &server,
        &home,
        &["projects", "item", "list", "5", "--jsonl"],
    )
    .success();
    assert_eq!(stdout(&jsonl_items).lines().count(), 2);

    // edit item: version read first when --expected-version is omitted
    let edited = ifg(
        &server,
        &home,
        &[
            "projects", "item", "edit", "5", "9", "--status", "done", "--json",
        ],
    )
    .success();
    assert_eq!(stdout_json(&edited)["version"], 4);

    // remove requires --yes under --no-input (and never sends DELETE on abort)
    let refused = ifg(
        &server,
        &home,
        &["projects", "item", "remove", "5", "9", "--no-input"],
    )
    .code(2);
    assert!(stderr(&refused).contains("--yes"), "{}", stderr(&refused));
    let removed = ifg(
        &server,
        &home,
        &["projects", "item", "remove", "5", "9", "--yes", "--json"],
    )
    .success();
    assert_eq!(stdout_json(&removed)["removed"], true);

    // server conflict keeps the machine-readable reason and human hint
    let conflict = ifg(
        &server,
        &home,
        &["projects", "close", "5", "--expected-version", "2"],
    )
    .code(1);
    let text = stderr(&conflict);
    assert!(text.contains("the project is closed"), "{text}");
    assert!(text.contains("hint: reopen the project"), "{text}");
    let conflict_json = ifg(
        &server,
        &home,
        &[
            "projects",
            "close",
            "5",
            "--expected-version",
            "2",
            "--json",
        ],
    )
    .code(1);
    let stderr_text = stderr(&conflict_json);
    let last = stderr_text.lines().last().unwrap();
    let error: Value = serde_json::from_str(last).expect("last stderr line is the JSON error");
    assert_eq!(error["error"]["kind"], "conflict");
    assert_eq!(error["error"]["reason"], "project_closed");
    assert_eq!(error["error"]["http_status"], 409);
}

#[tokio::test]
async fn old_server_is_told_to_upgrade_and_never_falls_back_to_boards() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/projects"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "not found"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collaboration/capabilities"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "contract_version": "2.4",
            "server_version": "0.7.0",
            "api_capabilities": ["wiki.revision_scope.v1"],
            "capabilities": []
        })))
        .expect(1)
        .mount(&server)
        .await;
    // No board route may be reached by a projects command.
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/boards"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(0)
        .mount(&server)
        .await;

    let output = ifg(&server, &home, &["projects", "list", "--json"]).code(1);
    let text = stderr(&output);
    assert!(
        text.contains("does not support cross-repository projects"),
        "{text}"
    );
    assert!(text.contains("upgrade IronForge"), "{text}");
    assert!(!stdout(&output).contains("data"));
}

#[tokio::test]
async fn schema_classifies_projects_commands() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let remove = ifg(&server, &home, &["schema", "projects", "item", "remove"]).success();
    let doc = stdout_json(&remove);
    let leaf = &doc["commands"][0];
    assert_eq!(leaf["path"], json!(["projects", "item", "remove"]));
    assert_eq!(leaf["effect"], "destructive");
    assert_eq!(leaf["json_supported"], true);

    let list = ifg(&server, &home, &["schema", "projects", "list"]).success();
    assert_eq!(stdout_json(&list)["commands"][0]["effect"], "read");

    let create = ifg(&server, &home, &["schema", "projects", "create"]).success();
    assert_eq!(stdout_json(&create)["commands"][0]["effect"], "write");

    let edit = ifg(&server, &home, &["schema", "projects", "item", "edit"]).success();
    assert_eq!(stdout_json(&edit)["commands"][0]["effect"], "write");
}
