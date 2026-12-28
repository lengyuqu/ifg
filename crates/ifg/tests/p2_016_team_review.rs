use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PR: &str = "/api/v1/repos/acme/repo/pulls/1";
const REPO: &str = "/api/v1/repos/acme/repo";

fn cli(server: &MockServer, temp: &TempDir) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .current_dir(temp.path())
        .env("IRONFORGE_CONFIG_DIR", temp.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_fixture")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["--no-input", "-R", "acme/repo", "--json", "pr"]);
    command
}

#[tokio::test]
async fn old_server_returns_personal_reviewers_and_refuses_team_writes_before_mutation() {
    let server = MockServer::start().await;
    let temp = TempDir::new().unwrap();
    let reviewers = json!([{"reviewer_id": 9, "username": "bob"}]);
    Mock::given(method("GET"))
        .and(path(format!("{PR}/reviewers")))
        .and(query_param("include_teams", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&reviewers))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(REPO))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"default_branch": "main"})))
        .expect(4)
        .mount(&server)
        .await;

    let output = cli(&server, &temp)
        .args(["reviewers", "list", "1"])
        .assert()
        .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.get_output().stdout).unwrap(),
        reviewers
    );
    for args in [
        vec![
            "create",
            "--title",
            "work",
            "--head",
            "topic",
            "--base",
            "main",
            "--reviewer",
            "bob,acme/backend",
        ],
        vec![
            "edit",
            "1",
            "--title",
            "work",
            "--add-reviewer",
            "bob,acme/backend",
        ],
        vec!["reviewers", "add", "1", "acme/backend"],
        vec!["reviewers", "remove", "1", "acme/backend"],
    ] {
        let output = cli(&server, &temp).args(args).assert().failure();
        assert!(String::from_utf8_lossy(&output.get_output().stderr)
            .contains("does not support team review requests"));
    }
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|request| request.method == "GET"));
}

#[tokio::test]
async fn team_request_and_removal_use_the_team_endpoints() {
    let server = MockServer::start().await;
    let temp = TempDir::new().unwrap();
    let row =
        json!({"team_id": 8, "organization": "acme", "team": "backend", "handle": "acme/backend"});
    Mock::given(method("GET"))
        .and(path(REPO))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "supports_pr_team_reviewers": true
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{PR}/team-reviewers")))
        .and(body_json(json!({"organization":"acme", "team":"backend"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(&row))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("{PR}/team-reviewers/acme/backend")))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let output = cli(&server, &temp)
        .args(["reviewers", "add", "1", "acme/backend"])
        .assert()
        .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.get_output().stdout).unwrap(),
        row
    );
    cli(&server, &temp)
        .args(["reviewers", "remove", "1", "acme/backend"])
        .assert()
        .success();
}

#[tokio::test]
async fn malformed_teams_and_conflicting_case_variants_fail_before_network_requests() {
    let server = MockServer::start().await;
    let temp = TempDir::new().unwrap();
    cli(&server, &temp)
        .args(["reviewers", "add", "1", "org/team/extra"])
        .assert()
        .code(2);
    cli(&server, &temp)
        .args([
            "edit",
            "1",
            "--add-reviewer",
            "bob,Acme/Backend",
            "--remove-reviewer",
            "acme/backend",
        ])
        .assert()
        .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
}
