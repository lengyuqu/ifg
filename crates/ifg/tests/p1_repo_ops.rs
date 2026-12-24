//! D-group repo operations: refs, commit views, stars/watches, transfer,
//! fork --org, topics, mirrors and autolinks.

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const NEW: &str = "fedcba9876543210fedcba9876543210fedcba98";

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_with(server: &MockServer, home: &TempDir, args: &[&str], stdin: Option<&str>) -> Run {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["-R", "a/r"])
        .args(args);
    if let Some(stdin) = stdin {
        cmd.write_stdin(stdin.to_string());
    }
    let output = cmd.output().unwrap();
    Run {
        code: output.status.code().unwrap(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

fn run(server: &MockServer, home: &TempDir, args: &[&str]) -> Run {
    run_with(server, home, args, None)
}

fn run_in(server: &MockServer, home: &TempDir, dir: &std::path::Path, args: &[&str]) -> Run {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(dir)
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .args(["-R", "a/r"])
        .args(args);
    let output = cmd.output().unwrap();
    Run {
        code: output.status.code().unwrap(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

async fn mount(server: &MockServer, http_method: &str, route: &str, status: u16, body: Value) {
    Mock::given(method(http_method))
        .and(path(route))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(server)
        .await;
}

async fn requests_to(server: &MockServer, route: &str) -> Vec<Request> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|request| request.url.path() == route)
        .collect()
}

fn body_of(request: &Request) -> Value {
    serde_json::from_slice(&request.body).unwrap_or(Value::Null)
}

#[tokio::test]
async fn branch_create_and_rename_preview_send_expected_shas() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/refs/branches",
        201,
        json!({"name": "feature/x", "sha": SHA, "dry_run": false}),
    )
    .await;
    let result = run(
        &server,
        &home,
        &["branch", "create", "feature/x", "--from", "main"],
    );
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    assert!(result
        .stdout
        .contains("Created branch feature/x (0123456789ab)."));
    let requests = requests_to(&server, "/api/v1/repos/a/r/refs/branches").await;
    assert_eq!(requests.len(), 1);
    assert_eq!(
        body_of(&requests[0]),
        json!({"name": "feature/x", "source": "main"})
    );

    // Short vs full refs and a full commit ID are passed through unchanged.
    for source in ["refs/tags/v1", "refs/heads/main", SHA] {
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/a/r/refs/branches"))
            .and(body_json(json!({"name": "feature/x", "source": source})))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(json!({"name": "feature/x", "sha": SHA, "dry_run": false})),
            )
            .mount(&server)
            .await;
        let result = run(
            &server,
            &home,
            &["branch", "create", "feature/x", "--from", source],
        );
        assert_eq!(result.code, 0, "{source}: {}", result.stderr);
    }

    // Rename previews first and pins the real call to the preview SHA.
    let preview = json!({"name": "new", "sha": SHA, "dry_run": true});
    let real = json!({"name": "new", "sha": SHA, "dry_run": false});
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/refs/branches/rename"))
        .and(body_json(
            json!({"name": "old", "new_name": "new", "dry_run": true}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(preview.clone()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/refs/branches/rename"))
        .and(body_json(
            json!({"name": "old", "new_name": "new", "expected_sha": SHA}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(real.clone()))
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &["--json", "branch", "rename", "old", "new", "--yes"],
    );
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    assert_eq!(serde_json::from_str::<Value>(&result.stdout).unwrap(), real);
    let rename_requests = requests_to(&server, "/api/v1/repos/a/r/refs/branches/rename").await;
    assert_eq!(rename_requests.len(), 2);

    // Dry run stops after the preview and needs no confirmation.
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/refs/branches/rename"))
        .and(body_json(
            json!({"name": "old", "new_name": "new", "dry_run": true}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(preview.clone()))
        .mount(&server)
        .await;
    let before = requests_to(&server, "/api/v1/repos/a/r/refs/branches/rename")
        .await
        .len();
    let result = run(
        &server,
        &home,
        &[
            "--no-input",
            "--json",
            "branch",
            "rename",
            "old",
            "new",
            "--dry-run",
        ],
    );
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&result.stdout).unwrap(),
        preview
    );
    let after = requests_to(&server, "/api/v1/repos/a/r/refs/branches/rename")
        .await
        .len();
    assert_eq!(after, before + 1, "a dry run must not send the real rename");

    // A supplied expected SHA that disagrees with the preview fails before writing.
    let result = run(
        &server,
        &home,
        &[
            "branch",
            "rename",
            "old",
            "new",
            "--expected-sha",
            NEW,
            "--yes",
        ],
    );
    assert_eq!(result.code, 1, "stderr {}", result.stderr);
    assert!(
        result.stderr.contains("not at expected"),
        "{}",
        result.stderr
    );
    assert_eq!(
        requests_to(&server, "/api/v1/repos/a/r/refs/branches/rename")
            .await
            .len(),
        before + 2
    );
    assert_eq!(result.stdout, "");
}

#[tokio::test]
async fn tag_create_and_delete_use_preview_sha_and_confirmation() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/refs/tags",
        201,
        json!({"name": "v2", "sha": SHA, "dry_run": false}),
    )
    .await;
    let result = run(&server, &home, &["tag", "create", "v2", "--from", "v1"]);
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    assert!(result.stdout.contains("Created tag v2 (0123456789ab)."));
    let created = requests_to(&server, "/api/v1/repos/a/r/refs/tags").await;
    assert_eq!(body_of(&created[0]), json!({"name": "v2", "source": "v1"}));

    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/refs/tags/delete",
        200,
        json!({"name": "v1", "sha": SHA, "dry_run": true}),
    )
    .await;
    let result = run(
        &server,
        &home,
        &["--no-input", "--json", "tag", "delete", "v1", "--dry-run"],
    );
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    let preview: Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(preview["dry_run"], true);

    // Without confirmation the command fails before any request.
    let before = requests_to(&server, "/api/v1/repos/a/r/refs/tags/delete")
        .await
        .len();
    let refused = run(&server, &home, &["--no-input", "tag", "delete", "v1"]);
    assert_eq!(refused.code, 2, "stderr {}", refused.stderr);
    assert_eq!(
        requests_to(&server, "/api/v1/repos/a/r/refs/tags/delete")
            .await
            .len(),
        before
    );

    let real_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/refs/tags/delete"))
        .and(body_json(json!({"name": "v1", "dry_run": true})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"name": "v1", "sha": SHA, "dry_run": true})),
        )
        .mount(&real_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/refs/tags/delete"))
        .and(body_json(json!({"name": "v1", "expected_sha": SHA})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"name": "v1", "sha": SHA, "dry_run": false})),
        )
        .mount(&real_server)
        .await;
    let result = run(
        &real_server,
        &home,
        &["--json", "tag", "delete", "v1", "--yes"],
    );
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    let value: Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(value["dry_run"], false);
    assert_eq!(value["sha"], SHA);
}

