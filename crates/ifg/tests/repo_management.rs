//! CLI integration tests for repository management commands against a
//! wiremock IronForge: create from template/auto-init options, rename,
//! archive/unarchive, template management and server-side fork sync.

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn repo_body(name: &str, extra: Value) -> Value {
    let mut value = json!({
        "id": 1,
        "owner_id": 1,
        "name": name,
        "description": null,
        "is_private": false,
        "archived": false,
        "default_branch": "main",
        "settings_version": "ver-1",
        "stars_count": 0,
        "forks_count": 0,
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z"
    });
    if let (Some(target), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
        for (key, item) in extra {
            target.insert(key.clone(), item.clone());
        }
    }
    value
}

fn error_body(code: &str, message: &str) -> Value {
    json!({"error": {"code": code, "message": message, "request_id": null}})
}

fn ifg(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY");
    cmd
}

fn json_output(assertion: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&assertion.get_output().stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}): {}",
            String::from_utf8_lossy(&assertion.get_output().stdout)
        )
    })
}

#[tokio::test]
async fn create_from_template_resolves_id_and_sends_file_options() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/tpl_owner/tpl"))
        .respond_with(ResponseTemplate::new(200).set_body_json(repo_body("tpl", json!({"id": 77}))))
        .expect(1)
        .mount(&server)
        .await;
    let created = repo_body("created", json!({"id": 501, "archived": false}));
    Mock::given(method("POST"))
        .and(path("/api/v1/repos"))
        .and(body_json(json!({
            "name": "created",
            "is_private": false,
            "auto_init": true,
            "gitignores": "rust,python",
            "license": "mit",
            "readme": "default",
            "template_repo_id": 77
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(created.clone()))
        .expect(1)
        .mount(&server)
        .await;
    let assertion = ifg(&server, &home)
        .args([
            "--json",
            "repo",
            "create",
            "created",
            "--template",
            "tpl_owner/tpl",
            "--readme",
            "default",
            "--license",
            "mit",
            "--gitignore",
            "rust",
            "--gitignore",
            "python",
        ])
        .assert()
        .success();
    assert_eq!(json_output(&assertion), created);
}

#[tokio::test]
async fn create_with_file_options_implies_auto_init_without_template() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let created = repo_body("seeded", json!({"id": 502}));
    Mock::given(method("POST"))
        .and(path("/api/v1/repos"))
        .and(body_json(json!({
            "name": "seeded",
            "is_private": false,
            "auto_init": true,
            "gitignores": "node",
            "license": "apache-2.0",
            "readme": "default"
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(created.clone()))
        .expect(1)
        .mount(&server)
        .await;
    let assertion = ifg(&server, &home)
        .args([
            "--json",
            "repo",
            "create",
            "seeded",
            "--readme",
            "default",
            "--license",
            "apache-2.0",
            "--gitignore",
            "node",
        ])
        .assert()
        .success();
    assert_eq!(json_output(&assertion), created);
}

#[tokio::test]
async fn template_not_found_is_reported_before_create() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/tpl_owner/missing"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(error_body("NOT_FOUND", "repository not found")),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos"))
        .respond_with(ResponseTemplate::new(201).set_body_json(repo_body("nope", json!({}))))
        .expect(0)
        .mount(&server)
        .await;
    let assertion = ifg(&server, &home)
        .args(["repo", "create", "nope", "--template", "tpl_owner/missing"])
        .assert()
        .code(8);
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(stderr.contains("not found"), "{stderr}");
}

#[tokio::test]
async fn rename_refuses_without_yes_and_never_touches_the_server() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(repo_body("r", json!({}))))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/rename"))
        .respond_with(ResponseTemplate::new(200).set_body_json(repo_body("r2", json!({}))))
        .expect(0)
        .mount(&server)
        .await;
    for args in [
        vec!["-R", "a/r", "repo", "rename", "r2"],
        vec!["--no-input", "-R", "a/r", "repo", "rename", "r2"],
    ] {
        let assertion = ifg(&server, &home).args(args).assert().code(2);
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
        assert!(stderr.contains("--yes"), "{stderr}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn rename_reads_version_and_prints_clone_url_hint() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(repo_body("r", json!({"settings_version": "v1"}))),
        )
        .expect(1)
        .mount(&server)
        .await;
    let updated = repo_body("r2", json!({"settings_version": "v2"}));
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/rename"))
        .and(body_json(
            json!({"new_name": "r2", "expected_version": "v1"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(updated.clone()))
        .expect(1)
        .mount(&server)
        .await;
    let assertion = ifg(&server, &home)
        .args(["--no-input", "-R", "a/r", "repo", "rename", "r2", "--yes"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout).into_owned();
    assert!(stdout.contains("Renamed a/r to a/r2."), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "git remote set-url origin {}/git/a/r2.git",
            server.uri()
        )),
        "{stdout}"
    );
    assert!(stdout.contains("/git/a/r.git"), "{stdout}");
}

#[tokio::test]
async fn rename_with_explicit_version_skips_the_read_and_returns_raw_json() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(repo_body("r", json!({}))))
        .expect(0)
        .mount(&server)
        .await;
    let updated = repo_body("r3", json!({"id": 9, "server_extra": true}));
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/rename"))
        .and(body_json(
            json!({"new_name": "r3", "expected_version": "v2"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(updated.clone()))
        .expect(1)
        .mount(&server)
        .await;
    let assertion = ifg(&server, &home)
        .args([
            "--json",
            "-R",
            "a/r",
            "repo",
            "rename",
            "r3",
            "--expected-version",
            "v2",
            "--yes",
        ])
        .assert()
        .success();
    assert_eq!(json_output(&assertion), updated);
}

#[tokio::test]
async fn rename_conflict_and_permission_errors_keep_exit_codes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/rename"))
        .respond_with(ResponseTemplate::new(409).set_body_json(error_body(
            "CONFLICT",
            "repository settings changed; reload before renaming",
        )))
        .expect(1)
        .mount(&server)
        .await;
    let assertion = ifg(&server, &home)
        .args([
            "--json",
            "-R",
            "a/r",
            "repo",
            "rename",
            "r2",
            "--expected-version",
            "old",
            "--yes",
        ])
        .assert()
        .code(1);
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(stderr.contains("reload before renaming"), "{stderr}");
    let line = stderr.lines().last().unwrap();
    let report: Value = serde_json::from_str(line).unwrap();
    assert_eq!(report["error"]["kind"], "conflict");
    assert_eq!(report["error"]["http_status"], 409);

    Mock::given(method("POST"))
        .and(path("/api/v1/repos/b/r/rename"))
        .respond_with(
            ResponseTemplate::new(403)
                .set_body_json(error_body("FORBIDDEN", "repository admin access required")),
        )
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home)
        .args([
            "-R",
            "b/r",
            "repo",
            "rename",
            "r2",
            "--expected-version",
            "v",
            "--yes",
        ])
        .assert()
        .code(4);
}

#[tokio::test]
async fn old_server_without_rename_route_reports_capability_gap() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/rename"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    let assertion = ifg(&server, &home)
        .args([
            "-R",
            "a/r",
            "repo",
            "rename",
            "r2",
            "--expected-version",
            "v",
            "--yes",
        ])
        .assert()
        .code(1);
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("does not support repository rename"),
        "{stderr}"
    );
}

