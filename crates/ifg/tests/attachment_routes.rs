//! A PR number, an issue number, and a comment ID can be identical.
use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

fn cli(s: &MockServer, t: &TempDir) -> Command {
    let mut c = Command::cargo_bin("ifg").unwrap();
    c.env("IRONFORGE_URL", s.uri())
        .env("IRONFORGE_CONFIG_DIR", t.path())
        .env("IRONFORGE_PAT", "ifp_test")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .current_dir(t.path())
        .args(["--no-input", "-R", "qa/demo", "--json"]);
    c
}

#[tokio::test]
async fn review_comment_round_trip_uses_the_comment_id_only() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let base = "/api/v1/repos/qa/demo/pulls/comments/7/assets";
    let asset = json!({"id":9,"name":"note.txt","size":3,"extra":"retained"});
    Mock::given(method("GET"))
        .and(path(base))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([asset])))
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(base))
        .respond_with(ResponseTemplate::new(201).set_body_json(asset.clone()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{base}/9")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"abc".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    std::fs::write(home.path().join("note.txt"), "abc").unwrap();
    for (args, want) in [
        (vec!["upload", "7", "note.txt"], asset.clone()),
        (vec!["list", "7"], json!([asset])),
        (vec!["view", "7", "9"], asset),
    ] {
        let out = cli(&server, &home)
            .args(["pr", "attachment"])
            .args(args)
            .arg("--comment")
            .assert()
            .success();
        assert_eq!(
            serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap(),
            want
        );
    }
    cli(&server, &home)
        .args([
            "pr",
            "attachment",
            "download",
            "7",
            "9",
            "--comment",
            "--output",
            "copy.txt",
        ])
        .assert()
        .success();
    assert_eq!(std::fs::read(home.path().join("copy.txt")).unwrap(), b"abc");
}

#[tokio::test]
async fn delete_confirms_and_never_falls_back_to_another_namespace() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (kind, comment, segment) in [
        ("pr", true, "pulls/comments"),
        ("pr", false, "pulls"),
        ("issue", true, "issues/comments"),
        ("issue", false, "issues"),
    ] {
        let mut args = vec![kind, "attachment", "delete", "7", "9"];
        if comment {
            args.push("--comment");
        }
        let refused = cli(&server, &home).args(&args).assert().code(2);
        assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains("--yes"));
        Mock::given(method("DELETE"))
            .and(path(format!("/api/v1/repos/qa/demo/{segment}/7/assets/9")))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let out = cli(&server, &home)
            .args(args)
            .arg("--yes")
            .assert()
            .success();
        assert_eq!(
            serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap(),
            json!({"deleted":true,"id":9})
        );
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}

#[tokio::test]
async fn missing_review_route_does_not_retry_on_the_pr() {
    let s = MockServer::start().await;
    let t = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/qa/demo/pulls/comments/7/assets"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&s)
        .await;
    cli(&s, &t)
        .args(["pr", "attachment", "list", "7", "--comment"])
        .assert()
        .code(8);
    assert_eq!(s.received_requests().await.unwrap().len(), 1);
}