#[tokio::test]
async fn commit_diff_and_signature_render_and_preserve_unknown_status() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let diff = json!({
        "commit_sha": SHA,
        "parent_sha": NEW,
        "files_changed": [
            {"path": "src/lib.rs", "status": "modified", "additions": 2, "deletions": 1,
             "patch": "diff...", "lines": [], "patch_omitted": false}
        ],
        "stats": {"total_additions": 2, "total_deletions": 1, "files_changed": 1},
        "files_truncated": false
    });
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/repos/a/r/commits/{SHA}/diff")))
        .and(query_param("parent", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(diff.clone()))
        .mount(&server)
        .await;
    let json_result = run(
        &server,
        &home,
        &["--json", "commit", "diff", SHA, "--parent", "2"],
    );
    assert_eq!(json_result.code, 0, "stderr {}", json_result.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&json_result.stdout).unwrap(),
        diff
    );
    let human = run(&server, &home, &["commit", "diff", SHA, "--parent", "2"]);
    assert_eq!(human.code, 0, "stderr {}", human.stderr);
    assert!(
        human.stdout.contains("1 file(s) changed, +2 -1"),
        "{}",
        human.stdout
    );
    assert!(
        human.stdout.contains("modified  src/lib.rs"),
        "{}",
        human.stdout
    );

    let unknown = json!({
        "verified": false, "signer_key": null, "signer_name": null,
        "signer_email": null, "status": "unknown"
    });
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/repos/a/r/commits/{SHA}/signature")))
        .respond_with(ResponseTemplate::new(200).set_body_json(unknown.clone()))
        .mount(&server)
        .await;
    let human = run(&server, &home, &["commit", "signature", SHA]);
    assert_eq!(human.code, 0, "stderr {}", human.stderr);
    assert!(human.stdout.contains("unknown"), "{}", human.stdout);
    assert!(human.stdout.contains("unavailable"), "{}", human.stdout);
    assert!(
        !human.stdout.contains("verified (valid)"),
        "{}",
        human.stdout
    );
    let as_json = run(&server, &home, &["--json", "commit", "signature", SHA]);
    assert_eq!(
        serde_json::from_str::<Value>(&as_json.stdout).unwrap(),
        unknown
    );
    let projected = run(
        &server,
        &home,
        &["--json", "--fields", "status", "commit", "signature", SHA],
    );
    assert_eq!(
        serde_json::from_str::<Value>(&projected.stdout).unwrap(),
        json!({"status": "unknown"})
    );

    let unsigned_server = MockServer::start().await;
    mount(
        &unsigned_server,
        "GET",
        &format!("/api/v1/repos/a/r/commits/{SHA}/signature"),
        200,
        json!({"verified": false, "status": "no_signature"}),
    )
    .await;
    let unsigned = run(&unsigned_server, &home, &["commit", "signature", SHA]);
    assert!(
        unsigned.stdout.contains("no signature"),
        "{}",
        unsigned.stdout
    );

    // Invalid hexadecimal input is refused before any request.
    let before = server.received_requests().await.unwrap().len();
    let bad = run(&server, &home, &["commit", "signature", "not-hex"]);
    assert_eq!(bad.code, 2, "stderr {}", bad.stderr);
    assert_eq!(server.received_requests().await.unwrap().len(), before);
}

