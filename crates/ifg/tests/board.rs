//! CLI tests for `ifg board` and the `ifg project` alias, driven through a
//! wiremock server. Covers selector resolution, raw structured output, delete
//! confirmation and impact warnings, issue-number resolution and schema facts.

use std::time::Duration;

use assert_cmd::{assert::Assert, Command};
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn ifg(server: &MockServer, home: &TempDir, args: &[&str]) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .timeout(Duration::from_secs(20))
        .args(["-R", "alice/demo"])
        .args(args);
    cmd
}

fn bare_ifg(home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("HOME", home.path())
        .env("IRONFORGE_URL", "http://127.0.0.1:9")
        .env_remove("IRONFORGE_PAT")
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY");
    cmd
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

fn board(id: i64, name: &str) -> Value {
    json!({
        "id": id,
        "repo_id": 1,
        "org_id": null,
        "name": name,
        "description": "board description",
        "created_by": 7,
        "created_at": "2026-12-01T00:00:00Z",
        "updated_at": "2026-12-01T00:00:00Z"
    })
}

fn column(id: i64, board_id: i64, name: &str, position: i32) -> Value {
    json!({
        "id": id,
        "board_id": board_id,
        "name": name,
        "color": "#6366f1",
        "position": position,
        "created_at": "2026-12-01T00:00:00Z"
    })
}

fn card(
    id: i64,
    column_id: i64,
    position: i32,
    note: Option<&str>,
    issue_id: Option<i64>,
) -> Value {
    json!({
        "id": id,
        "column_id": column_id,
        "issue_id": issue_id,
        "note": note,
        "position": position,
        "created_at": "2026-12-01T00:00:00Z",
        "updated_at": "2026-12-01T00:00:00Z"
    })
}

fn issue(id: i64, repo_id: i64, number: i64, title: &str) -> Value {
    json!({
        "id": id,
        "repo_id": repo_id,
        "number": number,
        "title": title,
        "body": null,
        "state": "open",
        "author_id": 7,
        "labels": "[]",
        "author": "alice",
        "assignees": [],
        "created_at": "2026-12-01T00:00:00Z"
    })
}

fn board_full(id: i64, name: &str, columns: Value) -> Value {
    json!({
        "board": board(id, name),
        "columns": columns,
        "future_server_field": {"kept": true}
    })
}

fn two_column_board() -> Value {
    let mut linked = card(101, 10, 1, Some("linked note"), Some(4242));
    linked["issue"] = issue(4242, 1, 3, "Linked issue");
    board_full(
        1,
        "Sprint",
        json!([
            {
                "column": column(10, 1, "To Do", 0),
                "cards": [card(100, 10, 0, Some("first note"), None), linked]
            },
            {
                "column": column(11, 1, "Done", 1),
                "cards": [card(102, 11, 0, Some("done card"), None)]
            }
        ]),
    )
}

async fn mount_list(server: &MockServer, bodies: Value) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/boards"))
        .respond_with(ResponseTemplate::new(200).set_body_json(bodies))
        .mount(server)
        .await;
}

async fn mount_detail(server: &MockServer, id: i64, body: Value) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/repos/alice/demo/boards/{id}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

async fn mount_issue(server: &MockServer, number: i64, id: i64) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/repos/alice/demo/issues/{number}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": id,
            "repo_id": 1,
            "number": number,
            "title": "Some issue"
        })))
        .mount(server)
        .await;
}

fn requests<'a>(requests: &'a [Request], method_name: &str, route: &str) -> Vec<&'a Request> {
    requests
        .iter()
        .filter(|request| request.method.as_str() == method_name && request.url.path() == route)
        .collect()
}

