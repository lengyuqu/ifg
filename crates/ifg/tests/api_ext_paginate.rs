mod api_ext_support;

use api_ext_support::{stderr_text, with_token};
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn page(items: Value, page_no: u64, has_next: bool) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "data": items,
        "pagination": {
            "page": page_no,
            "per_page": 100,
            "total": 10,
            "total_pages": if has_next { page_no + 1 } else { page_no },
            "has_next": has_next,
            "has_prev": page_no > 1
        }
    }))
}

#[tokio::test]
async fn paginate_merges_and_slurp_preserves_page_boundaries() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (page_no, items, has_next) in [
        (1, json!([{"name": "a"}, {"name": "b"}]), true),
        (2, json!([{"name": "c"}]), false),
    ] {
        Mock::given(method("GET"))
            .and(path("/api/v1/list"))
            .and(query_param("page", page_no.to_string()))
            .and(query_param("per_page", "100"))
            .respond_with(page(items, page_no, has_next))
            .expect(3)
            .mount(&server)
            .await;
    }

    let output = with_token(&server, &home, "ifp_test")
        .args(["api", "list", "--paginate"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([{"name": "a"}, {"name": "b"}, {"name": "c"}])
    );
    assert!(output.stdout.ends_with(b"\n"));

    let output = with_token(&server, &home, "ifp_test")
        .args(["api", "list", "--paginate", "--slurp"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([[{"name": "a"}, {"name": "b"}], [{"name": "c"}]])
    );

    let output = with_token(&server, &home, "ifp_test")
        .args(["api", "list", "--paginate", "--slurp", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([[{"name": "a"}, {"name": "b"}], [{"name": "c"}]])
    );
}

#[tokio::test]
async fn json_and_silent_pagination_follow_the_matrix() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (page_no, items, has_next) in [
        (1, json!([{"name": "a"}]), true),
        (2, json!([{"name": "b"}]), false),
    ] {
        Mock::given(method("GET"))
            .and(path("/api/v1/matrix"))
            .and(query_param("page", page_no.to_string()))
            .respond_with(page(items, page_no, has_next))
            .expect(2)
            .mount(&server)
            .await;
    }
    let json_out = with_token(&server, &home, "ifp_test")
        .args(["api", "matrix", "--paginate", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&json_out.stdout).unwrap(),
        json!([{"name": "a"}, {"name": "b"}])
    );
    let silent = with_token(&server, &home, "ifp_test")
        .args(["api", "matrix", "--paginate", "--silent"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert!(silent.stdout.is_empty());
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}

#[tokio::test]
async fn existing_single_page_array_and_jq_template_still_work() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/tokens"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"id": 1}, {"id": 2}])))
        .expect(1)
        .mount(&server)
        .await;

    let output = with_token(&server, &home, "ifp_test")
        .args(["api", "tokens", "--paginate"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([{"id": 1}, {"id": 2}])
    );

    Mock::given(method("GET"))
        .and(path("/api/v1/tokens2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"id": 1}, {"id": 2}])))
        .expect(1)
        .mount(&server)
        .await;
    let output = with_token(&server, &home, "ifp_test")
        .args(["api", "tokens2", "--paginate", "--slurp"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([[{"id": 1}, {"id": 2}]])
    );

    for (page_no, items, has_next) in [
        (1, json!([{"name": "a"}]), true),
        (2, json!([{"name": "b"}]), false),
    ] {
        Mock::given(method("GET"))
            .and(path("/api/v1/named"))
            .and(query_param("page", page_no.to_string()))
            .respond_with(page(items, page_no, has_next))
            .expect(2)
            .mount(&server)
            .await;
    }
    let output = with_token(&server, &home, "ifp_test")
        .args(["api", "named", "--paginate", "-q", "{{.name}}"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(output.stdout, b"a\nb\n");

    let output = with_token(&server, &home, "ifp_test")
        .args(["api", "named", "--paginate", "--jq", "map(.name)"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!(["a", "b"])
    );
}

#[tokio::test]
async fn cursor_shape_preserves_query_and_stops_on_empty_or_duplicate_cursor() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/things"))
        .and(query_param("state", "open"))
        .and(query_param("cursor", "c0"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"items": [{"n": 1}], "next_cursor": "c1"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/things"))
        .and(query_param("state", "open"))
        .and(query_param("cursor", "c1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"items": [{"n": 2}], "next_cursor": null})),
        )
        .expect(1)
        .mount(&server)
        .await;

    let output = with_token(&server, &home, "ifp_test")
        .args(["api", "things?state=open&cursor=c0", "--paginate"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([{"n": 1}, {"n": 2}])
    );

    // Duplicate cursor: fetch page 1 with cursor c0; the next cursor repeats it.
    Mock::given(method("GET"))
        .and(path("/api/v1/loop"))
        .and(query_param("cursor", "c0"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"items": [{"n": 1}], "next_cursor": "c0"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let output = with_token(&server, &home, "ifp_test")
        .args(["api", "loop?cursor=c0", "--paginate"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([{"n": 1}])
    );

    // Empty page stops even when the server still advertises a next page.
    Mock::given(method("GET"))
        .and(path("/api/v1/empty"))
        .respond_with(page(json!([]), 1, true))
        .expect(1)
        .mount(&server)
        .await;
    let output = with_token(&server, &home, "ifp_test")
        .args(["api", "empty", "--paginate", "--slurp"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([[]])
    );
    let requests = server.received_requests().await.unwrap();
    let empty_requests = requests
        .iter()
        .filter(|r| r.url.path() == "/api/v1/empty")
        .count();
    assert_eq!(empty_requests, 1);
}

#[tokio::test]
async fn headers_are_sent_on_every_page_and_mid_failure_prints_no_partial_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/ok"))
        .and(query_param("page", "1"))
        .respond_with(page(json!([{"name": "a"}]), 1, true))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/ok"))
        .and(query_param("page", "2"))
        .respond_with(page(json!([{"name": "b"}]), 2, false))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/fail"))
        .and(query_param("page", "1"))
        .respond_with(page(json!([{"name": "a"}]), 1, true))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/fail"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "gone", "request_id": null}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let output = with_token(&server, &home, "ifp_test")
        .args([
            "api",
            "ok",
            "--paginate",
            "-H",
            "X-Page: yes",
            "-H",
            "Accept: application/json",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([{"name": "a"}, {"name": "b"}])
    );
    let requests = server.received_requests().await.unwrap();
    let ok_requests: Vec<_> = requests
        .iter()
        .filter(|r| r.url.path() == "/api/v1/ok")
        .collect();
    assert_eq!(ok_requests.len(), 2);
    for request in ok_requests {
        assert_eq!(request.headers.get("x-page").unwrap(), "yes");
    }

    let failed = with_token(&server, &home, "ifp_test")
        .args(["api", "fail", "--paginate"])
        .assert()
        .code(8)
        .get_output()
        .clone();
    assert!(failed.stdout.is_empty());
    assert!(stderr_text(&failed).contains("API error"));
}

#[tokio::test]
async fn arbitrary_json_envelopes_are_not_guessed_as_next_page() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for endpoint in ["results", "random", "dataonly"] {
        let body = match endpoint {
            "results" => json!({"results": [1, 2], "total": 2}),
            "random" => json!({"items": [1], "next": "x"}),
            _ => json!({"data": [1], "pagination": {}}),
        };
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/{endpoint}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
        let out = with_token(&server, &home, "ifp_test")
            .args(["api", endpoint, "--paginate"])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(out.stdout.is_empty(), "{endpoint}");
        assert!(!stderr_text(&out).contains("[1, 2]"));
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn invalid_pagination_combinations_send_nothing() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec!["api", "list", "--slurp"],
        vec!["api", "list", "--paginate", "--include"],
        vec!["api", "list", "--paginate", "--slurp", "--jq", "."],
        vec!["api", "list", "--paginate", "--slurp", "-q", "{{.id}}"],
    ] {
        let out = with_token(&server, &home, "ifp_test")
            .args(&args)
            .assert()
            .code(2)
            .get_output()
            .clone();
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn max_page_limit_stops_runaway_pagination_without_partial_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for page_no in 1..=200u64 {
        Mock::given(method("GET"))
            .and(path("/api/v1/runaway"))
            .and(query_param("page", page_no.to_string()))
            .respond_with(page(json!([page_no]), page_no, true))
            .expect(1)
            .mount(&server)
            .await;
    }
    let out = with_token(&server, &home, "ifp_test")
        .args(["api", "runaway", "--paginate"])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(out.stdout.is_empty());
    let err = stderr_text(&out);
    assert!(
        err.contains("200") || err.to_lowercase().contains("page"),
        "{err}"
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 200);
}
