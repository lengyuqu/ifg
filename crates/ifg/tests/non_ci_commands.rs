use assert_cmd::Command;
use serde_json::{json, Value};
use std::time::Duration;
use wiremock::{
    matchers::{body_json, method, path},
    Mock, MockServer, ResponseTemplate,
};

fn ifg(server: &MockServer) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["--no-input", "--no-color", "--json"]);
    command
}

fn response(verb: &str, route: &str, code: u16, body: Value) -> Mock {
    Mock::given(method(verb))
        .and(path(route))
        .respond_with(ResponseTemplate::new(code).set_body_json(body))
        .expect(1)
}

fn exchange(verb: &str, route: &str, code: u16, request: Value, reply: Value) -> Mock {
    Mock::given(method(verb))
        .and(path(route))
        .and(body_json(request))
        .respond_with(ResponseTemplate::new(code).set_body_json(reply))
        .expect(1)
}

fn output(command: &mut Command) -> Value {
    let assertion = command.assert().success();
    serde_json::from_slice(&assertion.get_output().stdout).unwrap()
}

#[tokio::test]
async fn fork_branches_and_tags_keep_the_server_output() {
    let server = MockServer::start().await;
    let fork = json!({"id": 11, "owner_id": 2, "name": "demo", "origin_repo_id": 1});
    response(
        "POST",
        "/api/v1/repos/upstream/demo/fork",
        202,
        fork.clone(),
    )
    .mount(&server)
    .await;
    response(
        "GET",
        "/api/v1/repos/upstream/demo/branches",
        200,
        json!(["main", "agent/fix"]),
    )
    .mount(&server)
    .await;
    response(
        "GET",
        "/api/v1/repos/upstream/demo/tags",
        200,
        json!(["v1.0"]),
    )
    .mount(&server)
    .await;

    let url = format!("{}/git/upstream/demo.git", server.uri());
    assert_eq!(output(ifg(&server).args(["repo", "fork", &url])), fork);
    assert_eq!(
        output(ifg(&server).args(["branch", "list", "-R", "upstream/demo"])),
        json!(["main", "agent/fix"])
    );
    assert_eq!(
        output(ifg(&server).args(["tag", "list", "-R", "upstream/demo"])),
        json!(["v1.0"])
    );
}

#[tokio::test]
async fn fork_adds_a_remote_and_refuses_to_overwrite_one() {
    let server = MockServer::start().await;
    let repo = tempfile::tempdir().unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(repo.path())
        .status()
        .unwrap()
        .success());
    response(
        "GET",
        "/api/v1/users/me",
        200,
        json!({"id":2,"username":"alice"}),
    )
    .mount(&server)
    .await;
    let fork = json!({"id": 11, "owner_id": 2, "name": "demo"});
    response(
        "POST",
        "/api/v1/repos/upstream/demo/fork",
        202,
        fork.clone(),
    )
    .mount(&server)
    .await;

    let args = ["repo", "fork", "upstream/demo", "--remote", "mine"];
    assert_eq!(
        output(ifg(&server).current_dir(repo.path()).args(args)),
        fork
    );
    let remote = std::process::Command::new("git")
        .args(["remote", "get-url", "mine"])
        .current_dir(repo.path())
        .output()
        .unwrap();
    assert!(remote.status.success());
    assert_eq!(
        String::from_utf8_lossy(&remote.stdout).trim(),
        format!("{}/git/alice/demo.git", server.uri())
    );
    ifg(&server)
        .current_dir(repo.path())
        .args(args)
        .assert()
        .code(2);
}

#[tokio::test]
async fn import_wait_reports_partial_tasks_and_redacts_source_credentials() {
    let server = MockServer::start().await;
    let source = "https://cnb.cool/acme/demo";
    exchange("POST", "/api/v1/imports", 201,
        json!({"platform":"cnb","source_url":source,"target_owner":"acme","auth_token":"fixture-source-token"}),
        json!({"id":42,"status":"pending"}))
        .mount(&server).await;
    let stats = r#"{"failures":[{"object":"issue","source_number":17,"reason":"fetch_failed"}]}"#;
    response(
        "GET",
        "/api/v1/imports/42",
        200,
        json!({
            "id":42,"status":"partial","target_owner":"acme","target_name":"demo",
            "stats":stats,"auth_token_encrypted":"fixture-source-token"
        }),
    )
    .mount(&server)
    .await;
    let assertion = ifg(&server)
        .args([
            "repo",
            "import",
            "start",
            source,
            "--platform",
            "cnb",
            "--owner",
            "acme",
            "--source-token-file",
            "-",
            "--wait",
        ])
        .write_stdin("fixture-source-token\n")
        .assert()
        .failure();
    let actual: Value = serde_json::from_slice(&assertion.get_output().stdout).unwrap();
    assert_eq!(actual["status"], "partial");
    assert_eq!(actual["stats"], stats);
    assert!(actual.get("auth_token_encrypted").is_none());
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("import 42 finished with status partial")
            && !stderr.contains("fixture-source-token")
    );
}