#[tokio::test]
async fn archive_and_unarchive_need_yes_and_print_or_emit_json() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let archived_body = repo_body("r", json!({"archived": true, "id": 55}));
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/archive"))
        .respond_with(ResponseTemplate::new(200).set_body_json(archived_body.clone()))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/unarchive"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(repo_body("r", json!({"archived": false}))),
        )
        .expect(1)
        .mount(&server)
        .await;
    for args in [
        vec!["-R", "a/r", "repo", "archive"],
        vec!["-R", "a/r", "repo", "unarchive"],
    ] {
        let assertion = ifg(&server, &home)
            .env("IFG_NO_INPUT", "1")
            .args(&args)
            .assert()
            .code(2);
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
        assert!(stderr.contains("--yes"), "{stderr}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    let archived = ifg(&server, &home)
        .args(["--no-input", "-R", "a/r", "repo", "archive", "--yes"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&archived.get_output().stdout);
    assert!(stdout.contains("Archived a/r."), "{stdout}");

    let unarchived = ifg(&server, &home)
        .args(["--no-input", "-R", "a/r", "repo", "unarchive", "--yes"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&unarchived.get_output().stdout);
    assert!(stdout.contains("Unarchived a/r."), "{stdout}");

    let assertion = ifg(&server, &home)
        .args(["--json", "-R", "a/r", "repo", "archive", "--yes"])
        .assert()
        .success();
    assert_eq!(json_output(&assertion), archived_body);
}

#[tokio::test]
async fn template_list_options_and_set_use_server_contract() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let available =
        json!({"data": [{"id": 9, "name": "starter", "description": "desc", "is_private": false}]});
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/templates/available"))
        .respond_with(ResponseTemplate::new(200).set_body_json(available.clone()))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/templates/gitignores"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"key": "rust", "name": "Rust", "description": "Rust language"}]
        })))
        .expect(2)
        .mount(&server)
        .await;

    let list = ifg(&server, &home)
        .args(["repo", "template", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&list.get_output().stdout);
    assert!(
        stdout.contains("starter") && stdout.contains("public"),
        "{stdout}"
    );

    let list_json = ifg(&server, &home)
        .args(["--json", "repo", "template", "list"])
        .assert()
        .success();
    assert_eq!(json_output(&list_json), available);

    let options = ifg(&server, &home)
        .args(["repo", "template", "options", "--kind", "gitignores"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&options.get_output().stdout);
    assert!(
        stdout.contains("rust") && stdout.contains("Rust language"),
        "{stdout}"
    );

    // All four catalogs combine into one object keyed by catalog name.
    for kind in ["licenses", "readmes", "labels"] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/repos/templates/{kind}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{"key": kind, "name": kind, "description": "x"}]
            })))
            .expect(1)
            .mount(&server)
            .await;
    }
    let combined = ifg(&server, &home)
        .args(["--json", "repo", "template", "options"])
        .assert()
        .success();
    let value = json_output(&combined);
    for kind in ["gitignores", "licenses", "readmes", "labels"] {
        assert!(value[kind].is_array(), "{kind}: {value}");
    }

    // Missing mode flag is a usage error before any request.
    let before: usize = server.received_requests().await.unwrap().len();
    ifg(&server, &home)
        .args(["-R", "a/r", "repo", "template", "set"])
        .assert()
        .code(2);
    assert_eq!(server.received_requests().await.unwrap().len(), before);
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/a/r/template"))
        .and(body_json(json!({"is_template": true})))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": 1, "is_template": true})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let enabled = ifg(&server, &home)
        .args(["--json", "-R", "a/r", "repo", "template", "set", "--enable"])
        .assert()
        .success();
    assert_eq!(json_output(&enabled), json!({"id": 1, "is_template": true}));
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/a/r/template"))
        .and(body_json(json!({"is_template": false})))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": 1, "is_template": false})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let disabled = ifg(&server, &home)
        .args(["-R", "a/r", "repo", "template", "set", "--disable"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&disabled.get_output().stdout);
    assert!(stdout.contains("Template disabled for a/r."), "{stdout}");
}