#[tokio::test]
async fn list_view_and_templates_keep_stable_ids_and_raw_fields() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let listed = json!([board(1, "Sprint"), board(2, "Bugs")]);
    let full = board_full(
        1,
        "Sprint",
        json!([
            {
                "column": column(10, 1, "To Do", 0),
                "cards": [
                    card(100, 10, 0, Some("first note"), None),
                    {
                        "id": 101, "column_id": 10, "issue_id": 4242, "note": "linked note",
                        "position": 1, "created_at": "2026-12-01T00:00:00Z",
                        "updated_at": "2026-12-01T00:00:00Z",
                        "issue": issue(4242, 1, 5, "Linked issue")
                    }
                ]
            },
            {"column": column(11, 1, "Done", 1), "cards": []}
        ]),
    );
    mount_list(&server, listed.clone()).await;
    mount_detail(&server, 1, full.clone()).await;

    let json_out = ifg(&server, &home, &["board", "list", "--json"])
        .assert()
        .success();
    assert_eq!(stdout_json(&json_out), listed);

    let table = ifg(&server, &home, &["board", "list"]).assert().success();
    let out = stdout(&table);
    assert!(out.contains("ID") && out.contains("NAME"), "{out}");
    assert!(
        out.contains("1") && out.contains("Sprint") && out.contains("Bugs"),
        "{out}"
    );

    let view_json = ifg(&server, &home, &["board", "view", "1", "--json"])
        .assert()
        .success();
    assert_eq!(stdout_json(&view_json), full);

    let view_human = ifg(&server, &home, &["board", "view", "Sprint"])
        .assert()
        .success();
    let out = stdout(&view_human);
    assert!(
        out.contains("#1 Sprint") && out.contains("(alice/demo)"),
        "{out}"
    );
    assert!(out.contains("COLUMN #10 pos 0 To Do"), "{out}");
    assert!(out.contains("CARD #100 pos 0"), "{out}");
    assert!(out.contains("note: first note"), "{out}");
    assert!(
        out.contains("CARD #101 pos 1 issue #5 Linked issue"),
        "{out}"
    );
    assert!(out.contains("note: linked note"), "{out}");

    let template = ifg(
        &server,
        &home,
        &[
            "board",
            "view",
            "1",
            "-q",
            "{{.board.name}} {{.columns.0.column.name}}",
        ],
    )
    .assert()
    .success();
    assert_eq!(stdout(&template), "Sprint To Do\n");

    let missing_name = ifg(&server, &home, &["board", "view", "Nope"])
        .assert()
        .code(8);
    assert!(
        stderr(&missing_name).contains("no repository board 'Nope'"),
        "{}",
        stderr(&missing_name)
    );
    let missing_id = ifg(&server, &home, &["board", "view", "99"])
        .assert()
        .code(8);
    assert!(
        stderr(&missing_id).contains("board #99 not found"),
        "{}",
        stderr(&missing_id)
    );
}

#[tokio::test]
async fn ambiguous_names_and_duplicate_card_notes_are_refused_with_candidates() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_list(&server, json!([board(3, "Sprint"), board(7, "Sprint")])).await;

    for args in [
        vec!["board", "view", "Sprint"],
        vec!["board", "edit", "Sprint", "--name", "X"],
        vec!["board", "delete", "Sprint", "--yes"],
        vec!["project", "edit", "Sprint", "--name", "X"],
    ] {
        let refused = ifg(&server, &home, &args).assert().code(2);
        let err = stderr(&refused);
        assert!(err.contains("#3") && err.contains("#7"), "{args:?}: {err}");
        assert!(
            err.contains("ambiguous") && err.contains("numeric id"),
            "{args:?}: {err}"
        );
    }
    let recorded = server.received_requests().await.unwrap();
    assert!(
        recorded
            .iter()
            .all(|request| request.method.as_str() == "GET"),
        "ambiguous writes must not send anything: {recorded:?}"
    );
    assert_eq!(
        requests(&recorded, "GET", "/api/v1/repos/alice/demo/boards").len(),
        4
    );

    // Duplicate column names and duplicate card notes are refused as well.
    let server = MockServer::start().await;
    let full = board_full(
        1,
        "Board",
        json!([
            {"column": column(10, 1, "Doing", 0), "cards": [
                card(100, 10, 0, Some("same"), None),
                card(101, 10, 1, Some("same"), None)
            ]},
            {"column": column(11, 1, "Doing", 1), "cards": []}
        ]),
    );
    mount_list(&server, json!([board(1, "Board")])).await;
    mount_detail(&server, 1, full).await;
    let refused = ifg(
        &server,
        &home,
        &["board", "column", "edit", "1", "Doing", "--name", "X"],
    )
    .assert()
    .code(2);
    let err = stderr(&refused);
    assert!(err.contains("#10") && err.contains("#11"), "{err}");
    let refused = ifg(
        &server,
        &home,
        &["board", "card", "edit", "1", "same", "--note", "X"],
    )
    .assert()
    .code(2);
    let err = stderr(&refused);
    assert!(err.contains("#100") && err.contains("#101"), "{err}");
    let refused = ifg(
        &server,
        &home,
        &["board", "card", "move", "1", "same", "--column", "Doing"],
    )
    .assert()
    .code(2);
    assert!(stderr(&refused).contains("ambiguous"));
    let recorded = server.received_requests().await.unwrap();
    assert!(
        recorded
            .iter()
            .all(|request| request.method.as_str() == "GET"),
        "ambiguous column/card writes must not send a write: {recorded:?}"
    );

    // Missing column/card ids are not found (exit 8).
    let refused = ifg(
        &server,
        &home,
        &["board", "card", "edit", "1", "999", "--note", "X"],
    )
    .assert()
    .code(8);
    assert!(stderr(&refused).contains("card #999 not found"));
    let refused = ifg(
        &server,
        &home,
        &["board", "column", "edit", "1", "999", "--name", "X"],
    )
    .assert()
    .code(8);
    assert!(stderr(&refused).contains("column #999 not found"));
}

