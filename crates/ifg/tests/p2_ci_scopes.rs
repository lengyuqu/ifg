use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{body_json, method, path, query_param},
    Mock, MockServer, ResponseTemplate,
};

const ORG: &str = "/api/v1/orgs/team";
const REPO: &str = "/api/v1/repos/team/repo";

fn command(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .arg("--no-input");
    cmd
}

async fn advertise(server: &MockServer, target: &str, supported: bool, count: u64) {
    Mock::given(method("GET"))
        .and(path(target))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "supports_ci_scopes": supported,
        })))
        .expect(count)
        .mount(server)
        .await;
}

#[tokio::test]
async fn invalid_scope_combinations_fail_before_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let cases: &[&[&str]] = &[
        &["-R", "a/b", "secret", "list", "--org", "team"],
        &["secret", "--org", "team", "list", "--environment", "prod"],
        &["variable", "list", "--org", "team", "--environment", "prod"],
        &["variable", "set", "MODE", "test", "--org", "team"],
        &[
            "variable",
            "set",
            "MODE",
            "test",
            "--org",
            "team",
            "--visibility",
            "selected",
        ],
        &["secret", "set", "MODE", "--repository-id", "4", "--stdin"],
        &[
            "variable",
            "set",
            "MODE",
            "test",
            "--org",
            "team",
            "--visibility",
            "all",
            "--repository-id",
            "4",
        ],
        &["variable", "effective", "--org", "team"],
    ];
    for args in cases {
        command(&server, &home).args(*args).assert().code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn org_variable_set_deduplicates_ids_and_works_outside_git() {
    let home = TempDir::new().unwrap();
    let server = MockServer::start().await;
    advertise(&server, ORG, true, 2).await;
    let scope = json!({"visibility": "selected", "repository_ids": [4, 19]});
    let entry = json!({"name": "MODE", "value": "test", "scope": scope});
    Mock::given(method("PUT"))
        .and(path("/api/v1/orgs/team/actions/variables/MODE"))
        .and(body_json(json!({"value": "test", "scope": scope})))
        .respond_with(ResponseTemplate::new(200).set_body_json(&entry))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/team/actions/variables/MODE"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&entry))
        .expect(1)
        .mount(&server)
        .await;
    let result = command(&server, &home)
        .args([
            "variable",
            "--org",
            "team",
            "set",
            "MODE",
            "test",
            "--visibility",
            "selected",
            "--repository-id",
            "19",
            "--repository-id",
            "4",
            "--repository-id",
            "19",
            "--json",
        ])
        .assert()
        .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&result.get_output().stdout).unwrap(),
        entry
    );
    let queried = command(&server, &home)
        .args([
            "variable",
            "get",
            "MODE",
            "--org",
            "team",
            "--jq",
            ".scope.visibility",
        ])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&queried.get_output().stdout).contains("selected"));
}

#[tokio::test]
async fn legacy_server_receives_no_scoped_write_or_success() {
    let home = TempDir::new().unwrap();
    let server = MockServer::start().await;
    advertise(&server, ORG, false, 1).await;
    advertise(&server, REPO, false, 2).await;
    let result = command(&server, &home)
        .args([
            "secret",
            "set",
            "DEPLOY",
            "--org",
            "team",
            "--visibility",
            "private",
            "--stdin",
            "--json",
        ])
        .write_stdin("disposable-test-input")
        .assert()
        .code(8);
    assert!(result.get_output().stdout.is_empty());
    command(&server, &home)
        .args([
            "-R",
            "team/repo",
            "secret",
            "delete",
            "DEPLOY",
            "--environment",
            "prod",
            "--yes",
        ])
        .assert()
        .code(8);
    command(&server, &home)
        .args(["-R", "team/repo", "variable", "effective", "--json"])
        .assert()
        .code(8);
    for request in server.received_requests().await.unwrap() {
        assert!(matches!(request.url.path(), ORG | REPO));
    }
}

#[tokio::test]
async fn environment_secret_uses_distinct_path_and_redacts_error_payloads() {
    let home = TempDir::new().unwrap();
    let server = MockServer::start().await;
    advertise(&server, REPO, true, 2).await;
    let input = format!("disposable-{}", std::process::id());
    let route = "/api/v1/repos/team/repo/actions/environments/by-name/prod/secrets/DEPLOY";
    Mock::given(method("PUT"))
        .and(path(route))
        .and(body_json(json!({"value": input})))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code": "FORBIDDEN", "message": input}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = command(&server, &home)
        .args([
            "-R",
            "team/repo",
            "secret",
            "set",
            "DEPLOY",
            "--environment",
            "prod",
            "--stdin",
        ])
        .write_stdin(input.as_bytes())
        .assert()
        .code(4);
    assert!(!String::from_utf8_lossy(&result.get_output().stderr).contains(&input));
    assert!(result.get_output().stdout.is_empty());

    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/team/repo/actions/configuration/effective",
        ))
        .and(query_param("environment", "prod"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"name": "DEPLOY", "kind": "secret", "scope": "environment", "effective": true},
        ])))
        .expect(1)
        .mount(&server)
        .await;
    let diagnostic = command(&server, &home)
        .args([
            "-R",
            "team/repo",
            "variable",
            "effective",
            "--environment",
            "prod",
            "--jsonl",
        ])
        .assert()
        .success();
    let row: Value = serde_json::from_slice(&diagnostic.get_output().stdout).unwrap();
    assert_eq!(row["name"], "DEPLOY");
}

#[tokio::test]
async fn unconfirmed_delete_and_invalid_batch_make_no_requests() {
    let home = TempDir::new().unwrap();
    let server = MockServer::start().await;
    command(&server, &home)
        .args(["secret", "delete", "DEPLOY", "--org", "team"])
        .assert()
        .code(2);
    command(&server, &home)
        .args([
            "secret",
            "import",
            "--org",
            "team",
            "--visibility",
            "all",
            "--file",
            "-",
        ])
        .write_stdin("FIRST=temporary-value\nFIRST=duplicate-value\n")
        .assert()
        .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn unicode_organization_names_use_encoded_path_segments() {
    let home = TempDir::new().unwrap();
    let server = MockServer::start().await;
    let org = "%E7%A0%94%E5%8F%91";
    advertise(&server, &format!("/api/v1/orgs/{org}"), true, 1).await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/orgs/{org}/actions/variables")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(&server)
        .await;
    command(&server, &home)
        .args(["variable", "list", "--org", "研发", "--json"])
        .assert()
        .success();
}
