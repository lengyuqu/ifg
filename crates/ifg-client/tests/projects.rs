//! ifg-client project endpoints: paths, query strings, bodies, raw/typed twins
//! and error parsing.

use std::time::Duration;

use ifg_client::{
    AddProjectItem, Client, ListProjectItemsOptions, ListProjectsOptions, Secret,
    UpdateProjectItemOptions, UpdateProjectOptions,
};
use serde_json::{json, Value};
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client_for(server: &MockServer) -> Client {
    Client::builder(server.uri())
        .token(Secret::new("ifp_testtoken"))
        .timeout(Duration::from_secs(5))
        .max_retries(0)
        .build()
        .unwrap()
}

fn project(id: i64) -> Value {
    json!({
        "id": id,
        "owner_id": 7,
        "name": "Roadmap",
        "description": "cross repo",
        "state": "open",
        "version": 2,
        "created_at": "2026-12-24T00:00:00Z",
        "updated_at": "2026-12-24T00:00:00Z",
        "item_count": 3,
        "status_counts": {"todo": 1, "in_progress": 1, "done": 1}
    })
}

fn item(id: i64) -> Value {
    json!({
        "id": id,
        "project_id": 5,
        "source_repo_id": 11,
        "repo_owner": "alice",
        "repo_name": "alpha",
        "object_type": "issue",
        "object_id": 101,
        "number": 1,
        "title": "First issue",
        "object_state": "open",
        "status": "todo",
        "note": null,
        "version": 1,
        "created_by": 7,
        "created_at": "2026-12-24T00:00:00Z",
        "updated_at": "2026-12-24T00:00:00Z"
    })
}

#[tokio::test]
async fn list_and_view_keep_raw_fields_and_parse_typed_twins() {
    let server = MockServer::start().await;
    let mut listed = project(5);
    listed["unknown_field"] = json!("kept");
    Mock::given(method("GET"))
        .and(path("/api/v1/projects"))
        .and(query_param("state", "open"))
        .and(query_param("page", "2"))
        .and(query_param("per_page", "5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [listed],
            "pagination": {
                "page": 2, "per_page": 5, "total": 6, "total_pages": 2,
                "has_next": false, "has_prev": true
            }
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5)))
        .expect(2)
        .mount(&server)
        .await;

    let client = client_for(&server);
    let opts = ListProjectsOptions {
        search: None,
        state: Some("open".into()),
        page: Some(2),
        per_page: Some(5),
    };
    let raw = client.projects().list_raw(&opts).await.unwrap();
    assert_eq!(raw["data"][0]["unknown_field"], "kept");
    let typed = client.projects().list(&opts).await.unwrap();
    assert_eq!(typed.pagination.total, 6);
    assert_eq!(typed.data[0].name, "Roadmap");
    assert_eq!(typed.data[0].status_counts.in_progress, 1);

    let raw = client.projects().get_raw(5).await.unwrap();
    assert_eq!(raw["version"], 2);
    let typed = client.projects().get(5).await.unwrap();
    assert_eq!(typed.id, 5);
    assert_eq!(typed.item_count, 3);
}

