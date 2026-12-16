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

fn ifg_text(server: &MockServer) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["--no-input", "--no-color"]);
    command
}

fn all_full_flags() -> Value {
    json!({
        "platform": "github",
        "source_url": "https://github.com/acme/demo",
        "target_owner": "acme",
        "import_issues": true,
        "import_pull_requests": true,
        "import_releases": true,
        "import_labels": true,
        "import_milestones": true,
        "import_wiki": true,
        "import_webhooks": true,
        "import_release_assets": true
    })
}

#[tokio::test]
async fn import_full_preset_enables_every_metadata_family_including_wiki() {
    let server = MockServer::start().await;
    let task = json!({"id": 7, "status": "pending"});
    exchange(
        "POST",
        "/api/v1/imports",
        201,
        all_full_flags(),
        task.clone(),
    )
    .mount(&server)
    .await;
    assert_eq!(
        output(ifg(&server).args([
            "repo",
            "import",
            "start",
            "https://github.com/acme/demo",
            "--platform",
            "github",
            "--owner",
            "acme",
            "--full",
        ])),
        task
    );

    // `--all` is the visible alias of `--full`.
    let server = MockServer::start().await;
    response("POST", "/api/v1/imports", 201, task.clone())
        .mount(&server)
        .await;
    assert_eq!(
        output(ifg(&server).args([
            "repo",
            "import",
            "start",
            "https://github.com/acme/demo",
            "--platform",
            "github",
            "--owner",
            "acme",
            "--all",
        ])),
        task
    );
}

#[tokio::test]
async fn import_granular_flags_and_preset_overrides_build_the_expected_body() {
    let server = MockServer::start().await;
    let task = json!({"id": 8, "status": "pending"});

    // Explicit per-family flags win over the `--full` preset.
    let mut overridden = all_full_flags();
    overridden["import_issues"] = json!(false);
    overridden["import_webhooks"] = json!(false);
    exchange("POST", "/api/v1/imports", 201, overridden, task.clone())
        .mount(&server)
        .await;
    assert_eq!(
        output(ifg(&server).args([
            "repo",
            "import",
            "start",
            "https://github.com/acme/demo",
            "--platform",
            "github",
            "--owner",
            "acme",
            "--full",
            "--no-issues",
            "--no-webhooks",
        ])),
        task
    );

    // Without a preset only the families named on the command line are sent.
    exchange(
        "POST",
        "/api/v1/imports",
        201,
        json!({
            "platform": "github",
            "source_url": "https://github.com/acme/demo",
            "target_owner": "acme",
            "import_releases": false,
            "import_wiki": true,
            "import_webhooks": true
        }),
        task.clone(),
    )
    .mount(&server)
    .await;
    assert_eq!(
        output(ifg(&server).args([
            "repo",
            "import",
            "start",
            "https://github.com/acme/demo",
            "--platform",
            "github",
            "--owner",
            "acme",
            "--no-releases",
            "--wiki",
            "--webhooks",
        ])),
        task
    );

    // Existing behaviour without new flags stays minimal (server defaults).
    exchange(
        "POST",
        "/api/v1/imports",
        201,
        json!({
            "platform": "github",
            "source_url": "https://github.com/acme/demo",
            "target_owner": "acme"
        }),
        task.clone(),
    )
    .mount(&server)
    .await;
    assert_eq!(
        output(ifg(&server).args([
            "repo",
            "import",
            "start",
            "https://github.com/acme/demo",
            "--platform",
            "github",
            "--owner",
            "acme",
        ])),
        task
    );

    // `--git-only` turns every metadata family off explicitly.
    exchange(
        "POST",
        "/api/v1/imports",
        201,
        json!({
            "platform": "github",
            "source_url": "https://github.com/acme/demo",
            "target_owner": "acme",
            "import_issues": false,
            "import_pull_requests": false,
            "import_releases": false,
            "import_labels": false,
            "import_milestones": false,
            "import_wiki": false,
            "import_webhooks": false,
            "import_release_assets": false
        }),
        task.clone(),
    )
    .mount(&server)
    .await;
    assert_eq!(
        output(ifg(&server).args([
            "repo",
            "import",
            "start",
            "https://github.com/acme/demo",
            "--platform",
            "github",
            "--owner",
            "acme",
            "--git-only",
        ])),
        task
    );
}

