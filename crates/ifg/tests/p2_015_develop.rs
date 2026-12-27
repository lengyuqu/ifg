use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SOURCE: &str = "/api/v1/repos/alice/source";
const TARGET: &str = "bob/target";

fn ifg(server: &MockServer, home: &TempDir) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_fixture")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .current_dir(home.path())
        .args(["--no-input", "-R", "alice/source", "issue", "develop", "3"]);
    command
}

async fn capability(server: &MockServer, response: Value) {
    Mock::given(method("GET"))
        .and(path(SOURCE))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn old_server_cannot_create_a_same_repo_branch_from_cross_repo_command() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    capability(&server, json!({"name":"source", "default_branch":"main"})).await;
    let outcome = ifg(&server, &home)
        .args(["--branch-repo", TARGET, "--name", "feature/safe"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&outcome.get_output().stderr);
    assert!(stderr.contains("No branch was requested"), "{stderr}");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
}

#[tokio::test]
async fn explicit_target_rejects_urls_and_list_without_http_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for invalid in [
        "https://other.example/git/bob/target.git",
        "git@other.example:bob/target.git",
        "bob/target/extra",
        "bob/../target",
        "target",
        "bob/ bad",
        "bob/target?next",
    ] {
        ifg(&server, &home)
            .args(["--branch-repo", invalid])
            .assert()
            .code(2);
    }
    ifg(&server, &home)
        .args(["--list", "--branch-repo", TARGET])
        .assert()
        .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn cross_repo_create_and_list_preserve_repository_identity_and_jsonl() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    capability(&server, json!({"supports_issue_branch_repo":true})).await;
    let response = json!({
        "issue_number":3,
        "branch_repo":TARGET,
        "name":"feature/testing",
        "base":"next",
        "sha":"0123456789abcdef0123456789abcdef01234567"
    });
    Mock::given(method("POST"))
        .and(path(format!("{SOURCE}/issues/3/develop")))
        .and(body_json(
            json!({"name":"feature/testing", "branch_repo":TARGET}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(&response))
        .expect(1)
        .mount(&server)
        .await;
    let result = ifg(&server, &home)
        .args([
            "--jsonl",
            "--branch-repo",
            TARGET,
            "--name",
            "feature/testing",
        ])
        .assert()
        .success();
    assert_eq!(
        result
            .get_output()
            .stdout
            .iter()
            .filter(|&&b| b == b'\n')
            .count(),
        1
    );
    let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(value, response);

    let branches = json!({"branches":[
        {"name":"feature/testing", "branch_repo":TARGET},
        {"name":"same-repo", "branch_repo":"alice/source"},
        {"name":"same-repo-old-server"}
    ]});
    Mock::given(method("GET"))
        .and(path(format!("{SOURCE}/issues/3/branches")))
        .respond_with(ResponseTemplate::new(200).set_body_json(&branches))
        .expect(2)
        .mount(&server)
        .await;
    let result = ifg(&server, &home).arg("--list").assert().success();
    assert_eq!(
        String::from_utf8_lossy(&result.get_output().stdout),
        "feature/testing\tbob/target\nsame-repo\nsame-repo-old-server\n"
    );
    let result = ifg(&server, &home)
        .args(["--list", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(value, branches);
}

#[tokio::test]
async fn contradictory_create_response_is_a_failure() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    capability(&server, json!({"supports_issue_branch_repo":true})).await;
    Mock::given(method("POST"))
        .and(path(format!("{SOURCE}/issues/3/develop")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "branch_repo":"alice/source",
            "name":"unexpected",
            "base":"main"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = ifg(&server, &home)
        .args(["--json", "--branch-repo", TARGET])
        .assert()
        .failure();
    assert!(result.get_output().stdout.is_empty());
    let stderr = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(stderr.contains("did not confirm"), "{stderr}");
    assert!(stderr.contains("--list"), "{stderr}");
}

#[tokio::test]
async fn invalid_development_names_fail_locally_even_for_cross_repo_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let too_long = format!("{}/{}", "a".repeat(128), "b".repeat(127));
    let long_component = "界".repeat(86);
    for name in ["  ", &too_long, &long_component] {
        for target in [vec![], vec!["--branch-repo", TARGET]] {
            let out = ifg(&server, &home)
                .args(target)
                .args(["--name", name])
                .assert()
                .code(2);
            assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("--name"));
        }
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}
