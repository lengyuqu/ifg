//! Client tests for the collaboration template/group/health/search helpers
//! and the MCP server manifest registry endpoints.

use ifg_client::{Client, McpDiscoveryQuery, Secret, SessionCredentials};
use serde_json::json;
use wiremock::{
    matchers::{body_json, header, method, path, query_param},
    Mock, MockServer, ResponseTemplate,
};

fn client(server: &MockServer) -> Client {
    Client::builder(server.uri())
        .token(Secret::new("ifp_test"))
        .build()
        .unwrap()
}

fn session() -> SessionCredentials {
    SessionCredentials::new("sid", Secret::new("ssecret"))
}

#[tokio::test]
async fn template_helpers_encode_queries_bodies_and_sessions() {
    let server = MockServer::start().await;
    let client = client(&server);
    let collab = client.collaboration("alice", "demo");

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/collaboration/templates"))
        .and(query_param("limit", "10"))
        .and(query_param("cursor", "abc"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"items": [], "next_cursor": null})),
        )
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        collab.list_templates(Some(10), Some("abc")).await.unwrap(),
        json!({"items": [], "next_cursor": null})
    );

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/collaboration/templates/t1"))
        .and(query_param("version", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "t1"})))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        collab.get_template("t1", Some(1)).await.unwrap(),
        json!({"id": "t1"})
    );

    let create = json!({"client_template_id": "k1", "name": "Bugfix", "title_pattern": "Fix {x}", "goal": "g"});
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/collaboration/templates"))
        .and(body_json(create.clone()))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "t1"})))
        .expect(1)
        .mount(&server)
        .await;
    collab.create_template(&create).await.unwrap();

    let version = json!({"client_version_id": "k2", "expected_version": 1, "title_pattern": "Fix {x} now", "goal": "g2"});
    Mock::given(method("POST"))
        .and(path(
            "/api/v1/repos/alice/demo/collaboration/templates/t1/versions",
        ))
        .and(body_json(version.clone()))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"latest_version": 2})))
        .expect(1)
        .mount(&server)
        .await;
    collab.new_template_version("t1", &version).await.unwrap();

    let from =
        json!({"client_task_id": "k3", "template_id": "t1", "version": 1, "params": {"x": "y"}});
    Mock::given(method("POST"))
        .and(path(
            "/api/v1/repos/alice/demo/collaboration/tasks/from-template",
        ))
        .and(header("x-ironforge-session", "sid"))
        .and(header("x-ironforge-session-secret", "ssecret"))
        .and(body_json(from.clone()))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"task": {"id": "task1"}})))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        collab
            .create_task_from_template(&from, &session())
            .await
            .unwrap(),
        json!({"task": {"id": "task1"}})
    );

    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/demo/collaboration/tasks/task1/template",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"template_version": 1})))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        collab.task_template("task1").await.unwrap(),
        json!({"template_version": 1})
    );
}