#[tokio::test]
async fn old_server_lacking_commit_routes_is_reported_as_unsupported() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/repos/a/r/commits/{SHA}/diff")))
        .respond_with(ResponseTemplate::new(404).set_body_string("<html>not found</html>"))
        .mount(&server)
        .await;
    let result = run(&server, &home, &["commit", "diff", SHA]);
    assert_eq!(result.code, 1, "stderr {}", result.stderr);
    assert!(
        result
            .stderr
            .contains("server does not support commit diff"),
        "{}",
        result.stderr
    );
}

#[tokio::test]
async fn star_unstar_watch_and_people_listings_cover_json_and_jsonl() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/starred"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"starred": false})))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/a/r/star"))
        .and(wiremock::matchers::query_param("starred", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"starred": true})))
        .mount(&server)
        .await;
    let result = run(&server, &home, &["--json", "repo", "star"]);
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&result.stdout).unwrap(),
        json!({"starred": true})
    );
    assert_eq!(
        requests_to(&server, "/api/v1/repos/a/r/star").await.len(),
        1
    );

    // Already starred: idempotent, the toggle endpoint is not called again.
    let starred_server = MockServer::start().await;
    mount(
        &starred_server,
        "GET",
        "/api/v1/repos/a/r/starred",
        200,
        json!({"starred": true}),
    )
    .await;
    let result = run(&starred_server, &home, &["--json", "repo", "star"]);
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&result.stdout).unwrap(),
        json!({"starred": true})
    );
    assert!(requests_to(&starred_server, "/api/v1/repos/a/r/star")
        .await
        .is_empty());

    mount(
        &server,
        "DELETE",
        "/api/v1/repos/a/r/star",
        200,
        json!({"starred": false}),
    )
    .await;
    let result = run(&server, &home, &["repo", "unstar"]);
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    assert!(
        result.stdout.contains("Removed star from a/r"),
        "{}",
        result.stdout
    );

    mount(
        &server,
        "PUT",
        "/api/v1/repos/a/r/watch",
        200,
        json!({"watch_state": "ignoring"}),
    )
    .await;
    let result = run(
        &server,
        &home,
        &["--json", "repo", "watch", "--state", "ignoring"],
    );
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    assert_eq!(
        body_of(&requests_to(&server, "/api/v1/repos/a/r/watch").await[0]),
        json!({"state": "ignoring"})
    );
    mount(
        &server,
        "DELETE",
        "/api/v1/repos/a/r/watch",
        200,
        json!({"watch_state": "not_watching"}),
    )
    .await;
    let result = run(&server, &home, &["repo", "unwatch"]);
    assert_eq!(result.code, 0, "stderr {}", result.stderr);

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/stargazers"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"id": 1, "user_id": 7, "username": "alice", "created_at": "2026-01-01T00:00:00Z"},
                {"id": 2, "user_id": 8, "username": "bob", "created_at": "2026-01-02T00:00:00Z"}
            ],
            "pagination": {"page": 1, "per_page": 2, "total": 2, "total_pages": 1, "has_next": false, "has_prev": false}
        })))
        .mount(&server)
        .await;
    let json_result = run(
        &server,
        &home,
        &["--json", "repo", "stargazers", "--limit", "2"],
    );
    assert_eq!(json_result.code, 0, "stderr {}", json_result.stderr);
    let items: Value = serde_json::from_str(&json_result.stdout).unwrap();
    assert_eq!(items.as_array().unwrap().len(), 2);
    assert_eq!(items[0]["username"], "alice");
    let jsonl = run(
        &server,
        &home,
        &[
            "--jsonl",
            "--fields",
            "username",
            "repo",
            "stargazers",
            "--limit",
            "2",
        ],
    );
    assert_eq!(jsonl.code, 0, "stderr {}", jsonl.stderr);
    assert_eq!(
        jsonl.stdout.lines().collect::<Vec<_>>(),
        vec!["{\"username\":\"alice\"}", "{\"username\":\"bob\"}"]
    );
}

