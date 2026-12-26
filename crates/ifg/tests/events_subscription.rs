use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path, query_param, query_param_is_missing},
    Mock, MockServer, ResponseTemplate,
};

fn ifg(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test_secret")
        .env("IRONFORGE_CONFIG_DIR", home.path())
        .env("IFG_NO_INPUT", "1");
    cmd
}

#[tokio::test]
async fn cross_repo_cursors_resume_without_credentials_on_disk() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (name, id, cursor) in [("a", 1, 10), ("b", 2, 20)] {
        let repo = format!("/api/v1/repos/alice/{name}");
        let events = format!("{repo}/events");
        Mock::given(method("GET"))
            .and(path(repo))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": id})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(events.clone()))
            .and(query_param_is_missing("since"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"next_cursor":cursor,"cursor_expired":false,"retention_generation":id,"retention_deleted_through_id":0}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET")).and(path(events)).and(query_param("since", cursor.to_string())).and(query_param("generation",id.to_string())).respond_with(ResponseTemplate::new(200).set_body_json(json!({"cursor_expired":false,"retention_generation":id,"retention_deleted_through_id":0,"next_cursor":cursor+1,"events":[{"id":cursor+1,"envelope":{"repo_id":id},"type":"pull_request.review","payload":{"number":9}}]}))).expect(1).mount(&server).await;
    }
    ifg(&server, &home)
        .args([
            "events",
            "subscription",
            "create",
            "mywatch",
            "--repository",
            "alice/a",
            "--repository",
            "alice/b",
            "--kind",
            "pull_request.review",
            "--pr",
            "9",
        ])
        .assert()
        .success();
    let out = ifg(&server, &home)
        .args([
            "--jsonl",
            "events",
            "subscription",
            "run",
            "mywatch",
            "--interval",
            "1",
            "--max-events",
            "2",
        ])
        .assert()
        .success();
    let events: Vec<Value> = String::from_utf8_lossy(&out.get_output().stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["repository_id"], 1);
    assert_eq!(events[1]["repository_id"], 2);
    let file =
        std::fs::read_to_string(home.path().join("event-subscriptions/mywatch.json")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.path().join("event-subscriptions"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
    }
    assert!(!file.contains("ifp_test_secret"));
    let sub: Value = serde_json::from_str(&file).unwrap();
    assert_eq!(sub["repos"][0]["cursor"], 11);
    assert_eq!(sub["repos"][1]["cursor"], 21);
    assert_eq!(sub["repos"][0]["generation"], 1);
    assert_eq!(sub["repos"][1]["generation"], 2);
    ifg(&server, &home)
        .args(["--json", "events", "subscription", "view", "mywatch"])
        .assert()
        .success();
    ifg(&server, &home)
        .args(["events", "subscription", "delete", "mywatch"])
        .assert()
        .success();
}

#[tokio::test]
async fn reused_repository_name_stops_without_polling_or_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    std::fs::create_dir(home.path().join("event-subscriptions")).unwrap();
    std::fs::write(home.path().join("event-subscriptions/x.json"), json!({"version":1,"host":server.uri(),"kinds":[],"repos":[{"owner":"alice","name":"a","id":1,"cursor":10,"generation":0,"deleted_through":0}]}).to_string()).unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":2})))
        .expect(1)
        .mount(&server)
        .await;
    let output = ifg(&server, &home)
        .args(["--jsonl", "events", "subscription", "run", "x"])
        .assert()
        .failure();
    assert!(output.get_output().stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.get_output().stderr).contains("identity changed"));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn events_wait_deadline_bounds_state_recheck_after_event() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use wiremock::{Request, Respond};
    struct PrState(AtomicUsize);
    impl Respond for PrState {
        fn respond(&self, _: &Request) -> ResponseTemplate {
            let template = ResponseTemplate::new(200).set_body_json(json!({"state":"open"}));
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                template
            } else {
                template.set_delay(Duration::from_secs(30))
            }
        }
    }
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/a/pulls/5"))
        .respond_with(PrState(AtomicUsize::new(0)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/a/events"))
        .and(query_param_is_missing("since"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"next_cursor":10})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/a/events"))
        .and(query_param("since", "10"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"events":[{"id":11}],"next_cursor":11,"cursor_expired":false}),
            ),
        )
        .mount(&server)
        .await;
    let started = Instant::now();
    let result = ifg(&server, &home)
        .args([
            "-R",
            "alice/a",
            "events",
            "wait",
            "--pr",
            "5",
            "--timeout",
            "1",
        ])
        .assert()
        .code(1);
    assert!(String::from_utf8_lossy(&result.get_output().stderr).contains("timed out"));
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[tokio::test]
async fn transient_disconnect_retries_the_saved_cursor() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::{Request, Respond};
    struct Disconnect(AtomicUsize);
    impl Respond for Disconnect {
        fn respond(&self, _: &Request) -> ResponseTemplate {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(503)
            } else {
                ResponseTemplate::new(200).set_body_json(json!({"cursor_expired":false,"retention_generation":0,"retention_deleted_through_id":0,"next_cursor":11,"events":[{"id":11,"type":"push","envelope":{"repo_id":1}},{"id":11,"type":"push","envelope":{"repo_id":1}}]}))
            }
        }
    }
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    std::fs::create_dir(home.path().join("event-subscriptions")).unwrap();
    std::fs::write(home.path().join("event-subscriptions/x.json"), json!({"version":1,"host":server.uri(),"kinds":[],"repos":[{"owner":"alice","name":"a","id":1,"cursor":10,"generation":0,"deleted_through":0}]}).to_string()).unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/a/events"))
        .and(query_param("since", "10"))
        .respond_with(Disconnect(AtomicUsize::new(0)))
        .expect(2)
        .mount(&server)
        .await;
    let result = ifg(&server, &home)
        .args([
            "--jsonl",
            "events",
            "subscription",
            "run",
            "x",
            "--interval",
            "1",
            "--max-events",
            "1",
        ])
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&result.get_output().stdout)
            .lines()
            .count(),
        1
    );
}