#[tokio::test]
async fn fork_sync_distinguishes_source_and_target_and_maps_errors() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let synced = json!({
        "source_repo_id": 1,
        "source_repository": "upstream/app",
        "target_repo_id": 2,
        "target_repository": "forker/app",
        "branch": "main",
        "status": "synced",
        "updated": true,
        "source_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "previous_sha": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "target_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/forker/app/fork/sync"))
        .and(body_json(json!({"branch": "main"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(synced.clone()))
        .expect(2)
        .mount(&server)
        .await;
    let human = ifg(&server, &home)
        .args(["-R", "forker/app", "repo", "sync", "--fork", "-b", "main"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&human.get_output().stdout);
    assert!(stdout.contains("forker/app (target)"), "{stdout}");
    assert!(stdout.contains("upstream/app (source)"), "{stdout}");
    assert!(stdout.contains("bbbbbbbbbbbb"), "{stdout}");

    let json_call = ifg(&server, &home)
        .args([
            "--json",
            "-R",
            "forker/app",
            "repo",
            "sync",
            "--fork",
            "--branch",
            "main",
        ])
        .assert()
        .success();
    assert_eq!(json_output(&json_call), synced);

    // Default branch sends an empty object.
    let up_to_date = json!({
        "source_repository": "upstream/app",
        "target_repository": "forker/app",
        "branch": "main",
        "status": "up_to_date",
        "updated": false,
        "source_sha": "cccc"
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/forker/app/fork/sync"))
        .and(body_json(json!({})))
        .respond_with(ResponseTemplate::new(200).set_body_json(up_to_date.clone()))
        .expect(1)
        .mount(&server)
        .await;
    let assertion = ifg(&server, &home)
        .args(["-R", "forker/app", "repo", "sync", "--fork"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    assert!(stdout.contains("up to date"), "{stdout}");

    // Diverged history is a conflict (exit 1, kind conflict).
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/forker/div/fork/sync"))
        .respond_with(ResponseTemplate::new(409).set_body_json(error_body(
            "CONFLICT",
            "fork and upstream branches have diverged; refusing to overwrite the fork branch",
        )))
        .expect(1)
        .mount(&server)
        .await;
    let conflict = ifg(&server, &home)
        .args(["--json", "-R", "forker/div", "repo", "sync", "--fork"])
        .assert()
        .code(1);
    let stderr = String::from_utf8_lossy(&conflict.get_output().stderr);
    assert!(stderr.contains("diverged"), "{stderr}");
    let report: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(report["error"]["kind"], "conflict");
    assert_eq!(report["error"]["http_status"], 409);

    // Archived fork and read-only cases are auth/permission failures.
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/forker/arch/fork/sync"))
        .respond_with(ResponseTemplate::new(403).set_body_json(error_body(
            "FORBIDDEN",
            "repository is archived; unarchive it before writing",
        )))
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home)
        .args(["-R", "forker/arch", "repo", "sync", "--fork"])
        .assert()
        .code(4);

    // Old server without the route: explicit capability message.
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/old/app/fork/sync"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    let old = ifg(&server, &home)
        .args(["-R", "old/app", "repo", "sync", "--fork"])
        .assert()
        .code(1);
    let stderr = String::from_utf8_lossy(&old.get_output().stderr);
    assert!(
        stderr.contains("does not support server-side fork sync"),
        "{stderr}"
    );
}

#[tokio::test]
async fn sync_without_fork_rejects_structured_output_and_idempotency_keys() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/fork/sync"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(0)
        .mount(&server)
        .await;
    for command in [
        vec!["--json", "-R", "a/r", "repo", "sync"],
        vec![
            "--idempotency-key",
            "k-1",
            "-R",
            "a/r",
            "repo",
            "sync",
            "--fork",
        ],
        vec![
            "--idempotency-key",
            "k-2",
            "-R",
            "a/r",
            "repo",
            "rename",
            "r2",
            "--yes",
        ],
        vec![
            "--idempotency-key",
            "k-3",
            "-R",
            "a/r",
            "repo",
            "archive",
            "--yes",
        ],
    ] {
        let assertion = ifg(&server, &home).args(&command).assert().code(2);
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
        assert!(
            stderr.contains("fork") || stderr.contains("support") || stderr.contains("idempotency"),
            "{command:?}: {stderr}"
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn schema_reports_new_repo_commands_and_effects() {
    let home = TempDir::new().unwrap();
    let output = Command::cargo_bin("ifg")
        .unwrap()
        .env("XDG_CONFIG_HOME", home.path())
        .args(["schema", "repo"])
        .assert()
        .success();
    let doc: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    let subcommands = doc["commands"][0]["subcommands"].as_array().unwrap();
    let find = |name: &str| {
        subcommands
            .iter()
            .find(|item| item["path"][1] == name)
            .unwrap_or_else(|| panic!("missing repo {name}"))
    };
    assert_eq!(find("rename")["effect"], "write");
    assert_eq!(find("rename")["json_supported"], true);
    assert_eq!(find("archive")["effect"], "write");
    assert_eq!(find("unarchive")["json_supported"], true);
    let sync = find("sync");
    assert_eq!(sync["effect"], "write");
    assert_eq!(sync["json_supported"], true);
    let template = find("template");
    let leaves = template["subcommands"].as_array().unwrap();
    let list = leaves
        .iter()
        .find(|item| item["path"][2] == "list")
        .unwrap();
    assert_eq!(list["effect"], "read");
    assert_eq!(list["json_supported"], true);
    let set = leaves.iter().find(|item| item["path"][2] == "set").unwrap();
    assert_eq!(set["effect"], "write");
    assert_eq!(set["accepts_idempotency_key"], false);
}