#[tokio::test]
async fn transfer_confirms_target_and_prints_local_remote_update() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let moved = json!({
        "id": 5, "owner_id": 1, "name": "r", "is_private": false,
        "default_branch": "main", "stars_count": 0, "forks_count": 0
    });
    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/transfer",
        200,
        moved.clone(),
    )
    .await;
    let refused = run(&server, &home, &["--no-input", "repo", "transfer", "org"]);
    assert_eq!(refused.code, 2, "stderr {}", refused.stderr);
    assert!(server.received_requests().await.unwrap().is_empty());

    // Inside a checkout whose remote points at the old path, the hint names
    // that remote and the new URL.
    let checkout = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .current_dir(checkout.path())
            .args(args)
            .output()
            .unwrap();
        assert!(status.status.success(), "git {args:?}: {:?}", status);
    };
    git(&["init", "-q"]);
    git(&[
        "remote",
        "add",
        "mine",
        &format!("{}/git/a/r.git", server.uri()),
    ]);
    let result = run_in(
        &server,
        &home,
        checkout.path(),
        &["--json", "repo", "transfer", "org", "--yes"],
    );
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&result.stdout).unwrap(),
        moved
    );
    let transfer_requests = requests_to(&server, "/api/v1/repos/a/r/transfer").await;
    assert_eq!(body_of(&transfer_requests[0]), json!({"new_owner": "org"}));
    let human = run_in(
        &server,
        &home,
        checkout.path(),
        &["repo", "transfer", "org", "--yes"],
    );
    assert_eq!(human.code, 0, "stderr {}", human.stderr);
    assert!(
        human.stdout.contains("Transferred a/r to org/r."),
        "{}",
        human.stdout
    );
    assert!(
        human.stdout.contains("git remote set-url mine"),
        "{}",
        human.stdout
    );
    assert!(human.stdout.contains("/git/a/r.git"), "{}", human.stdout);
    assert!(human.stdout.contains("/git/org/r.git"), "{}", human.stdout);

    let denied_server = MockServer::start().await;
    mount(
        &denied_server,
        "POST",
        "/api/v1/repos/a/r/transfer",
        403,
        json!({"error": {"code": "FORBIDDEN", "message": "destination denied", "request_id": null}}),
    )
    .await;
    let denied = run(
        &denied_server,
        &home,
        &["repo", "transfer", "other-org", "--yes"],
    );
    assert_eq!(denied.code, 4, "stderr {}", denied.stderr);
}

