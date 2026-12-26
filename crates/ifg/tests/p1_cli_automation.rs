//! Selection and ordering happen before limits. Unmodified raw fields survive.
use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path, query_param},
    Mock, MockServer, ResponseTemplate,
};

fn cli(server: &MockServer, dir: &TempDir) -> Command {
    let mut c = Command::cargo_bin("ifg").unwrap();
    c.current_dir(dir.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("IRONFORGE_CONFIG_DIR", dir.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["--no-input", "-R", "alice/demo", "--json"]);
    c
}

#[tokio::test]
async fn label_filters_names_and_descriptions_across_all_pages_before_limit() {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    for (page, name, description) in [(1, "fix-z", ""), (2, "alpha", "Fix this")] {
        Mock::given(method("GET")).and(path("/api/v1/repos/alice/demo/labels")).and(query_param("page",page.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
              "data":[{"name":name,"id":page,"repo_id":1,"description":description,"extra":true}],
              "pagination":{"page":page,"per_page":1,"total":2,"total_pages":2,"has_next":page==1,"has_prev":page>1}
            }))).expect(1).mount(&server).await;
    }
    let a = cli(&server, &dir)
        .args([
            "label", "list", "--search", "FIX", "--sort", "name", "--order", "asc", "--limit", "1",
        ])
        .assert()
        .success();
    let result: Vec<Value> = serde_json::from_slice(&a.get_output().stdout).unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0]["name"], "alpha");
    assert_eq!(result[0]["extra"], true);
}

#[tokio::test]
async fn cache_filters_inclusive_bytes_and_instant_before_sorting_and_limiting() {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let make = |id, size, time: &str| json!({"id":id,"size":size,"refs":["refs/heads/main"],"last_accessed_at":time});
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/actions/caches"))
        .and(query_param("inventory", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"inventory_version":2,"repo_id":1,"entries":[
              make(4,10,"2026-12-26T03:00:00+08:00"),make(3,20,"2026-12-26T00:00:01Z"),
              make(2,20,"2026-12-26T01:00:01+01:00"),make(1,99,"2026-12-26T10:00:00Z"),
              make(5,30,"2026-12-26T00:00:00Z")
            ]}),
        ))
        .expect(2)
        .mount(&server)
        .await;
    for (sort, expected) in [("last_accessed_at", 2), ("size_in_bytes", 5)] {
        let result = cli(&server, &dir)
            .args([
                "cache",
                "list",
                "--ref",
                "main",
                "--last-accessed",
                ">=2026-12-26",
                "--min-size",
                "20",
                "--max-size",
                "30",
                "--sort",
                sort,
                "--order",
                "desc",
                "--limit",
                "1",
            ])
            .assert()
            .success();
        let rows: Vec<Value> = serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], expected);
        assert_eq!(rows[0]["ref_scope"], "exclusive");
    }
    cli(&server, &dir)
        .args(["cache", "list", "--min-size", "3", "--max-size", "2"])
        .assert()
        .code(2);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}