fn stats_task(id: i64, status: &str) -> Value {
    let stats = json!({
        "repo_cloned": true,
        "repo_metadata_fields_applied": 5,
        "labels_imported": 3,
        "milestones_imported": 1,
        "issues_imported": 5,
        "issue_comments_imported": 9,
        "prs_imported": 2,
        "pr_reviews_imported": 4,
        "prs_skipped_unmapped_source": 1,
        "releases_imported": 2,
        "release_assets_imported": 6,
        "release_assets_skipped": 1,
        "webhooks_imported": 1,
        "webhooks_secret_reentry_required": 1,
        "wiki_pages_imported": 2,
        "failures": [
            {"object": "release_asset", "source_number": 502, "reason": "download"},
            {"object": "webhook", "source_number": 77, "reason": "write"}
        ]
    })
    .to_string();
    json!({
        "id": id,
        "platform": "github",
        "source_url": "https://github.com/acme/demo",
        "target_owner": "acme",
        "target_name": "demo",
        "status": status,
        "progress": 100,
        "stage": "Import finished with errors",
        "stats": stats
    })
}

#[tokio::test]
async fn import_text_status_wait_and_list_show_stats_counts_and_failures() {
    for subcommand in ["status", "wait"] {
        let server = MockServer::start().await;
        let task = stats_task(42, "partial");
        response("GET", "/api/v1/imports/42", 200, task)
            .mount(&server)
            .await;
        let mut command = ifg_text(&server);
        command.args(["repo", "import", subcommand, "42"]);
        let assertion = if subcommand == "wait" {
            command.assert().failure()
        } else {
            command.assert().success()
        };
        let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
        assert!(
            stdout.contains("Import 42 for acme/demo is partial."),
            "{stdout}"
        );
        assert!(
            stdout.contains(
                "Imported: labels=3 milestones=1 issues=5 comments=9 pull_requests=2 reviews=4 releases=2 release_assets=6 webhooks=1 wiki_pages=2"
            ),
            "{stdout}"
        );
        assert!(
            stdout.contains("Skipped: pull_requests=1 release_assets=1"),
            "{stdout}"
        );
        assert!(stdout.contains("Failed: 2"), "{stdout}");
        assert!(
            stdout.contains("Repository metadata fields applied: 5"),
            "{stdout}"
        );
        assert!(
            stdout.contains("Webhook secrets to re-enter manually: 1"),
            "{stdout}"
        );
        assert!(
            stdout.contains("release_asset") && stdout.contains("download"),
            "{stdout}"
        );
    }

    let server = MockServer::start().await;
    response(
        "GET",
        "/api/v1/imports",
        200,
        json!([stats_task(42, "partial")]),
    )
    .mount(&server)
    .await;
    let assertion = ifg_text(&server)
        .args(["repo", "import", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(stdout.contains("IMPORTED"), "{stdout}");
    assert!(stdout.contains("SKIPPED"), "{stdout}");
    assert!(stdout.contains("FAILED"), "{stdout}");
    assert!(
        stdout.contains("labels=3") && stdout.contains("release_assets=6"),
        "{stdout}"
    );
    assert!(stdout.contains("partial"), "{stdout}");
    assert!(stdout.contains("pull_requests=1"), "{stdout}");
}

#[tokio::test]
async fn import_help_documents_full_preset_granular_toggles_and_retry() {
    let start = Command::cargo_bin("ifg")
        .unwrap()
        .args(["repo", "import", "start", "--help"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&start.get_output().stdout);
    for flag in [
        "--full",
        "--git-only",
        "--issues",
        "--no-issues",
        "--no-pull-requests",
        "--no-releases",
        "--no-labels",
        "--no-milestones",
        "--no-wiki",
        "--webhooks",
        "--no-webhooks",
        "--release-assets",
        "--no-release-assets",
    ] {
        assert!(stdout.contains(flag), "missing {flag}: {stdout}");
    }
    let retry = Command::cargo_bin("ifg")
        .unwrap()
        .args(["repo", "import", "retry", "--help"])
        .assert()
        .success();
    let retry_stdout = String::from_utf8_lossy(&retry.get_output().stdout);
    assert!(retry_stdout.contains("partial import"), "{retry_stdout}");
    assert!(!retry_stdout.contains("CNB"), "{retry_stdout}");
}