#[tokio::test]
async fn fork_org_sends_org_body_and_bodyless_fork_keeps_old_shape() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r",
        200,
        json!({"supports_org_fork":true}),
    )
    .await;
    let forked = json!({"id": 9, "owner_id": 1, "name": "r", "org_id": 3});
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/fork"))
        .and(body_json(json!({"org": "acme"})))
        .respond_with(ResponseTemplate::new(202).set_body_json(forked.clone()))
        .mount(&server)
        .await;
    let result = run(&server, &home, &["--json", "repo", "fork", "--org", "acme"]);
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&result.stdout).unwrap(),
        forked
    );
    let human = run(&server, &home, &["repo", "fork", "--org", "acme"]);
    assert_eq!(human.code, 0, "stderr {}", human.stderr);
    assert!(
        human.stdout.contains("Created fork acme/r."),
        "{}",
        human.stdout
    );

    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/fork"))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({"id": 10, "name": "r"})))
        .mount(&server)
        .await;
    let result = run(&server, &home, &["--json", "repo", "fork"]);
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    let forks = requests_to(&server, "/api/v1/repos/a/r/fork").await;
    assert_eq!(forks.len(), 3);
    assert!(forks[2].body.is_empty(), "bodyless fork must stay bodyless");

    let bad_org = run(&server, &home, &["repo", "fork", "--org", "bad org"]);
    assert_eq!(bad_org.code, 2, "stderr {}", bad_org.stderr);

    let legacy = MockServer::start().await;
    mount(
        &legacy,
        "GET",
        "/api/v1/repos/a/r",
        200,
        json!({"name":"r"}),
    )
    .await;
    let unsupported = run(&legacy, &home, &["repo", "fork", "--org", "acme"]);
    assert_ne!(unsupported.code, 0);
    assert!(unsupported.stderr.contains("no fork was requested"));
    assert!(requests_to(&legacy, "/api/v1/repos/a/r/fork")
        .await
        .is_empty());

    // An older server ignoring the org body returns a personal fork (org_id
    // null); the command must fail instead of reporting an org fork.
    let ignored_server = MockServer::start().await;
    mount(
        &ignored_server,
        "GET",
        "/api/v1/repos/a/r",
        200,
        json!({"supports_org_fork":true}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/fork"))
        .respond_with(
            ResponseTemplate::new(202)
                .set_body_json(json!({"id": 11, "name": "r", "org_id": null})),
        )
        .mount(&ignored_server)
        .await;
    let ignored = run(
        &ignored_server,
        &home,
        &["--json", "repo", "fork", "--org", "acme"],
    );
    assert_eq!(ignored.code, 1, "stderr {}", ignored.stderr);
    assert!(ignored.stdout.is_empty());
    assert!(
        ignored
            .stderr
            .contains("did not place the fork in organization"),
        "{}",
        ignored.stderr
    );
}

#[tokio::test]
async fn repo_edit_topics_and_list_topic_filter_are_validated_before_writing() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 1, "owner_id": 1, "name": "r", "is_private": false,
            "default_branch": "main", "settings_version": "v1",
            "stars_count": 0, "forks_count": 0,
            "topics": ["old", "keep"]
        })))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/a/r"))
        .and(body_json(json!({
            "expected_version": "v1",
            "topics": ["keep", "new", "rust"]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 1, "name": "r", "topics": ["keep", "new", "rust"], "settings_version": "v2"
        })))
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &[
            "--json",
            "repo",
            "edit",
            "--remove-topic",
            "old",
            "--add-topic",
            "new",
            "--add-topic",
            "RUST",
        ],
    );
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    let value: Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(value["topics"], json!(["keep", "new", "rust"]));

    // Invalid topics and conflicting add/remove fail before any request.
    let before = server.received_requests().await.unwrap().len();
    let invalid = run(
        &server,
        &home,
        &["repo", "edit", "--add-topic", "bad topic"],
    );
    assert_eq!(invalid.code, 2, "stderr {}", invalid.stderr);
    let conflict = run(
        &server,
        &home,
        &["repo", "edit", "--add-topic", "x", "--remove-topic", "x"],
    );
    assert_eq!(conflict.code, 2, "stderr {}", conflict.stderr);
    assert_eq!(server.received_requests().await.unwrap().len(), before);

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice"))
        .and(query_param("topic", "rust"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": 1, "owner_id": 1, "name": "match", "is_private": false,
                       "default_branch": "main", "stars_count": 0, "forks_count": 0}],
            "pagination": {"page": 1, "per_page": 30, "total": 1, "total_pages": 1,
                           "has_next": false, "has_prev": false},
            "applied_filters": ["topic"]
        })))
        .mount(&server)
        .await;
    let listed = Command::cargo_bin("ifg")
        .unwrap()
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .args(["--json", "repo", "list", "alice", "--topic", "rust"])
        .assert()
        .success();
    let items: Value = serde_json::from_slice(&listed.get_output().stdout).unwrap();
    assert_eq!(items[0]["name"], "match");

    // Older servers that ignore `topic` omit applied_filters; refuse to
    // silently return unfiltered rows.
    let old_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice"))
        .and(query_param("topic", "rust"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": 1, "name": "unfiltered"}],
            "pagination": {"page": 1, "per_page": 30, "total": 1, "total_pages": 1,
                           "has_next": false, "has_prev": false}
        })))
        .mount(&old_server)
        .await;
    let old = Command::cargo_bin("ifg")
        .unwrap()
        .env("IRONFORGE_URL", old_server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .args(["--json", "repo", "list", "alice", "--topic", "rust"])
        .output()
        .unwrap();
    assert!(!old.status.success());
    assert!(
        String::from_utf8_lossy(&old.stderr).contains("server did not confirm the topic filter"),
        "{}",
        String::from_utf8_lossy(&old.stderr)
    );
}

