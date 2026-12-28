use assert_cmd::Command;
use serde_json::json;
use tempfile::TempDir;
use wiremock::{
    matchers::{body_json, method, path},
    Mock, MockServer, ResponseTemplate,
};

fn command(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_fixture")
        .env("XDG_CONFIG_HOME", home.path())
        .current_dir(home.path())
        .arg("--no-input");
    cmd
}

#[tokio::test]
async fn newer_governance_writes_are_refused_on_older_servers() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":1,"owner_id":2,"name":"r","is_private":false,"default_branch":"main",
            "stars_count":0,"forks_count":0,"settings_version":"old"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls/3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "supports_update_branch_rebase":true,
        })))
        .mount(&server)
        .await;
    for args in [
        vec![
            "-R",
            "a/r",
            "repo",
            "edit",
            "--enable-issues=false",
            "--description",
            "keep",
        ],
        vec![
            "-R",
            "a/r",
            "pr",
            "edit",
            "3",
            "--allow-maintainer-edit=false",
        ],
        vec![
            "-R",
            "a/r",
            "pr",
            "update-branch",
            "3",
            "--rebase",
            "--maintainer-edit",
            "--expected-head",
            "1234567890abcdef1234567890abcdef12345678",
        ],
    ] {
        let failed = command(&server, &home).args(args).assert().failure();
        assert!(String::from_utf8_lossy(&failed.get_output().stderr).contains("upgrade IronForge"));
    }
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.method.as_str() == "GET"));
}

#[tokio::test]
async fn repository_feature_edit_sends_explicit_false_without_changing_other_feature() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":1,"owner_id":2,"name":"r","is_private":false,"default_branch":"main",
            "stars_count":0,"forks_count":0,"settings_version":"current",
            "feature_settings_version":3, "issues_enabled":true, "wiki_enabled":true
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH")).and(path("/api/v1/repos/a/r"))
        .and(body_json(json!({
            "expected_version":"current","expected_feature_settings_version":3,"issues_enabled":false,
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "feature_settings_version":4,"issues_enabled":false,"wiki_enabled":true,
        }))).expect(1).mount(&server).await;
    command(&server, &home)
        .args([
            "-R",
            "a/r",
            "repo",
            "edit",
            "--enable-issues=false",
            "--json",
        ])
        .assert()
        .success();
}