#[tokio::test]
async fn import_retry_uses_the_existing_task_and_wait_bounds_the_initial_read() {
    let server = MockServer::start().await;
    let completed = json!({"id":42,"status":"completed"});
    response("POST", "/api/v1/imports/42/retry", 202, completed.clone())
        .mount(&server)
        .await;
    assert_eq!(
        output(ifg(&server).args(["repo", "import", "retry", "42", "--wait"])),
        completed
    );
    Mock::given(method("GET"))
        .and(path("/api/v1/imports/73"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(2))
                .set_body_json(json!({"id":73,"status":"pending"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let assertion = ifg(&server)
        .args(["repo", "import", "wait", "73", "--timeout", "1"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&assertion.get_output().stderr)
        .contains("timed out waiting for import 73"));
}

#[tokio::test]
async fn ssh_keys_take_public_input_and_confirm_deletion() {
    let server = MockServer::start().await;
    let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFixture laptop";
    let record = json!({"id":5,"title":"laptop","public_key":key,"fingerprint":"SHA256:fixture"});
    exchange(
        "POST",
        "/api/v1/users/ssh-keys",
        201,
        json!({"title":"laptop","public_key":key}),
        record.clone(),
    )
    .mount(&server)
    .await;
    response(
        "GET",
        "/api/v1/users/ssh-keys",
        200,
        json!([record.clone()]),
    )
    .mount(&server)
    .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/users/ssh-keys/5"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    ifg(&server)
        .args(["ssh-key", "add", "-", "--title", "bad"])
        .write_stdin("-----BEGIN OPENSSH PRIVATE KEY-----\nplaceholder\n")
        .assert()
        .code(2);
    assert_eq!(
        output(
            ifg(&server)
                .args(["ssh-key", "add", "-", "--title", "laptop"])
                .write_stdin(format!("{key}\n"))
        ),
        record
    );
    assert_eq!(
        output(ifg(&server).args(["ssh-key", "list"])),
        json!([record])
    );
    ifg(&server)
        .args(["ssh-key", "delete", "5"])
        .assert()
        .code(2);
    assert_eq!(
        output(ifg(&server).args(["ssh-key", "delete", "5", "--yes"])),
        json!({"id":5,"deleted":true})
    );
}

#[tokio::test]
async fn webhook_writes_hide_signing_secrets() {
    let server = MockServer::start().await;
    let url = "https://hooks.example.com/ironforge";
    let secret = "fixture-hook-secret";
    exchange(
        "POST",
        "/api/v1/repos/alice/demo/hooks",
        201,
        json!({"url":url,"events":["push"],"secret":secret}),
        json!({"id":9,"url":url,"events":"push","secret":secret,"active":true}),
    )
    .mount(&server)
    .await;
    exchange(
        "PATCH",
        "/api/v1/repos/alice/demo/hooks/9",
        200,
        json!({"active": false}),
        json!({"id":9,"active":false,"secret":secret}),
    )
    .mount(&server)
    .await;

    let created = output(
        ifg(&server)
            .args([
                "webhook",
                "create",
                "-R",
                "alice/demo",
                "--url",
                url,
                "--event",
                "push",
                "--secret-file",
                "-",
            ])
            .write_stdin(format!("{secret}\n")),
    );
    assert_eq!(created["url"], url);
    assert!(created.get("secret").is_none());
    let edited =
        output(ifg(&server).args(["webhook", "edit", "9", "-R", "alice/demo", "--disable"]));
    assert_eq!(edited["active"], false);
    assert!(edited.get("secret").is_none());
}

#[tokio::test]
async fn teams_resolve_members_and_make_all_repository_access_explicit() {
    let server = MockServer::start().await;
    let team = json!({"id":8,"org_id":5,"name":"reviewers","permission":"write"});
    exchange(
        "POST",
        "/api/v1/orgs/acme/teams",
        201,
        json!({"name":"reviewers","permission":"write"}),
        team.clone(),
    )
    .mount(&server)
    .await;
    response(
        "GET",
        "/api/v1/users/bob",
        200,
        json!({"id":19,"username":"bob"}),
    )
    .mount(&server)
    .await;
    let member = json!({"id":7,"team_id":8,"user_id":19,"role":"maintainer"});
    exchange(
        "POST",
        "/api/v1/orgs/acme/teams/8/members",
        201,
        json!({"user_id":19,"role":"maintainer"}),
        member.clone(),
    )
    .mount(&server)
    .await;
    exchange(
        "PUT",
        "/api/v1/orgs/acme/teams/8/repositories",
        200,
        json!({"repo_ids":[]}),
        json!({"repo_ids":[]}),
    )
    .mount(&server)
    .await;

    assert_eq!(
        output(ifg(&server).args([
            "org",
            "team",
            "create",
            "acme",
            "reviewers",
            "--permission",
            "write"
        ])),
        team
    );
    assert_eq!(
        output(ifg(&server).args([
            "org",
            "team",
            "add-member",
            "acme",
            "8",
            "bob",
            "--role",
            "maintainer"
        ])),
        member
    );
    ifg(&server)
        .args(["org", "team", "set-repos", "acme", "8", "--yes"])
        .assert()
        .code(2);
    ifg(&server)
        .args(["org", "team", "set-repos", "acme", "8", "--all-repos"])
        .assert()
        .code(2);
    assert_eq!(
        output(ifg(&server).args([
            "org",
            "team",
            "set-repos",
            "acme",
            "8",
            "--all-repos",
            "--yes"
        ])),
        json!({"repo_ids":[]})
    );
}