#[tokio::test]
async fn mirror_config_uses_secure_password_input_and_never_echoes_it() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();

    // Credentials in the URL are refused before any request.
    let rejected = run(
        &server,
        &home,
        &[
            "repo",
            "mirror",
            "set",
            "--url",
            "https://u:secret@example.test/repo.git",
        ],
    );
    assert_eq!(rejected.code, 2, "stderr {}", rejected.stderr);
    assert!(!rejected.stderr.contains("secret"));
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/mirror"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "no mirror configured for this repository",
                      "request_id": null}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/mirror"))
        .and(body_json(json!({
            "url": "http://127.0.0.1:9/upstream.git",
            "username": "reader",
            "password": "mirror-secret-value",
            "sync_interval_seconds": 3600
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 1, "repo_id": 1, "url": "http://127.0.0.1:9/upstream.git",
            "username": "reader", "has_password": true, "sync_interval_seconds": 3600,
            "status": "active", "last_sync_at": null, "last_sync_error": null
        })))
        .mount(&server)
        .await;
    // Even if an older server echoes password_encrypted, the CLI strips it.
    let legacy_server = MockServer::start().await;
    mount(
        &legacy_server,
        "GET",
        "/api/v1/repos/a/r/mirror",
        200,
        json!({
            "url": "http://127.0.0.1:9/upstream.git",
            "password_encrypted": "ciphertext-blob",
            "status": "active"
        }),
    )
    .await;
    let legacy = run(
        &legacy_server,
        &home,
        &["--json", "repo", "mirror", "status"],
    );
    assert_eq!(legacy.code, 0, "stderr {}", legacy.stderr);
    assert!(!legacy.stdout.contains("ciphertext-blob"));
    let legacy_value: Value = serde_json::from_str(&legacy.stdout).unwrap();
    assert!(legacy_value.get("password_encrypted").is_none());
    assert_eq!(legacy_value["has_password"], true);

    let created = run_with(
        &server,
        &home,
        &[
            "--json",
            "repo",
            "mirror",
            "set",
            "--url",
            "http://127.0.0.1:9/upstream.git",
            "--username",
            "reader",
            "--password-stdin",
            "--interval",
            "3600",
        ],
        Some("mirror-secret-value\n"),
    );
    assert_eq!(created.code, 0, "stderr {}", created.stderr);
    assert!(!created.stdout.contains("mirror-secret-value"));
    assert!(!created.stderr.contains("mirror-secret-value"));
    let value: Value = serde_json::from_str(&created.stdout).unwrap();
    assert_eq!(value["has_password"], true);

    // Updating an existing mirror sends only the changed fields.
    let update_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/mirror"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "url": "http://127.0.0.1:9/upstream.git", "sync_interval_seconds": 3600,
            "status": "active", "has_password": true
        })))
        .mount(&update_server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/a/r/mirror"))
        .and(body_json(json!({"sync_interval_seconds": 60})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "url": "http://127.0.0.1:9/upstream.git", "sync_interval_seconds": 60,
            "status": "active", "has_password": true
        })))
        .mount(&update_server)
        .await;
    let updated = run(
        &update_server,
        &home,
        &["--json", "repo", "mirror", "set", "--interval", "60"],
    );
    assert_eq!(updated.code, 0, "stderr {}", updated.stderr);

    mount(
        &update_server,
        "POST",
        "/api/v1/repos/a/r/mirror/sync",
        200,
        json!({"status": "sync_triggered"}),
    )
    .await;
    let synced = run(&update_server, &home, &["--json", "repo", "mirror", "sync"]);
    assert_eq!(synced.code, 0, "stderr {}", synced.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&synced.stdout).unwrap()["status"],
        "sync_triggered"
    );

    let refused_delete = run(
        &update_server,
        &home,
        &["--no-input", "repo", "mirror", "delete"],
    );
    assert_eq!(refused_delete.code, 2, "stderr {}", refused_delete.stderr);
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/a/r/mirror"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&update_server)
        .await;
    let deleted = run(
        &update_server,
        &home,
        &["--json", "repo", "mirror", "delete", "--yes"],
    );
    assert_eq!(deleted.code, 0, "stderr {}", deleted.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&deleted.stdout).unwrap(),
        json!({"deleted": true})
    );
}

