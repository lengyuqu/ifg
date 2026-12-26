//! Selection and ordering happen before limits. Unmodified raw fields survive.
use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path, query_param},
    Mock, MockServer, ResponseTemplate,
};

fn local_cli(dir: &TempDir) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .current_dir(dir.path())
        .env("IRONFORGE_CONFIG_DIR", dir.path())
        .env_remove("IRONFORGE_URL")
        .env_remove("IRONFORGE_PAT")
        .arg("--no-input");
    command
}

#[test]
fn alias_import_accepts_yaml_and_round_trips_the_json_alias_list() {
    let first = TempDir::new().unwrap();
    let second = TempDir::new().unwrap();
    std::fs::write(
        first.path().join("aliases.yml"),
        "# comment\nkeep: ci list\nshow: |-\n  alias\n  list\nremove: 'alias delete keep'\n",
    )
    .unwrap();
    let imported = local_cli(&first)
        .args(["alias", "import", "aliases.yml", "--json"])
        .assert()
        .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&imported.get_output().stdout).unwrap(),
        json!({"imported": 3, "replaced": 0})
    );
    let aliases = local_cli(&first)
        .args(["show", "--json"])
        .assert()
        .success();
    let export = &aliases.get_output().stdout;
    assert_eq!(
        serde_json::from_slice::<Value>(export).unwrap(),
        json!({"keep": "ci list", "show": "alias\nlist", "remove": "alias delete keep"})
    );
    local_cli(&second)
        .args(["alias", "import", "-"])
        .write_stdin(export.clone())
        .assert()
        .success();
    local_cli(&second)
        .args(["alias", "list", "--json"])
        .assert()
        .stdout(export.clone());
}

#[test]
fn alias_import_validates_the_whole_batch_before_writing() {
    let config = TempDir::new().unwrap();
    local_cli(&config)
        .args(["alias", "set", "keep", "pr list"])
        .assert()
        .success();
    let old = std::fs::read(config.path().join("hosts.toml")).unwrap();
    for source in [
        "new: issue list\nkeep: ci list\n",
        "new: ci list\nnew: pr list\n",
        "{\"new\":\"ci list\",\"new\":\"pr list\"}",
        "new: issue list\nci: issue list\n",
        "new: issue list\nbad: '!echo private-marker'\n",
        "new: issue list\nbad: [issue, list]\n",
        "new: issue list\nbad: null\n",
        "new: issue list\n---\nmore: ci list\n",
        "new: !include private-marker\n",
        "new: \"issue list\\0private-marker\"\n",
    ] {
        let refused = local_cli(&config)
            .args(["alias", "import", "-"])
            .write_stdin(source)
            .assert()
            .failure()
            .stdout("");
        assert!(!String::from_utf8_lossy(&refused.get_output().stderr).contains("private-marker"));
        assert_eq!(
            std::fs::read(config.path().join("hosts.toml")).unwrap(),
            old
        );
    }
    let imported = local_cli(&config)
        .args(["alias", "import", "-", "--clobber", "--json"])
        .write_stdin("new: issue list\nkeep: ci list\n")
        .assert()
        .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&imported.get_output().stdout).unwrap(),
        json!({"imported": 2, "replaced": 1})
    );
}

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
async fn debug_retry_checks_capability_and_uses_only_debug_routes() {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let base = "/api/v1/repos/alice/demo/pipelines/7";
    Mock::given(method("GET"))
        .and(path(base))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "capabilities": {"retry_debug_v1": true},
            "pipeline": {"id": 7, "repo_id": 1, "trigger_type": "push", "ref_name": "main", "status": "failed"},
            "stages": [{"stage": {"id": 9, "pipeline_id": 7, "name":"test", "stage_order": 0, "status":"failed"}, "jobs": [
                {"id": 11, "stage_id": 9, "name": "bad", "status": "failed"},
                {"id": 12, "stage_id": 9, "name": "good", "status": "success"}
            ]}],
        })))
        .expect(4)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{base}/retry-debug")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 8, "debug": true})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{base}/jobs/11/rerun-debug")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"job_id": 11, "debug": true})),
        )
        .expect(2)
        .mount(&server)
        .await;
    for selection in [vec![], vec!["--job", "bad"], vec!["--failed"]] {
        cli(&server, &dir)
            .args(["ci", "retry", "7", "--debug"])
            .args(selection)
            .assert()
            .success();
    }
    cli(&server, &dir)
        .args(["ci", "retry", "7", "--debug", "--job", "good"])
        .assert()
        .failure()
        .stdout("");
    assert_eq!(server.received_requests().await.unwrap().len(), 7);
}

#[tokio::test]
async fn debug_retry_requires_an_explicit_acknowledgement() {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let base = "/api/v1/repos/alice/demo/pipelines/7";
    Mock::given(method("GET"))
        .and(path(base))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "capabilities": {"retry_debug_v1": true},
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{base}/retry-debug")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 8})))
        .expect(1)
        .mount(&server)
        .await;
    cli(&server, &dir)
        .args(["ci", "retry", "7", "--debug"])
        .assert()
        .code(1)
        .stdout("");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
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