#[tokio::test]
async fn board_create_edit_delete_confirm_and_impact() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for _ in 0..2 {
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/alice/demo/boards"))
            .and(body_json(json!({"name": "New", "description": "plan"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(board(5, "New")))
            .mount(&server)
            .await;
    }

    let created = ifg(
        &server,
        &home,
        &["board", "create", "New", "--description", "plan", "--json"],
    )
    .assert()
    .success();
    assert_eq!(stdout_json(&created)["id"], 5);
    let human = ifg(
        &server,
        &home,
        &["board", "create", "New", "--description", "plan"],
    )
    .assert()
    .success();
    assert!(stdout(&human)
        .contains("Created repository board 'New' (#5) in alice/demo with 3 default columns."));
    let recorded = server.received_requests().await.unwrap();
    assert_eq!(
        requests(&recorded, "POST", "/api/v1/repos/alice/demo/boards")
            .first()
            .map(|request| serde_json::from_slice::<Value>(&request.body).unwrap()),
        Some(json!({"name": "New", "description": "plan"}))
    );

    // No-op edits fail locally before any request.
    let server = MockServer::start().await;
    let refused = ifg(&server, &home, &["board", "edit", "1"])
        .assert()
        .code(2);
    assert!(stderr(&refused).contains("--name or --description"));
    assert!(server.received_requests().await.unwrap().is_empty());

    mount_list(&server, json!([board(1, "Sprint")])).await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/boards/1"))
        .and(body_json(json!({"name": "Renamed"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(board(1, "Renamed")))
        .mount(&server)
        .await;
    let edited = ifg(
        &server,
        &home,
        &["board", "edit", "Sprint", "--name", "Renamed"],
    )
    .assert()
    .success();
    assert!(stdout(&edited).contains("Updated repository board 'Renamed' (#1) in alice/demo."));

    // Delete needs confirmation, tells which cards are affected, and honours
    // --no-input without assuming yes or sending DELETE.
    let server = MockServer::start().await;
    mount_list(&server, json!([board(1, "Sprint")])).await;
    let full = two_column_board();
    mount_detail(&server, 1, full).await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/boards/1"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let refused = ifg(&server, &home, &["--no-input", "board", "delete", "Sprint"])
        .assert()
        .code(2);
    let err = stderr(&refused);
    assert!(err.contains("--yes"), "{err}");
    assert!(
        err.contains("warning:") && err.contains("card #100") && err.contains("card #102"),
        "{err}"
    );
    assert!(err.contains("first note"), "{err}");
    assert!(err.contains("issue #3"), "{err}");
    let recorded = server.received_requests().await.unwrap();
    assert!(requests(&recorded, "DELETE", "/api/v1/repos/alice/demo/boards/1").is_empty());

    let non_tty = ifg(&server, &home, &["board", "delete", "1"])
        .assert()
        .code(2);
    assert!(stderr(&non_tty).contains("--yes"));
    let recorded = server.received_requests().await.unwrap();
    assert!(requests(&recorded, "DELETE", "/api/v1/repos/alice/demo/boards/1").is_empty());

    let deleted = ifg(
        &server,
        &home,
        &["board", "delete", "Sprint", "--yes", "--json"],
    )
    .assert()
    .success();
    assert_eq!(
        stdout_json(&deleted),
        json!({"deleted": true, "id": 1, "columns_deleted": 2, "cards_deleted": 3})
    );
    assert!(stderr(&deleted).contains("warning:"));
    let recorded = server.received_requests().await.unwrap();
    assert_eq!(
        requests(&recorded, "DELETE", "/api/v1/repos/alice/demo/boards/1").len(),
        1
    );

    let human = ifg(&server, &home, &["board", "delete", "1", "--yes"])
        .assert()
        .success();
    assert!(stdout(&human).contains("Deleted board 'Sprint' (#1) (3 card(s) removed)."));
}

#[tokio::test]
async fn column_commands_resolve_names_and_show_delete_impact() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let full = two_column_board();
    mount_list(&server, json!([board(1, "Sprint")])).await;
    mount_detail(&server, 1, full.clone()).await;

    let listed = ifg(&server, &home, &["board", "column", "list", "1", "--json"])
        .assert()
        .success();
    assert_eq!(stdout_json(&listed), full["columns"]);
    let table = ifg(&server, &home, &["board", "column", "list", "Sprint"])
        .assert()
        .success();
    let out = stdout(&table);
    assert!(
        out.contains("POS") && out.contains("CARDS") && out.contains("To Do"),
        "{out}"
    );

    // Create with color.
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/boards/1/columns"))
        .and(body_json(json!({"name": "Review", "color": "#f00"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(column(20, 1, "Review", 2)))
        .mount(&server)
        .await;
    let created = ifg(
        &server,
        &home,
        &[
            "board", "column", "create", "1", "Review", "--color", "#f00",
        ],
    )
    .assert()
    .success();
    assert!(stdout(&created).contains("Created column 'Review' (#20) at position 2"));

    // No-op edit fails locally.
    let server2 = MockServer::start().await;
    let refused = ifg(&server2, &home, &["board", "column", "edit", "1", "To Do"])
        .assert()
        .code(2);
    assert!(stderr(&refused).contains("--name or --color"));
    assert!(server2.received_requests().await.unwrap().is_empty());

    // Edit by name.
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/boards/1/columns/10"))
        .and(body_json(json!({"name": "Doing"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(column(10, 1, "Doing", 0)))
        .mount(&server)
        .await;
    let edited = ifg(
        &server,
        &home,
        &["board", "column", "edit", "1", "To Do", "--name", "Doing"],
    )
    .assert()
    .success();
    assert!(stdout(&edited).contains("Updated column 'Doing' (#10)."));

    // Delete shows the cards the column contains and refuses under --no-input.
    let refused = ifg(
        &server,
        &home,
        &["--no-input", "board", "column", "delete", "1", "To Do"],
    )
    .assert()
    .code(2);
    let err = stderr(&refused);
    assert!(err.contains("--yes"), "{err}");
    assert!(
        err.contains("card #100") && err.contains("card #101"),
        "{err}"
    );
    let recorded = server.received_requests().await.unwrap();
    assert!(requests(
        &recorded,
        "DELETE",
        "/api/v1/repos/alice/demo/boards/1/columns/10"
    )
    .is_empty());

    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/boards/1/columns/10"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let deleted = ifg(
        &server,
        &home,
        &["board", "column", "delete", "1", "10", "--yes", "--json"],
    )
    .assert()
    .success();
    assert_eq!(
        stdout_json(&deleted),
        json!({"deleted": true, "id": 10, "cards_deleted": 2})
    );
    let recorded = server.received_requests().await.unwrap();
    assert_eq!(
        requests(
            &recorded,
            "DELETE",
            "/api/v1/repos/alice/demo/boards/1/columns/10"
        )
        .len(),
        1
    );
}

#[tokio::test]
async fn card_list_add_and_edit_keep_issue_tri_state() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let full = two_column_board();
    mount_list(&server, json!([board(1, "Sprint")])).await;
    mount_detail(&server, 1, full.clone()).await;

    let all = ifg(&server, &home, &["board", "card", "list", "1", "--json"])
        .assert()
        .success();
    assert_eq!(
        stdout_json(&all),
        json!([
            full["columns"][0]["cards"][0],
            full["columns"][0]["cards"][1],
            full["columns"][1]["cards"][0]
        ])
    );
    let filtered = ifg(
        &server,
        &home,
        &["board", "card", "list", "1", "--column", "Done", "--json"],
    )
    .assert()
    .success();
    assert_eq!(
        stdout_json(&filtered),
        json!([full["columns"][1]["cards"][0]])
    );
    let table = ifg(&server, &home, &["board", "card", "list", "1"])
        .assert()
        .success();
    let out = stdout(&table);
    assert!(
        out.contains("#3") && out.contains("first note") && out.contains("done card"),
        "{out}"
    );

    // Add: note only, both, issue only, and no content.
    let refused = ifg(&server, &home, &["board", "card", "add", "1", "To Do"])
        .assert()
        .code(2);
    assert!(stderr(&refused).contains("--note or --issue"));
    let server2 = MockServer::start().await;
    let refused = ifg(&server2, &home, &["board", "card", "add", "1", "To Do"])
        .assert()
        .code(2);
    assert!(stderr(&refused).contains("--note or --issue"));
    assert!(server2.received_requests().await.unwrap().is_empty());

    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/boards/1/columns/10/cards"))
        .and(body_json(json!({"note": "hello"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(card(
            200,
            10,
            2,
            Some("hello"),
            None,
        )))
        .mount(&server)
        .await;
    let added = ifg(
        &server,
        &home,
        &["board", "card", "add", "1", "To Do", "--note", "hello"],
    )
    .assert()
    .success();
    assert!(stdout(&added).contains("Added card #200 to column 'To Do' (#10) at position 2."));

    mount_issue(&server, 3, 4242).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/boards/1/columns/10/cards"))
        .and(body_json(json!({"issue_id": 4242, "note": "with issue"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(card(
            201,
            10,
            3,
            Some("with issue"),
            Some(4242),
        )))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/boards/1/columns/10/cards"))
        .and(body_json(json!({"issue_id": 4242})))
        .respond_with(ResponseTemplate::new(201).set_body_json(card(202, 10, 4, None, Some(4242))))
        .mount(&server)
        .await;
    ifg(
        &server,
        &home,
        &[
            "board",
            "card",
            "add",
            "1",
            "To Do",
            "--note",
            "with issue",
            "--issue",
            "3",
            "--json",
        ],
    )
    .assert()
    .success();
    ifg(
        &server,
        &home,
        &["board", "card", "add", "1", "10", "--issue", "3", "--json"],
    )
    .assert()
    .success();
    let recorded = server.received_requests().await.unwrap();
    let issue_lookups = requests(&recorded, "GET", "/api/v1/repos/alice/demo/issues/3");
    assert_eq!(issue_lookups.len(), 2);
    let bodies: Vec<Value> = requests(
        &recorded,
        "POST",
        "/api/v1/repos/alice/demo/boards/1/columns/10/cards",
    )
    .iter()
    .map(|request| serde_json::from_slice(&request.body).unwrap())
    .collect();
    assert!(bodies.contains(&json!({"note": "hello"})), "{bodies:?}");
    assert!(
        bodies.contains(&json!({"issue_id": 4242, "note": "with issue"})),
        "{bodies:?}"
    );
    assert!(bodies.contains(&json!({"issue_id": 4242})), "{bodies:?}");
    assert!(
        bodies.iter().all(|body| body["issue_id"] != json!(3)),
        "the issue number must be resolved to its database id: {bodies:?}"
    );

    // Edit: omitted keeps the link, --clear-issue sends null, --issue relinks.
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/boards/1/cards/100"))
        .and(body_json(json!({"note": "updated"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(
            100,
            10,
            0,
            Some("updated"),
            None,
        )))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/boards/1/cards/100"))
        .and(body_json(json!({"issue_id": null})))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(
            100,
            10,
            0,
            Some("updated"),
            None,
        )))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/boards/1/cards/101"))
        .and(body_json(json!({"issue_id": 4242})))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(
            101,
            10,
            1,
            Some("linked note"),
            Some(4242),
        )))
        .mount(&server)
        .await;
    ifg(
        &server,
        &home,
        &["board", "card", "edit", "1", "100", "--note", "updated"],
    )
    .assert()
    .success();
    ifg(
        &server,
        &home,
        &["board", "card", "edit", "1", "100", "--clear-issue"],
    )
    .assert()
    .success();
    ifg(
        &server,
        &home,
        &["board", "card", "edit", "1", "linked note", "--issue", "3"],
    )
    .assert()
    .success();
    let recorded = server.received_requests().await.unwrap();
    let patches: Vec<Value> = requests(
        &recorded,
        "PATCH",
        "/api/v1/repos/alice/demo/boards/1/cards/100",
    )
    .iter()
    .chain(
        requests(
            &recorded,
            "PATCH",
            "/api/v1/repos/alice/demo/boards/1/cards/101",
        )
        .iter(),
    )
    .map(|request| serde_json::from_slice(&request.body).unwrap())
    .collect();
    assert_eq!(patches.len(), 3, "{patches:?}");
    assert!(
        patches.contains(&json!({"note": "updated"})),
        "note-only edit must omit issue_id: {patches:?}"
    );
    let cleared = patches
        .iter()
        .find(|body| body.get("issue_id").is_some_and(Value::is_null))
        .expect("--clear-issue sends JSON null");
    assert_eq!(cleared, &json!({"issue_id": null}));
    assert!(patches.contains(&json!({"issue_id": 4242})), "{patches:?}");

    // Invalid edit combinations fail before any request.
    let server3 = MockServer::start().await;
    for args in [
        vec!["board", "card", "edit", "1", "100"],
        vec![
            "board",
            "card",
            "edit",
            "1",
            "100",
            "--issue",
            "3",
            "--clear-issue",
        ],
    ] {
        let refused = ifg(&server3, &home, &args).assert().code(2);
        assert!(!stderr(&refused).is_empty());
    }
    assert!(server3.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn issue_numbers_resolve_in_the_target_repository() {
    let home = TempDir::new().unwrap();
    for (owner_repo, repo_id, issue_id) in [("alice/first", 1, 101), ("alice/second", 2, 202)] {
        let server = MockServer::start().await;
        let (owner, repo) = owner_repo.split_once('/').unwrap();
        let base = format!("/api/v1/repos/{owner}/{repo}");
        Mock::given(method("GET"))
            .and(path(format!("{base}/boards")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                "id": 1, "repo_id": repo_id, "org_id": null, "name": "Board",
                "description": null, "created_by": 1,
                "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:00:00Z"
            }])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{base}/boards/1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "board": {
                    "id": 1, "repo_id": repo_id, "org_id": null, "name": "Board",
                    "description": null, "created_by": 1,
                    "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:00:00Z"
                },
                "columns": [{
                    "column": {"id": 10, "board_id": 1, "name": "To Do", "color": null,
                               "position": 0, "created_at": "2026-12-01T00:00:00Z"},
                    "cards": [{
                        "id": 7, "column_id": 10, "issue_id": null, "note": "card",
                        "position": 0, "created_at": "2026-12-01T00:00:00Z",
                        "updated_at": "2026-12-01T00:00:00Z", "issue": null
                    }]
                }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{base}/issues/1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": issue_id, "repo_id": repo_id, "number": 1, "title": "t"
            })))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path(format!("{base}/boards/1/cards/7")))
            .and(body_json(json!({"issue_id": issue_id})))
            .respond_with(ResponseTemplate::new(200).set_body_json(card(
                7,
                10,
                0,
                Some("card"),
                Some(issue_id),
            )))
            .mount(&server)
            .await;
        let mut cmd = Command::cargo_bin("ifg").unwrap();
        cmd.env("IRONFORGE_URL", server.uri())
            .env("IRONFORGE_PAT", "ifp_test")
            .env("XDG_CONFIG_HOME", home.path())
            .env_remove("IFG_NO_INPUT")
            .args([
                "-R", owner_repo, "board", "card", "edit", "1", "7", "--issue", "1", "--json",
            ])
            .assert()
            .success();
        let recorded = server.received_requests().await.unwrap();
        let patched = requests(&recorded, "PATCH", &format!("{base}/boards/1/cards/7"));
        assert_eq!(patched.len(), 1);
        let body: Value = serde_json::from_slice(&patched[0].body).unwrap();
        assert_eq!(body, json!({"issue_id": issue_id}), "{owner_repo}");
        // The database id is never the repository-local issue number.
        if issue_id != 1 {
            assert_ne!(body["issue_id"], json!(1));
        }
    }
}

#[tokio::test]
async fn card_move_reorder_and_delete() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_list(&server, json!([board(1, "Sprint")])).await;
    mount_detail(&server, 1, two_column_board()).await;

    // Default position appends to the target column (Done has one other card).
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/boards/1/cards/101/move"))
        .and(body_json(json!({"column_id": 11, "position": 1})))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(
            101,
            11,
            1,
            Some("linked note"),
            Some(4242),
        )))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/boards/1/cards/101/move"))
        .and(body_json(json!({"column_id": 11, "position": 0})))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(
            101,
            11,
            0,
            Some("linked note"),
            Some(4242),
        )))
        .mount(&server)
        .await;
    let moved = ifg(
        &server,
        &home,
        &["board", "card", "move", "1", "101", "--column", "Done"],
    )
    .assert()
    .success();
    assert!(stdout(&moved).contains("Moved card #101 to column 'Done' (#11) at position 1."));
    ifg(
        &server,
        &home,
        &[
            "board",
            "card",
            "move",
            "1",
            "linked note",
            "--column",
            "11",
            "--position",
            "0",
            "--json",
        ],
    )
    .assert()
    .success();
    let recorded = server.received_requests().await.unwrap();
    let moves = requests(
        &recorded,
        "POST",
        "/api/v1/repos/alice/demo/boards/1/cards/101/move",
    );
    assert_eq!(moves.len(), 2);
    let bodies: Vec<Value> = moves
        .iter()
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect();
    assert!(
        bodies.contains(&json!({"column_id": 11, "position": 1})),
        "{bodies:?}"
    );
    assert!(
        bodies.contains(&json!({"column_id": 11, "position": 0})),
        "{bodies:?}"
    );

    // Negative position is a usage error before any request.
    let server2 = MockServer::start().await;
    let refused = ifg(
        &server2,
        &home,
        &[
            "board",
            "card",
            "move",
            "1",
            "100",
            "--column",
            "Done",
            "--position",
            "-1",
        ],
    )
    .assert()
    .code(2);
    assert!(!stderr(&refused).is_empty());
    assert!(server2.received_requests().await.unwrap().is_empty());

    // Reorder by ids or note text: the whole column order is one request.
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/boards/1/cards/reorder"))
        .and(body_json(json!({"positions": [[101, 0], [100, 1]]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
        .mount(&server)
        .await;
    let reordered = ifg(
        &server,
        &home,
        &["board", "card", "reorder", "1", "To Do", "101", "100"],
    )
    .assert()
    .success();
    assert!(stdout(&reordered).contains("Reordered 2 card(s) in column 'To Do' (#10): #101, #100."));
    let reordered_json = ifg(
        &server,
        &home,
        &[
            "board",
            "card",
            "reorder",
            "1",
            "10",
            "linked note",
            "first note",
            "--json",
        ],
    )
    .assert()
    .success();
    assert_eq!(stdout_json(&reordered_json), json!({"status": "ok"}));
    let recorded = server.received_requests().await.unwrap();
    assert_eq!(
        requests(
            &recorded,
            "POST",
            "/api/v1/repos/alice/demo/boards/1/cards/reorder"
        )
        .len(),
        2
    );

    // Incomplete or duplicated order lists fail before the reorder request.
    let before = requests(
        &recorded,
        "POST",
        "/api/v1/repos/alice/demo/boards/1/cards/reorder",
    )
    .len();
    let missing = ifg(
        &server,
        &home,
        &["board", "card", "reorder", "1", "To Do", "100"],
    )
    .assert()
    .code(2);
    assert!(
        stderr(&missing).contains("missing: #101"),
        "{}",
        stderr(&missing)
    );
    let duplicate = ifg(
        &server,
        &home,
        &["board", "card", "reorder", "1", "To Do", "100", "100"],
    )
    .assert()
    .code(2);
    assert!(
        stderr(&duplicate).contains("listed more than once"),
        "{}",
        stderr(&duplicate)
    );
    let recorded = server.received_requests().await.unwrap();
    assert_eq!(
        requests(
            &recorded,
            "POST",
            "/api/v1/repos/alice/demo/boards/1/cards/reorder"
        )
        .len(),
        before
    );

    // Delete needs confirmation; --yes deletes.
    let refused = ifg(
        &server,
        &home,
        &["--no-input", "board", "card", "delete", "1", "100"],
    )
    .assert()
    .code(2);
    assert!(stderr(&refused).contains("--yes"));
    let recorded = server.received_requests().await.unwrap();
    assert!(requests(
        &recorded,
        "DELETE",
        "/api/v1/repos/alice/demo/boards/1/cards/100"
    )
    .is_empty());

    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/boards/1/cards/100"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let deleted = ifg(
        &server,
        &home,
        &["board", "card", "delete", "1", "100", "--yes", "--json"],
    )
    .assert()
    .success();
    assert_eq!(stdout_json(&deleted), json!({"deleted": true, "id": 100}));
    let human = ifg(
        &server,
        &home,
        &["board", "card", "delete", "1", "100", "--yes"],
    )
    .assert()
    .success();
    assert!(stdout(&human).contains("Deleted card #100."));
    let recorded = server.received_requests().await.unwrap();
    assert_eq!(
        requests(
            &recorded,
            "DELETE",
            "/api/v1/repos/alice/demo/boards/1/cards/100"
        )
        .len(),
        2
    );
}

#[tokio::test]
async fn project_alias_matches_board_commands_and_explains_scope_in_help() {
    let home = TempDir::new().unwrap();
    let help_board = bare_ifg(&home).args(["board", "--help"]).assert().success();
    let out = stdout(&help_board);
    assert!(
        out.contains("repository-scoped") && out.contains("ifg project"),
        "{out}"
    );
    let help_project = bare_ifg(&home)
        .args(["project", "--help"])
        .assert()
        .success();
    let out = stdout(&help_project);
    assert!(out.contains("Alias for `ifg board`"), "{out}");
    assert!(
        out.contains("Use `ifg projects` for personal and organization projects"),
        "{out}"
    );

    let server = MockServer::start().await;
    let listed = json!([board(1, "Sprint")]);
    mount_list(&server, listed.clone()).await;
    let alias = ifg(&server, &home, &["project", "list", "--json"])
        .assert()
        .success();
    assert_eq!(stdout_json(&alias), listed);
    let board = ifg(&server, &home, &["board", "list", "--json"])
        .assert()
        .success();
    assert_eq!(stdout_json(&board), listed);
}

#[test]
fn schema_reports_effects_structured_output_and_no_idempotency_key() {
    let home = TempDir::new().unwrap();
    for prefix in ["board", "project"] {
        let doc = {
            let out = bare_ifg(&home)
                .args(["schema", prefix])
                .assert()
                .success()
                .get_output()
                .clone();
            serde_json::from_slice::<Value>(&out.stdout).unwrap()
        };
        let root = &doc["commands"][0];
        assert_eq!(root["path"], json!([prefix]));
        let mut leaves = Vec::new();
        fn walk(node: &Value, out: &mut Vec<(String, Value)>) {
            let subs = node["subcommands"].as_array().unwrap();
            if subs.is_empty() {
                let path = node["path"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect::<Vec<_>>()
                    .join(" ");
                out.push((path, node.clone()));
            } else {
                for sub in subs {
                    walk(sub, out);
                }
            }
        }
        walk(root, &mut leaves);
        for (leaf, effect) in [
            ("list", "read"),
            ("view", "read"),
            ("create", "write"),
            ("edit", "write"),
            ("delete", "destructive"),
            ("column list", "read"),
            ("column create", "write"),
            ("column edit", "write"),
            ("column delete", "destructive"),
            ("card list", "read"),
            ("card add", "write"),
            ("card edit", "write"),
            ("card move", "write"),
            ("card reorder", "write"),
            ("card delete", "destructive"),
        ] {
            let full = format!("{prefix} {leaf}");
            let (_, node) = leaves
                .iter()
                .find(|(path, _)| path == &full)
                .unwrap_or_else(|| panic!("schema missing {full}"));
            assert_eq!(node["effect"], effect, "{full}");
            assert_eq!(node["json_supported"], true, "{full}");
            assert_eq!(node["accepts_idempotency_key"], false, "{full}");
        }
        let card_edit = &leaves
            .iter()
            .find(|(path, _)| path == &format!("{prefix} card edit"))
            .unwrap()
            .1;
        let arg_names: Vec<&str> = card_edit["args"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|arg| arg["long"].as_str())
            .collect();
        assert!(arg_names.contains(&"--clear-issue"), "{arg_names:?}");
        assert!(arg_names.contains(&"--issue"), "{arg_names:?}");
    }
}

#[tokio::test]
async fn invalid_combinations_fail_before_network_side_effects() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec!["--idempotency-key", "k-1", "board", "create", "X"],
        vec![
            "--idempotency-key",
            "k-1",
            "board",
            "card",
            "move",
            "1",
            "2",
            "--column",
            "3",
        ],
        vec![
            "board",
            "card",
            "move",
            "1",
            "2",
            "--column",
            "3",
            "--position",
            "-1",
        ],
        vec!["board", "edit", "1"],
        vec!["board", "column", "edit", "1", "c"],
        vec!["board", "card", "add", "1", "c"],
        vec!["board", "card", "edit", "1", "2"],
        vec![
            "board",
            "card",
            "edit",
            "1",
            "2",
            "--issue",
            "3",
            "--clear-issue",
        ],
    ] {
        let refused = ifg(&server, &home, &args).assert().code(2);
        assert!(!stderr(&refused).is_empty(), "{args:?}");
    }
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "invalid combinations must not reach the server"
    );
}