#[tokio::test]
async fn push_mirror_set_status_sync_and_delete() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let configured = json!({
        "id": 1, "repo_id": 1, "url": "http://127.0.0.1:9/target.git",
        "push_tags": false, "trigger_mode": "manual", "status": "active",
        "last_push_at": null, "last_push_error": null
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/push-mirror"))
        .and(body_json(json!({
            "url": "http://127.0.0.1:9/target.git",
            "push_tags": false,
            "trigger_mode": "manual"
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(configured.clone()))
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &[
            "--json",
            "repo",
            "push-mirror",
            "set",
            "--url",
            "http://127.0.0.1:9/target.git",
            "--push-tags=false",
            "--trigger-mode",
            "manual",
        ],
    );
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&result.stdout).unwrap(),
        configured
    );

    // Changing only status uses PATCH and does not reconfigure the URL.
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/push-mirror"))
        .respond_with(ResponseTemplate::new(200).set_body_json(configured.clone()))
        .mount(&server)
        .await;
    let mut paused = configured.clone();
    paused["status"] = json!("paused");
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/a/r/push-mirror"))
        .and(body_json(json!({"status": "paused"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(paused.clone()))
        .mount(&server)
        .await;
    let result = run(
        &server,
        &home,
        &["--json", "repo", "push-mirror", "set", "--status", "paused"],
    );
    assert_eq!(result.code, 0, "stderr {}", result.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&result.stdout).unwrap(),
        paused
    );

    mount(
        &server,
        "GET",
        "/api/v1/repos/a/r/push-mirror",
        200,
        configured.clone(),
    )
    .await;
    let status = run(&server, &home, &["--json", "repo", "push-mirror", "status"]);
    assert_eq!(status.code, 0, "stderr {}", status.stderr);
    mount(
        &server,
        "POST",
        "/api/v1/repos/a/r/push-mirror/sync",
        200,
        json!({"status": "pushed"}),
    )
    .await;
    let sync = run(&server, &home, &["--json", "repo", "push-mirror", "sync"]);
    assert_eq!(sync.code, 0, "stderr {}", sync.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&sync.stdout).unwrap()["status"],
        "pushed"
    );
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/a/r/push-mirror"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let deleted = run(&server, &home, &["repo", "push-mirror", "delete", "--yes"]);
    assert_eq!(deleted.code, 0, "stderr {}", deleted.stderr);
}

#[tokio::test]
async fn autolink_crud_previews_confirms_and_rejects_bad_input() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let rule = json!({
        "id": 4, "key_prefix": "TN", "url_template": "https://tracker.test/{number}",
        "is_alphanumeric": false
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/autolinks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([rule.clone()])))
        .mount(&server)
        .await;
    let listed = run(&server, &home, &["--json", "repo", "autolink", "list"]);
    assert_eq!(listed.code, 0, "stderr {}", listed.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&listed.stdout).unwrap(),
        json!([rule])
    );

    // Local validation refuses bad templates before any request.
    let before = server.received_requests().await.unwrap().len();
    let invalid = run(
        &server,
        &home,
        &[
            "repo",
            "autolink",
            "add",
            "BAD",
            "https://tracker.test/no-placeholder",
        ],
    );
    assert_eq!(invalid.code, 2, "stderr {}", invalid.stderr);
    let with_creds = run(
        &server,
        &home,
        &[
            "repo",
            "autolink",
            "add",
            "OK",
            "https://user:pw@tracker.test/{number}",
        ],
    );
    assert_eq!(with_creds.code, 2, "stderr {}", with_creds.stderr);
    assert_eq!(server.received_requests().await.unwrap().len(), before);

    // Preview only: one dry-run call, no confirmation needed.
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/autolinks"))
        .and(body_json(json!({
            "key_prefix": "TN",
            "url_template": "https://tracker.test/{number}",
            "is_alphanumeric": false,
            "dry_run": true
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "dry_run": true,
            "would_create": {"id": 0, "key_prefix": "TN",
                             "url_template": "https://tracker.test/{number}",
                             "is_alphanumeric": false}
        })))
        .mount(&server)
        .await;
    let preview = run(
        &server,
        &home,
        &[
            "--json",
            "repo",
            "autolink",
            "add",
            "TN",
            "https://tracker.test/{number}",
            "--dry-run",
        ],
    );
    assert_eq!(preview.code, 0, "stderr {}", preview.stderr);
    let value: Value = serde_json::from_str(&preview.stdout).unwrap();
    assert_eq!(value["dry_run"], true);
    assert_eq!(value["would_create"]["key_prefix"], "TN");
    assert_eq!(
        requests_to(&server, "/api/v1/repos/a/r/autolinks")
            .await
            .iter()
            .filter(|request| request.method == "POST")
            .count(),
        1
    );

    // Without confirmation non-interactive input fails before any write.
    let refused = run(
        &server,
        &home,
        &[
            "--no-input",
            "repo",
            "autolink",
            "add",
            "TN",
            "https://tracker.test/{number}",
        ],
    );
    assert_eq!(refused.code, 2, "stderr {}", refused.stderr);
    assert_eq!(
        requests_to(&server, "/api/v1/repos/a/r/autolinks")
            .await
            .iter()
            .filter(|request| request.method == "POST")
            .count(),
        1
    );

    // Real add validates with a dry run first, then writes.
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/autolinks"))
        .and(body_json(json!({
            "key_prefix": "TN",
            "url_template": "https://tracker.test/{number}",
            "is_alphanumeric": false
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 5, "key_prefix": "TN",
            "url_template": "https://tracker.test/{number}", "is_alphanumeric": false
        })))
        .mount(&server)
        .await;
    let added = run(
        &server,
        &home,
        &[
            "--json",
            "repo",
            "autolink",
            "add",
            "TN",
            "https://tracker.test/{number}",
            "--yes",
        ],
    );
    assert_eq!(added.code, 0, "stderr {}", added.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&added.stdout).unwrap()["id"],
        5
    );
    assert_eq!(
        requests_to(&server, "/api/v1/repos/a/r/autolinks")
            .await
            .iter()
            .filter(|request| request.method == "POST")
            .count(),
        3
    );

    // Delete previews with a query flag and deletes only after confirmation.
    let delete_route = "/api/v1/repos/a/r/autolinks/5";
    Mock::given(method("DELETE"))
        .and(path(delete_route))
        .and(query_param("dry_run", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "dry_run": true,
            "would_delete": {"id": 5, "key_prefix": "TN",
                             "url_template": "https://tracker.test/{number}",
                             "is_alphanumeric": false}
        })))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(delete_route))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 5, "deleted": true})))
        .mount(&server)
        .await;
    let preview_delete = run(
        &server,
        &home,
        &[
            "--no-input",
            "--json",
            "repo",
            "autolink",
            "delete",
            "5",
            "--dry-run",
        ],
    );
    assert_eq!(preview_delete.code, 0, "stderr {}", preview_delete.stderr);
    let refused_delete = run(
        &server,
        &home,
        &["--no-input", "repo", "autolink", "delete", "5"],
    );
    assert_eq!(refused_delete.code, 2, "stderr {}", refused_delete.stderr);
    let deleted = run(
        &server,
        &home,
        &["--json", "repo", "autolink", "delete", "5", "--yes"],
    );
    assert_eq!(deleted.code, 0, "stderr {}", deleted.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&deleted.stdout).unwrap(),
        json!({"id": 5, "deleted": true})
    );

    // Edit requires at least one field and previews first.
    let no_fields = run(&server, &home, &["repo", "autolink", "edit", "5"]);
    assert_eq!(no_fields.code, 2, "stderr {}", no_fields.stderr);
    let edit_route = "/api/v1/repos/a/r/autolinks/5";
    Mock::given(method("PATCH"))
        .and(path(edit_route))
        .and(body_json(json!({"key_prefix": "TICKET", "dry_run": true})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "dry_run": true, "would_update": {"id": 5, "key_prefix": "TICKET",
                "url_template": "https://tracker.test/{number}", "is_alphanumeric": false}
        })))
        .mount(&server)
        .await;
    let edit_preview = run(
        &server,
        &home,
        &[
            "--json",
            "repo",
            "autolink",
            "edit",
            "5",
            "--key-prefix",
            "TICKET",
            "--dry-run",
        ],
    );
    assert_eq!(edit_preview.code, 0, "stderr {}", edit_preview.stderr);

    // Old servers without the routes return an unsupported message.
    let old = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/autolinks"))
        .respond_with(ResponseTemplate::new(404).set_body_string("<html>no</html>"))
        .mount(&old)
        .await;
    let unsupported = run(&old, &home, &["repo", "autolink", "list"]);
    assert_eq!(unsupported.code, 1, "stderr {}", unsupported.stderr);
    assert!(
        unsupported
            .stderr
            .contains("server does not support repository autolinks"),
        "{}",
        unsupported.stderr
    );

    // Real servers without the route may return the SPA HTML page with 200.
    let html_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/autolinks"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<!doctype html><html></html>"))
        .mount(&html_server)
        .await;
    let html = run(&html_server, &home, &["--json", "repo", "autolink", "list"]);
    assert_eq!(html.code, 1, "stderr {}", html.stderr);
    assert!(
        html.stderr
            .contains("server does not support repository autolinks"),
        "{}",
        html.stderr
    );
}