#[tokio::test]
async fn project_and_item_writes_send_expected_bodies_and_queries() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects"))
        .and(body_json(json!({"name": "Roadmap", "description": "plan"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(project(5)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/projects/5"))
        .and(body_json(
            json!({"description": null, "expected_version": 2}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/5/close"))
        .and(body_json(json!({"expected_version": 2})))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/5/reopen"))
        .and(body_json(json!({"expected_version": 3})))
        .respond_with(ResponseTemplate::new(200).set_body_json(project(5)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/5/items"))
        .and(body_json(json!({
            "repo": "alice/alpha",
            "type": "issue",
            "number": 1,
            "status": "in_progress",
            "note": "poke"
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(item(9)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/projects/5/items/9"))
        .and(body_json(
            json!({"status": "done", "note": null, "expected_version": 1}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(item(9)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/projects/5/items/9"))
        .and(query_param("expected_version", "4"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let client = client_for(&server);
    let projects = client.projects();
    projects.create("Roadmap", Some("plan")).await.unwrap();
    projects
        .update(
            5,
            &UpdateProjectOptions {
                name: None,
                description: Some(None),
                expected_version: 2,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    projects.close(5, 2).await.unwrap();
    projects.reopen(5, 3).await.unwrap();
    let added = projects
        .add_item(
            5,
            &AddProjectItem {
                repo: "alice/alpha".into(),
                object_type: "issue".into(),
                number: 1,
                status: Some("in_progress".into()),
                note: Some("poke".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(added.id, 9);
    projects
        .update_item(
            5,
            9,
            &UpdateProjectItemOptions {
                status: Some("done".into()),
                note: Some(None),
                expected_version: 1,
            },
        )
        .await
        .unwrap();
    projects.remove_item(5, 9, 4).await.unwrap();
}

#[tokio::test]
async fn item_list_encodes_filters_and_pagination() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5/items"))
        .and(query_param("status", "in_progress"))
        .and(query_param("type", "pr"))
        .and(query_param("repo", "alice/alpha"))
        .and(query_param("page", "3"))
        .and(query_param("per_page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [item(9)],
            "pagination": {
                "page": 3, "per_page": 2, "total": 5, "total_pages": 3,
                "has_next": false, "has_prev": true
            },
            "item_count": 7,
            "status_counts": {"todo": 2, "in_progress": 3, "done": 2}
        })))
        .expect(2)
        .mount(&server)
        .await;

    let client = client_for(&server);
    let opts = ListProjectItemsOptions {
        status: Some("in_progress".into()),
        object_type: Some("pr".into()),
        repo: Some("alice/alpha".into()),
        page: Some(3),
        per_page: Some(2),
        ..Default::default()
    };
    let raw = client.projects().items_raw(5, &opts).await.unwrap();
    assert_eq!(raw["item_count"], 7);
    let page = client.projects().items(5, &opts).await.unwrap();
    assert_eq!(page.data.len(), 1);
    assert_eq!(page.item_count, 7);
    assert_eq!(page.status_counts.done, 2);
}

#[tokio::test]
async fn version_conflicts_surface_code_reason_and_current_version() {
    let server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/projects/5/items/9"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "error": {
                "code": "VERSION_CONFLICT",
                "message": "the object was modified; re-read it and retry (current version: 4)",
                "reason": "version_conflict",
                "hint": "re-read the project or item and retry with the current version",
                "details": {"current_version": 4}
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server);
    let error = client
        .projects()
        .update_item(
            5,
            9,
            &UpdateProjectItemOptions {
                status: Some("done".into()),
                note: None,
                expected_version: 1,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(409));
    assert_eq!(error.code(), Some("VERSION_CONFLICT"));
    assert_eq!(error.reason(), Some("version_conflict"));
    assert!(error.hint().unwrap().contains("retry"));
    let ifg_client::Error::Api { details, .. } = &error else {
        panic!("expected API error, got {error:?}");
    };
    assert_eq!(details.as_deref().unwrap()["current_version"], 4);
}

#[tokio::test]
async fn old_servers_refuse_new_settings_and_query_before_accessing_target_routes() {
    for response in [
        ResponseTemplate::new(200).set_body_json(json!({"project_planning":true})),
        ResponseTemplate::new(404),
        ResponseTemplate::new(200).set_body_string("<!doctype html><title>IronForge</title>"),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/projects/capabilities/organization"))
            .respond_with(response)
            .expect(2)
            .mount(&server)
            .await;
        let client = client_for(&server);
        let projects = client.projects();
        let update = projects
            .update(
                5,
                &UpdateProjectOptions {
                    name: Some("Would otherwise update".into()),
                    visibility: Some("private".into()),
                    readme: Some(None),
                    expected_version: 2,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(update.to_string().contains("upgrade IronForge"));
        let query_result = projects
            .items(
                5,
                &ListProjectItemsOptions {
                    query: Some(r#"is:issue label:"needs review""#.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(query_result.to_string().contains("upgrade IronForge"));
        let requests = server.received_requests().await.unwrap();
        assert!(requests
            .iter()
            .all(|request| request.url.path().ends_with("/capabilities/organization")));
    }
}

#[tokio::test]
async fn name_lookup_stops_on_a_repeated_project_before_requesting_more_pages() {
    let server = MockServer::start().await;
    for page in 1..=2 {
        Mock::given(method("GET")).and(path("/api/v1/projects"))
            .and(query_param("page",page.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data":[project(1)],
                "pagination":{"page":page,"per_page":1,"total":3,"total_pages":3,"has_next":true,"has_prev":page>1}
            }))).expect(1).mount(&server).await;
    }
    let err = client_for(&server)
        .projects()
        .list_all(None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("retry the lookup"));
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn older_server_keeps_implicit_and_queries_and_rejects_new_project_features() {
    use ifg_client::PlanningCollection;

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/capabilities/organization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "project_item_query": true,
            "project_planning": true
        })))
        .expect(6)
        .mount(&server)
        .await;
    let legacy = r#"is:issue label:"use OR and field:quotes" archived:false"#;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5/items"))
        .and(query_param("query", legacy))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": [] })))
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server);
    let projects = client.projects();
    let opts = |query: &str| ListProjectItemsOptions {
        query: Some(query.into()),
        ..Default::default()
    };
    projects.items_raw(5, &opts(legacy)).await.unwrap();
    for enhanced in [
        "is:issue OR is:pr",
        "is:issue AND is:open",
        "-status:done",
        "field:estimate:>=2",
    ] {
        let error = projects.items_raw(5, &opts(enhanced)).await.unwrap_err();
        assert!(error.to_string().contains("upgrade IronForge"), "{error}");
    }
    let error = projects
        .create_planning_definition(
            5,
            PlanningCollection::Fields,
            &json!({"key": "estimate", "kind": "number"}),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("number project fields"),
        "{error}"
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 7);
}

#[tokio::test]
async fn negotiated_query_keeps_operators_and_decimal_digits_in_the_request() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/capabilities/organization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "project_item_query": true,
            "project_item_boolean_query": true
        })))
        .expect(1)
        .mount(&server)
        .await;
    let query = "field:estimate:>=9007199254740993.000000001 OR -status:done";
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/5/items"))
        .and(query_param("query", query))
        .and(query_param("archived", "false"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": [] })))
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server);
    client
        .projects()
        .items_raw(
            5,
            &ListProjectItemsOptions {
                query: Some(query.into()),
                archived: Some(false),
                page: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}