#[tokio::test]
async fn group_helpers_cover_reads_and_writes_with_optional_session() {
    let server = MockServer::start().await;
    let client = client(&server);
    let collab = client.collaboration("alice", "demo");

    let create = json!({"client_request_id": "g1", "title": "grp", "description": "d"});
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/collaboration/groups"))
        .and(body_json(create.clone()))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "g"})))
        .expect(1)
        .mount(&server)
        .await;
    collab.create_group(&create, None).await.unwrap();

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/collaboration/groups/g"))
        .and(query_param("limit", "5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "g", "links": {}})))
        .expect(1)
        .mount(&server)
        .await;
    collab.get_group("g", Some(5)).await.unwrap();

    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/demo/collaboration/groups/g/links",
        ))
        .and(query_param("limit", "2"))
        .and(query_param("cursor", "c1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
        .expect(1)
        .mount(&server)
        .await;
    collab.group_links("g", Some(2), Some("c1")).await.unwrap();

    let add = json!({"client_request_id": "l1", "target_repo_id": 7, "target_task_id": "t", "commit_sha": null, "expected_group_version": 1});
    Mock::given(method("POST"))
        .and(path(
            "/api/v1/repos/alice/demo/collaboration/groups/g/links",
        ))
        .and(header("x-ironforge-session", "sid"))
        .and(body_json(add.clone()))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "l1"})))
        .expect(1)
        .mount(&server)
        .await;
    collab
        .add_group_link("g", &add, Some(&session()))
        .await
        .unwrap();

    let remove = json!({"client_request_id": "r1", "expected_group_version": 2});
    Mock::given(method("DELETE"))
        .and(path(
            "/api/v1/repos/alice/demo/collaboration/groups/g/links/l1",
        ))
        .and(body_json(remove.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "l1"})))
        .expect(1)
        .mount(&server)
        .await;
    collab
        .remove_group_link("g", "l1", &remove, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn health_and_search_helpers_encode_filters() {
    let server = MockServer::start().await;
    let client = client(&server);
    let collab = client.collaboration("alice", "demo");

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/collaboration/health"))
        .and(query_param("from", "2026-01-01T00:00:00Z"))
        .and(query_param("to", "2026-01-08T00:00:00Z"))
        .and(query_param("metrics", "blocked_tasks,open_questions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"metrics": []})))
        .expect(1)
        .mount(&server)
        .await;
    collab
        .health(
            Some("2026-01-01T00:00:00Z"),
            Some("2026-01-08T00:00:00Z"),
            Some("blocked_tasks,open_questions"),
        )
        .await
        .unwrap();

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/collaboration/health/tasks"))
        .and(query_param("metric", "blocked_at_to"))
        .and(query_param("limit", "10"))
        .and(query_param("cursor", "cur"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
        .expect(1)
        .mount(&server)
        .await;
    collab
        .health_tasks("blocked_at_to", None, None, Some(10), Some("cur"))
        .await
        .unwrap();

    Mock::given(method("POST"))
        .and(path(
            "/api/v1/repos/alice/demo/collaboration/health/baseline",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"observed_at": "x"})))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        collab.health_baseline().await.unwrap(),
        json!({"observed_at": "x"})
    );

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/collaboration/search"))
        .and(query_param("kind", "message"))
        .and(query_param("q", "a+b c"))
        .and(query_param("limit", "3"))
        .and(query_param("cursor", "next"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
        .expect(1)
        .mount(&server)
        .await;
    collab
        .search("message", "a+b c", Some(3), Some("next"))
        .await
        .unwrap();
}

#[tokio::test]
async fn mcp_registry_helpers_cover_discovery_repo_reads_and_publish() {
    let server = MockServer::start().await;
    let client = client(&server);
    let registry = client.mcp_registry();

    Mock::given(method("GET"))
        .and(path("/api/v1/mcp-servers"))
        .and(query_param("q", "weather"))
        .and(query_param("owner", "alice"))
        .and(query_param("repo", "demo repo"))
        .and(query_param("limit", "5"))
        .and(query_param("cursor", "c0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"entries": []})))
        .expect(1)
        .mount(&server)
        .await;
    let query = McpDiscoveryQuery {
        q: Some("weather"),
        owner: Some("alice"),
        repo: Some("demo repo"),
        limit: Some(5),
        cursor: Some("c0"),
    };
    assert_eq!(
        registry.discover(&query).await.unwrap(),
        json!({"entries": []})
    );

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/mcp-servers"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"servers": []})))
        .expect(1)
        .mount(&server)
        .await;
    registry.list("alice", "demo").await.unwrap();

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/mcp-servers/io.acme/weather"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "io.acme/weather"})))
        .expect(1)
        .mount(&server)
        .await;
    registry
        .get("alice", "demo", "io.acme/weather")
        .await
        .unwrap();

    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/demo/mcp-servers/io.acme/weather/resolve",
        ))
        .and(query_param("constraint", "^1.2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"version": "1.2.3"})))
        .expect(1)
        .mount(&server)
        .await;
    registry
        .resolve("alice", "demo", "io.acme/weather", Some("^1.2"))
        .await
        .unwrap();

    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/demo/mcp-servers/io.acme/weather/versions/1.2.3",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"digest": "sha256:x"})))
        .expect(1)
        .mount(&server)
        .await;
    registry
        .version("alice", "demo", "io.acme/weather", "1.2.3")
        .await
        .unwrap();

    let manifest = json!({"name": "io.acme/weather", "version": "1.2.3", "description": "weather", "remotes": [{"type": "streamable-http", "url": "https://mcp.acme.example/weather"}]});
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/mcp-servers"))
        .and(body_json(json!({"server": manifest.clone()})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"existing": false})))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        registry.publish("alice", "demo", &manifest).await.unwrap(),
        json!({"existing": false})
    );
}

#[tokio::test]
async fn mcp_registry_rejects_invalid_names_before_any_request() {
    let server = MockServer::start().await;
    let client = client(&server);
    let registry = client.mcp_registry();
    for bad in ["", "noslash", "/server", "ns/", "a/b/c", "a /b", "a\n/b"] {
        let error = registry.get("alice", "demo", bad).await.unwrap_err();
        assert!(
            error.to_string().contains("invalid MCP server name"),
            "{bad:?}: {error}"
        );
    }
    assert_eq!(
        ifg_client::split_server_name("ns/server").unwrap(),
        ("ns", "server")
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    // The discovery query never emits empty owner/repo filters.
    assert_eq!(McpDiscoveryQuery::default().to_query_string(), "");
    let only_owner = McpDiscoveryQuery {
        owner: Some("alice"),
        ..Default::default()
    };
    assert_eq!(only_owner.to_query_string(), "owner=alice");
}