#[tokio::test]
async fn schema_reports_new_commands_effects_and_structured_support() {
    let home = TempDir::new().unwrap();
    for (path, effect, json_ok) in [
        (vec!["branch", "create"], "write", true),
        (vec!["branch", "rename"], "write", true),
        (vec!["tag", "create"], "write", true),
        (vec!["tag", "delete"], "destructive", true),
        (vec!["commit", "diff"], "read", true),
        (vec!["commit", "signature"], "read", true),
        (vec!["repo", "star"], "write", true),
        (vec!["repo", "unstar"], "write", true),
        (vec!["repo", "watch"], "write", true),
        (vec!["repo", "unwatch"], "write", true),
        (vec!["repo", "stargazers"], "read", true),
        (vec!["repo", "watchers"], "read", true),
        (vec!["repo", "transfer"], "write", true),
        (vec!["repo", "mirror", "set"], "write", true),
        (vec!["repo", "mirror", "sync"], "write", true),
        (vec!["repo", "mirror", "delete"], "destructive", true),
        (vec!["repo", "push-mirror", "set"], "write", true),
        (vec!["repo", "push-mirror", "sync"], "write", true),
        (vec!["repo", "autolink", "add"], "write", true),
        (vec!["repo", "autolink", "edit"], "write", true),
        (vec!["repo", "autolink", "delete"], "destructive", true),
    ] {
        let mut cmd = Command::cargo_bin("ifg").unwrap();
        cmd.current_dir(home.path())
            .env("XDG_CONFIG_HOME", home.path())
            .env("IRONFORGE_URL", "http://127.0.0.1:9")
            .env_remove("IRONFORGE_PAT")
            .args(["schema"])
            .args(&path);
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{path:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
        let node = &doc["commands"][0];
        assert_eq!(node["effect"], effect, "{path:?}: {node}");
        assert_eq!(node["json_supported"], json_ok, "{path:?}: {node}");
    }
}
