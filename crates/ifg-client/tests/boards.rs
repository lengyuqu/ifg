//! ifg-client board endpoints: request bodies, paths and raw/typed twins.

use std::time::Duration;

use ifg_client::{Client, Secret, UpdateBoardOptions, UpdateCardOptions, UpdateColumnOptions};
use serde_json::{json, Value};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client_for(server: &MockServer) -> Client {
    Client::builder(server.uri())
        .token(Secret::new("ifp_testtoken"))
        .timeout(Duration::from_secs(5))
        .max_retries(0)
        .build()
        .unwrap()
}

fn board(id: i64, name: &str) -> Value {
    json!({
        "id": id,
        "repo_id": 1,
        "org_id": null,
        "name": name,
        "description": "desc",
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

fn issue(id: i64, number: i64) -> Value {
    json!({
        "id": id,
        "repo_id": 1,
        "number": number,
        "title": "Linked issue",
        "body": null,
        "state": "open",
        "author_id": 7,
        "labels": "[]",
        "author": "alice",
        "assignees": [],
        "created_at": "2026-12-01T00:00:00Z"
    })
}

fn full_board() -> Value {
    let mut card_with_issue = card(101, 10, 1, Some("linked"), Some(55));
    card_with_issue["issue"] = issue(55, 9);
    json!({
        "board": board(1, "Sprint"),
        "columns": [
            {
                "column": column(10, 1, "To Do", 0),
                "cards": [card(100, 10, 0, Some("first"), None), card_with_issue]
            },
            {
                "column": column(11, 1, "Done", 1),
                "cards": []
            }
        ],
        "future_server_field": {"kept": true}
    })
}

#[tokio::test]
async fn list_and_get_keep_raw_fields_and_parse_typed_twins() {
    let server = MockServer::start().await;
    let mut listed = board(1, "Sprint");
    listed["unknown_field"] = json!("kept");
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/boards"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([listed])))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/boards/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(full_board()))
        .expect(2)
        .mount(&server)
        .await;

    let client = client_for(&server);
    let boards = client.boards("alice", "demo");
    let raw = boards.list_raw().await.unwrap();
    assert_eq!(raw[0]["unknown_field"], "kept");
    let typed = boards.list().await.unwrap();
    assert_eq!(typed.len(), 1);
    assert_eq!(typed[0].name, "Sprint");

    let raw = boards.get_raw(1).await.unwrap();
    assert_eq!(raw["future_server_field"]["kept"], true);
    let typed = boards.get(1).await.unwrap();
    assert_eq!(typed.board.id, 1);
    assert_eq!(typed.columns.len(), 2);
    assert_eq!(typed.columns[0].cards.len(), 2);
    assert_eq!(typed.columns[0].cards[1].card.issue_id, Some(55));
    assert_eq!(
        typed.columns[0].cards[1]
            .issue
            .as_ref()
            .map(|issue| issue.number),
        Some(9)
    );
}

#[tokio::test]
async fn board_and_column_writes_send_only_the_expected_body() {
    let server = MockServer::start().await;
    let base = "/api/v1/repos/alice/demo/boards";
    Mock::given(method("POST"))
        .and(path(base))
        .and(body_json(json!({"name": "Sprint", "description": "plan"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(board(1, "Sprint")))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("{base}/1")))
        .and(body_json(json!({"name": "Renamed"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(board(1, "Renamed")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{base}/1/columns")))
        .and(body_json(json!({"name": "Review", "color": "#f00"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(column(20, 1, "Review", 3)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("{base}/1/columns/20")))
        .and(body_json(json!({"color": "#0f0"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(column(20, 1, "Review", 3)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("{base}/1/columns/20")))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("{base}/1")))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let client = client_for(&server);
    let boards = client.boards("alice", "demo");
    let created = boards.create_raw("Sprint", Some("plan")).await.unwrap();
    assert_eq!(created["id"], 1);
    let typed = boards.create("Sprint", Some("plan")).await.unwrap();
    assert_eq!(typed.name, "Sprint");
    let updated = boards
        .update_raw(
            1,
            &UpdateBoardOptions {
                name: Some("Renamed".into()),
                description: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(updated["name"], "Renamed");
    let col = boards
        .create_column(1, "Review", Some("#f00"))
        .await
        .unwrap();
    assert_eq!(col.id, 20);
    boards
        .update_column_raw(
            1,
            20,
            &UpdateColumnOptions {
                name: None,
                color: Some("#0f0".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(boards.delete_column_raw(1, 20).await.unwrap(), Value::Null);
    assert_eq!(boards.delete_raw(1).await.unwrap(), Value::Null);
}

#[tokio::test]
async fn card_writes_keep_omitted_null_and_linked_issue_distinct() {
    let server = MockServer::start().await;
    let base = "/api/v1/repos/alice/demo/boards/1";
    Mock::given(method("POST"))
        .and(path(format!("{base}/columns/10/cards")))
        .and(body_json(json!({"issue_id": 55, "note": "note"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(card(
            100,
            10,
            0,
            Some("note"),
            Some(55),
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("{base}/cards/100")))
        .and(body_json(json!({"note": "changed"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(
            100,
            10,
            0,
            Some("changed"),
            Some(55),
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("{base}/cards/100")))
        .and(body_json(json!({"issue_id": null})))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(
            100,
            10,
            0,
            Some("changed"),
            None,
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("{base}/cards/100")))
        .and(body_json(json!({"issue_id": 77})))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(
            100,
            10,
            0,
            Some("changed"),
            Some(77),
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{base}/cards/100/move")))
        .and(body_json(json!({"column_id": 11, "position": 0})))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(
            100,
            11,
            0,
            Some("changed"),
            Some(77),
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{base}/cards/reorder")))
        .and(body_json(json!({"positions": [[101, 0], [100, 1]]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("{base}/cards/100")))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let client = client_for(&server);
    let boards = client.boards("alice", "demo");
    boards
        .create_card_raw(1, 10, Some(55), Some("note"))
        .await
        .unwrap();
    boards
        .update_card_raw(
            1,
            100,
            &UpdateCardOptions {
                note: Some("changed".into()),
                issue_id: None,
            },
        )
        .await
        .unwrap();
    let unlinked = boards
        .update_card_raw(
            1,
            100,
            &UpdateCardOptions {
                note: None,
                issue_id: Some(None),
            },
        )
        .await
        .unwrap();
    assert_eq!(unlinked["issue_id"], Value::Null);
    boards
        .update_card_raw(
            1,
            100,
            &UpdateCardOptions {
                note: None,
                issue_id: Some(Some(77)),
            },
        )
        .await
        .unwrap();
    let moved = boards.move_card_raw(1, 100, 11, 0).await.unwrap();
    assert_eq!(moved["column_id"], 11);
    let reordered = boards
        .reorder_cards_raw(1, &[(101, 0), (100, 1)])
        .await
        .unwrap();
    assert_eq!(reordered["status"], "ok");
    assert_eq!(boards.delete_card_raw(1, 100).await.unwrap(), Value::Null);
}
