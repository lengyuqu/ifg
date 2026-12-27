use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn command(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .current_dir(home.path())
        .arg("--no-input");
    cmd
}

#[tokio::test]
async fn newer_repo_writes_require_capability_before_any_mutation() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"version":"0.10.0"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":1,"owner_id":2,"name":"r","is_private":false,"default_branch":"main",
            "stars_count":0,"forks_count":0,"settings_version":"old"
        })))
        .expect(2)
        .mount(&server)
        .await;
    for (args, expected) in [
        (
            vec!["repo", "create", "r", "--homepage", "https://example.test"],
            "homepage creation",
        ),
        (
            vec![
                "repo",
                "edit",
                "a/r",
                "--homepage",
                "",
                "--expected-version",
                "old",
            ],
            "homepage settings",
        ),
        (
            vec![
                "repo",
                "fork",
                "a/r",
                "--fork-name",
                "other",
                "--default-branch-only",
            ],
            "no fork was requested",
        ),
    ] {
        let output = command(&server, &home).args(args).assert().failure();
        let stderr = String::from_utf8_lossy(&output.get_output().stderr);
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|request| request.method.as_str() == "GET"));
}

#[tokio::test]
async fn homepage_options_use_site_and_check_returned_value() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let site = "https://example.test/docs?a=b";
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"supports_repo_homepage":true})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos"))
        .and(body_json(
            json!({"name":"r","site":site,"is_private":false,"auto_init":false}),
        ))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(json!({"id":1,"name":"r","site":site})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/api/v1/repos/a/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":1,"owner_id":2,"name":"r","is_private":false,"default_branch":"main",
            "stars_count":0,"forks_count":0,"settings_version":"current","supports_repo_homepage":true,"site":site
        }))).expect(1).mount(&server).await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/a/r"))
        .and(body_json(json!({"expected_version":"current","site":null})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name":"r","site":null})))
        .expect(1)
        .mount(&server)
        .await;
    command(&server, &home)
        .args(["repo", "create", "r", "--homepage", site, "--json"])
        .assert()
        .success();
    command(&server, &home)
        .args(["repo", "edit", "a/r", "--clear-homepage", "--json"])
        .assert()
        .success();
}

#[tokio::test]
async fn language_filter_is_checked_on_every_page() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (page, applied) in [
        ("1", json!(["language", "archived"])),
        ("2", json!(["archived"])),
    ] {
        Mock::given(method("GET")).and(path("/api/v1/repos/alice"))
            .and(query_param("language","Rust")).and(query_param("archived","false"))
            .and(query_param("page",page))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data":[{"name":"r"}], "pagination":{"has_next":page == "1"}, "applied_filters":applied
            }))).expect(1).mount(&server).await;
    }
    let output = command(&server, &home)
        .args([
            "repo",
            "list",
            "alice",
            "--language",
            "Rust",
            "--no-archived",
            "--limit",
            "2",
            "--json",
        ])
        .assert()
        .failure();
    assert!(output.get_output().stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(
        stderr.contains("did not confirm the language filter"),
        "{stderr}"
    );
}

#[tokio::test]
async fn workflow_limit_follows_state_filter_and_preserves_wrapper() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let workflow =
        |name: &str, enabled: bool| json!({"name":name,"enabled":enabled,"future_field":1});
    let items = [
        workflow("disabled", false),
        workflow("first-enabled", true),
        workflow("second-enabled", true),
    ];
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/workflows"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "commit_sha":"abc","versioned_metadata":true,"workflows":items
        })))
        .expect(3)
        .mount(&server)
        .await;
    for (mode, expected) in [
        (vec!["--enabled", "true"], items[1].clone()),
        (vec!["--all"], items[0].clone()),
        (vec![], items[0].clone()),
    ] {
        let output = command(&server, &home)
            .args(["-R", "a/r", "workflow", "list", "-L", "1", "--json"])
            .args(mode)
            .assert()
            .success();
        let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(
            value,
            json!({"commit_sha":"abc","versioned_metadata":true,"workflows":[expected]})
        );
    }
}

#[test]
fn workflow_run_reports_pipe_and_timeout_usage_before_host_configuration() {
    let home = TempDir::new().unwrap();
    let command = || {
        let mut cmd = Command::cargo_bin("ifg").unwrap();
        cmd.current_dir(home.path())
            .env("IRONFORGE_CONFIG_DIR", home.path())
            .env_remove("IRONFORGE_URL")
            .env_remove("IRONFORGE_PAT")
            .args(["workflow", "run", "release"]);
        cmd
    };
    let output = command().write_stdin("unexpected bytes").assert().code(2);
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("unexpected workflow stdin"), "{stderr}");
    let output = command()
        .args(["--wait", "--timeout", "0"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("--timeout must be positive"), "{stderr}");
}
