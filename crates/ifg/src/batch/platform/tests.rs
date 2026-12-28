use super::*;
use serde_json::json;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn binding(server: &MockServer) -> Repo {
    Repo {
        kind: "ironforge".into(),
        identity: format!("{}/acme/forge", server.address()),
        repo_id: Some(41),
        ..Default::default()
    }
}

#[tokio::test]
async fn repository_is_bound_to_the_selected_deployment_and_numeric_id() {
    let server = MockServer::start().await;
    let client = Client::builder(server.uri()).build().unwrap();
    let repo = binding(&server);
    assert_eq!(
        endpoint(&repo, &format!("{}/tools", server.uri())),
        Err(MISMATCH)
    );
    let nested = Repo {
        identity: format!("{}/tools/acme/forge", server.address()),
        ..repo.clone()
    };
    assert_eq!(
        endpoint(&nested, &format!("{}/tools/", server.uri())),
        Ok(("acme", "forge", 41))
    );
    let unbound = Repo {
        repo_id: None,
        ..repo.clone()
    };
    assert_eq!(endpoint(&unbound, &server.uri()), Err(UNBOUND));
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/forge"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name":"forge","id":42})))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(
        repository(&client, &repo, &server.uri()).await,
        Err(MISMATCH)
    ));
}

#[tokio::test]
async fn task_version_drift_is_not_a_verified_result() {
    let server = MockServer::start().await;
    let client = Client::builder(server.uri()).build().unwrap();
    for (suffix, body) in [
        ("", json!({"id":"t","status":"done","version":6})),
        (
            "/completion-status",
            json!({"task_id":"t","task_version":5,"declared_status":"done","conditions":[]}),
        ),
        (
            "/dependencies",
            json!({"task_id":"t","dependencies":[],"graph_version":1,"blocked_by":[],"status_source":"declared"}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(format!(
                "/api/v1/repos/acme/forge/collaboration/tasks/t{suffix}"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
    }
    assert!(matches!(
        task_read(&client.collaboration("acme", "forge"), "t").await,
        Err(CHANGED)
    ));
}

#[tokio::test]
async fn group_verification_reads_every_page_and_rejects_a_repeated_cursor() {
    let server = MockServer::start().await;
    let client = Client::builder(server.uri()).build().unwrap();
    let collab = client.collaboration("acme", "forge");
    for (group, repeat) in [("stable", false), ("loop", true)] {
        let route = format!("/api/v1/repos/acme/forge/collaboration/groups/{group}");
        let page = json!({"items":[],"has_more":true,"next_cursor":"slot 2"});
        let data = json!({"id":group,"anchor_repo_id":41,"links":page});
        Mock::given(method("GET"))
            .and(path(route.clone()))
            .respond_with(ResponseTemplate::new(200).set_body_json(data))
            .expect(1)
            .mount(&server)
            .await;
        let rest = if repeat {
            page
        } else {
            json!({"items":[{"group_id":group,"target_repo":{"id":42},"task":{"id":"t","version":2},"commit":null}],"has_more":false,"next_cursor":null})
        };
        Mock::given(method("GET"))
            .and(path(format!("{route}/links")))
            .and(query_param("cursor", "slot 2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(rest))
            .expect(1)
            .mount(&server)
            .await;
        let result = links(&collab, group, 41).await;
        if repeat {
            assert_eq!(result, Err(CHANGED));
        } else {
            assert_eq!(
                result.unwrap().tasks.get(&(42, "t".into())),
                Some(&(2, None))
            );
        }
    }
}

#[test]
fn observation_time_is_volatile_but_pipeline_outcome_is_not() {
    let original = json!({"conditions":[{"evidence":[{"pipeline_id":7,"resolved_at":"a","status":"running"}]}]});
    let mut previous = original.clone();
    let mut now = original;
    now["conditions"][0]["evidence"][0]["resolved_at"] = json!("b");
    strip_observation_times(&mut previous);
    strip_observation_times(&mut now);
    assert_eq!(previous, now);
    now["conditions"][0]["evidence"][0]["status"] = json!("failed");
    assert_ne!(previous, now);
}

#[tokio::test]
async fn a_missing_dependency_page_preserves_completion_but_a_denial_drops_it() {
    let server = MockServer::start().await;
    let client = Client::builder(server.uri()).build().unwrap();
    let collab = client.collaboration("acme", "forge");
    for (id, code) in [("old", 404), ("revoked", 403)] {
        let base = format!("/api/v1/repos/acme/forge/collaboration/tasks/{id}");
        for (suffix, body) in [
            ("", json!({"id":id,"status":"done","version":4})),
            (
                "/completion-status",
                json!({"task_id":id,"declared_status":"done","task_version":4,"conditions":[],"overall":"unsatisfied"}),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(format!("{base}{suffix}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .expect(1)
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path(format!("{base}/dependencies")))
            .respond_with(
                ResponseTemplate::new(code)
                    .set_body_json(json!({"error":{"message":"unavailable"}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let read = task_read(&collab, id).await;
        if code == 403 {
            assert!(matches!(read, Err(UNAVAILABLE)));
        } else {
            let row = read.unwrap();
            assert_eq!(row.status["overall"], "unsatisfied");
            assert!(row.dependencies.is_null());
        }
    }
}