#[tokio::test]
async fn revoked_access_stops_with_auth_exit_and_does_not_advance_cursor() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    std::fs::create_dir(home.path().join("event-subscriptions")).unwrap();
    let path_to_sub = home.path().join("event-subscriptions/x.json");
    let original = json!({"version":1,"host":server.uri(),"kinds":[],"repos":[{"owner":"alice","name":"a","id":1,"cursor":10,"generation":0,"deleted_through":0}]}).to_string();
    std::fs::write(&path_to_sub, &original).unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/a"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&server)
        .await;
    let output = ifg(&server, &home)
        .args(["events", "subscription", "run", "x"])
        .assert()
        .code(4);
    assert!(String::from_utf8_lossy(&output.get_output().stderr).contains("revoked"));
    assert_eq!(std::fs::read_to_string(path_to_sub).unwrap(), original);
}

#[tokio::test]
async fn expired_subscription_cursor_stops_without_advancing() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    std::fs::create_dir(home.path().join("event-subscriptions")).unwrap();
    let sub_path = home.path().join("event-subscriptions/x.json");
    let saved = json!({"version":1,"host":server.uri(),"kinds":[],"repos":[{"owner":"alice","name":"a","id":1,"cursor":10,"generation":0,"deleted_through":0}]}).to_string();
    std::fs::write(&sub_path, &saved).unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1})))
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/repos/alice/a/events")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"cursor_expired":true,"next_cursor":11,"events":[{"id":11,"envelope":{"repo_id":1}}]}))).expect(1).mount(&server).await;
    let output = ifg(&server, &home)
        .args(["--jsonl", "events", "subscription", "run", "x"])
        .assert()
        .failure();
    assert!(output.get_output().stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.get_output().stderr).contains("expired"));
    assert_eq!(std::fs::read_to_string(sub_path).unwrap(), saved);
}

#[tokio::test]
async fn generation_aware_subscription_refuses_a_server_that_ignores_it() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    std::fs::create_dir(home.path().join("event-subscriptions")).unwrap();
    let sub_path = home.path().join("event-subscriptions/x.json");
    let saved = json!({"version":1,"host":server.uri(),"kinds":[],"repos":[{"owner":"alice","name":"a","id":1,"cursor":10,"generation":2,"deleted_through":0}]}).to_string();
    std::fs::write(&sub_path, &saved).unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1})))
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/repos/alice/a/events")).and(query_param("generation","2")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"cursor_expired":false,"next_cursor":11,"events":[{"id":11,"envelope":{"repo_id":1}}]}))).expect(1).mount(&server).await;
    let output = ifg(&server, &home)
        .args(["--jsonl", "events", "subscription", "run", "x"])
        .assert()
        .failure();
    assert!(output.get_output().stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.get_output().stderr).contains("generation"));
    assert_eq!(std::fs::read_to_string(sub_path).unwrap(), saved);
}

#[tokio::test]
async fn legacy_subscription_cannot_resume_without_a_generation() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    std::fs::create_dir(home.path().join("event-subscriptions")).unwrap();
    std::fs::write(home.path().join("event-subscriptions/x.json"), json!({"version":1,"host":server.uri(),"kinds":[],"repos":[{"owner":"alice","name":"a","id":1,"cursor":10}]}).to_string()).unwrap();
    let result = ifg(&server, &home)
        .args(["events", "subscription", "run", "x"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&result.get_output().stderr)
        .contains("lacks retention generations"));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn old_server_cannot_create_a_generation_safe_subscription() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/a/events"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"next_cursor":0,"cursor_expired":false})),
        )
        .mount(&server)
        .await;
    let output = ifg(&server, &home)
        .args([
            "events",
            "subscription",
            "create",
            "x",
            "--repository",
            "alice/a",
        ])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&output.get_output().stderr).contains("retention generations"));
    assert!(!home.path().join("event-subscriptions/x.json").exists());
}

#[tokio::test]
async fn consumed_cleanup_advances_generation_and_continues() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    std::fs::create_dir(home.path().join("event-subscriptions")).unwrap();
    let sub_path = home.path().join("event-subscriptions/x.json");
    std::fs::write(&sub_path, json!({"version":1,"host":server.uri(),"kinds":[],"repos":[{"owner":"alice","name":"a","id":1,"cursor":10,"generation":2,"deleted_through":5}]}).to_string()).unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1})))
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/repos/alice/a/events")).and(query_param("generation","2")).and(query_param("deleted_through","5")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"cursor_expired":false,"retention_generation":3,"retention_deleted_through_id":8,"next_cursor":11,"events":[{"id":11,"type":"push","envelope":{"repo_id":1}}]}))).expect(1).mount(&server).await;
    let result = ifg(&server, &home)
        .args([
            "--jsonl",
            "events",
            "subscription",
            "run",
            "x",
            "--interval",
            "1",
            "--max-events",
            "1",
        ])
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&result.get_output().stdout)
            .lines()
            .count(),
        1
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(sub_path).unwrap()).unwrap();
    assert_eq!(saved["repos"][0]["generation"], 3);
    assert_eq!(saved["repos"][0]["deleted_through"], 8);
    assert_eq!(saved["repos"][0]["cursor"], 11);
}
