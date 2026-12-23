//! P2 group B CLI regression tests: `repo deploy-key …` and `ruleset …`.
//!
//! These run against wiremock and check request shapes, local validation
//! (private/empty/multiple keys, kind-specific rule fields), confirmation and
//! `--no-input` boundaries, JSON annotations that distinguish IronForge
//! protection rules from GitHub rulesets, and structured output options.

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA test@example";

fn ifg(server: &MockServer, home: &TempDir, args: &[&str]) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["-R", "a/r"])
        .args(args);
    command
}

fn stdout_json(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("stdout is one JSON document")
}

fn branch_rule(id: i64) -> Value {
    json!({
        "id": id,
        "repo_id": 9,
        "branch_name": "main",
        "require_pr": true,
        "require_status_check": false,
        "required_status_checks": null,
        "require_approval": false,
        "required_approvals": null,
        "allow_force_push": false,
        "require_signed_commits": false,
        "allowed_push_user_ids": null,
        "created_at": "2026-12-20T00:00:00Z",
        "updated_at": "2026-12-20T00:00:00Z"
    })
}

fn tag_rule(id: i64) -> Value {
    json!({
        "id": id,
        "pattern": "v*",
        "allowed_user_ids": [5],
        "created_at": "2026-12-20T00:00:00Z",
        "updated_at": "2026-12-20T00:00:00Z"
    })
}

fn deploy_key(id: i64, read_only: bool) -> Value {
    json!({
        "id": id,
        "title": "deploy",
        "public_key": KEY,
        "fingerprint": "SHA256:abc123",
        "read_only": read_only,
        "created_by_id": 7,
        "created_at": "2026-12-20T00:00:00Z",
        "last_used_at": null
    })
}

fn preflight_response(decision: &str) -> Value {
    json!({
        "model": "ironforge_protection",
        "github_ruleset_equivalent": false,
        "kind": "branch",
        "name": "main",
        "ref": "refs/heads/main",
        "action": "push",
        "decision": decision,
        "reasons": [{
            "code": "branch_protection",
            "source": "branch_protection",
            "message": "push to protected branch 'main' is not allowed; open a pull request instead",
            "rule_id": 1,
            "rule_pattern": "main"
        }],
        "unknowns": [{
            "code": "signed_commit_verification",
            "source": "branch_protection",
            "message": "rule 'main' requires cryptographically signed commits",
            "rule_id": 1,
            "rule_pattern": "main"
        }],
        "matched_rules": [{
            "id": 1,
            "branch_name": "main",
            "kind": "branch",
            "model": "ironforge_branch_protection",
            "github_ruleset_equivalent": false,
            "allowlisted": false
        }],
        "requirements": [{
            "requirement": "require_pr",
            "value": true,
            "applies_to": ["push", "direct_commit"],
            "bypassable_by_allowlist": true,
            "actor_allowlisted": false,
            "effective": true,
            "rule_id": 1,
            "rule_pattern": "main"
        }],
        "viewer": {
            "authenticated": true,
            "user_id": 7,
            "can_read": true,
            "can_write": true,
            "can_admin": false,
            "allowlisted": false,
            "repository_archived": false,
            "token": {
                "type": "pat",
                "scopes": "repo:write",
                "branch_limited": true,
                "ref_allowlist": ["feature/*"]
            }
        },
        "merge": {
            "evaluated": false,
            "decision": "unknown",
            "rule_matching": "first_matching_rule",
            "rule": {"id": 1, "pattern": "main"},
            "requirements": [{
                "requirement": "required_approvals",
                "value": 1,
                "rule_id": 1,
                "rule_pattern": "main"
            }],
            "unknowns": [{
                "code": "pr_readiness_not_evaluated",
                "message": "run ifg pr readiness"
            }],
            "reason": "PR merge gates depend on the pull request"
        }
    })
}

#[tokio::test]
async fn deploy_key_list_and_view_show_fingerprint_permission_and_last_use() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/keys"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            deploy_key(4, true),
            {
                "id": 5,
                "title": "writer",
                "public_key": KEY,
                "fingerprint": "SHA256:def456",
                "read_only": false,
                "created_by_id": 7,
                "created_at": "2026-12-20T00:00:00Z",
                "last_used_at": "2026-12-21T10:00:00Z"
            }
        ])))
        .mount(&server)
        .await;

    let listed = ifg(&server, &home, &["repo", "deploy-key", "list"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&listed.get_output().stdout);
    assert!(text.contains("FINGERPRINT"), "{text}");
    assert!(text.contains("SHA256:abc123"), "{text}");
    assert!(text.contains("read-only"), "{text}");
    assert!(text.contains("read-write"), "{text}");
    assert!(text.contains("never"), "{text}");

    let json_output = ifg(&server, &home, &["--json", "repo", "deploy-key", "list"])
        .assert()
        .success();
    let value = stdout_json(json_output.get_output());
    assert_eq!(value[0]["fingerprint"], "SHA256:abc123");
    assert_eq!(value[1]["read_only"], false);

    let viewed = ifg(
        &server,
        &home,
        &["--json", "repo", "deploy-key", "view", "5"],
    )
    .assert()
    .success();
    assert_eq!(stdout_json(viewed.get_output())["title"], "writer");

    let missing = ifg(&server, &home, &["repo", "deploy-key", "view", "99"])
        .assert()
        .code(8);
    assert!(String::from_utf8_lossy(&missing.get_output().stderr).contains("not found"));
}

#[tokio::test]
async fn deploy_key_add_defaults_read_only_and_requires_explicit_allow_write() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/keys"))
        .and(body_json(json!({
            "title": "ci reader",
            "public_key": KEY,
            "read_only": true
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(deploy_key(1, true)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/keys"))
        .and(body_json(json!({
            "title": "ci writer",
            "public_key": KEY,
            "read_only": false
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(deploy_key(2, false)))
        .expect(1)
        .mount(&server)
        .await;

    let key_file = home.path().join("key.pub");
    std::fs::write(&key_file, format!("{KEY}\n")).unwrap();
    let added = ifg(
        &server,
        &home,
        &[
            "repo",
            "deploy-key",
            "add",
            key_file.to_str().unwrap(),
            "--title",
            "ci reader",
        ],
    )
    .assert()
    .success();
    let text = String::from_utf8_lossy(&added.get_output().stdout);
    assert!(text.contains("SHA256:abc123"), "{text}");
    assert!(text.contains("read-only"), "{text}");

    let json_output = ifg(
        &server,
        &home,
        &[
            "--json",
            "repo",
            "deploy-key",
            "add",
            "-",
            "--title",
            "ci writer",
            "--allow-write",
        ],
    )
    .write_stdin(format!("{KEY}\n"))
    .assert()
    .success();
    assert_eq!(stdout_json(json_output.get_output())["read_only"], false);
}

#[tokio::test]
async fn deploy_key_add_rejects_private_empty_and_multiple_inputs_without_echoing() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let cases = vec![
        String::new(),
        "   \n".to_string(),
        "-----BEGIN OPENSSH PRIVATE KEY-----\nSUPER-SECRET-PRIVATE-MATERIAL\n-----END OPENSSH PRIVATE KEY-----\n".to_string(),
        format!("{KEY}\n{KEY}\n"),
        format!("{KEY} ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQC7SUPERSECRET\n"),
    ];
    for input in cases {
        let result = ifg(
            &server,
            &home,
            &["repo", "deploy-key", "add", "-", "--title", "bad"],
        )
        .write_stdin(input)
        .assert()
        .code(2);
        let stderr = String::from_utf8_lossy(&result.get_output().stderr).into_owned();
        assert!(
            !stderr.contains("AAAAC3NzaC1lZDI1NTE5")
                && !stderr.contains("SUPER-SECRET")
                && !stderr.contains("PRIVATE MATERIAL"),
            "error echoed key material: {stderr}"
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    // A duplicate public key reported by the server is surfaced as an error
    // without printing the key material.
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/keys"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "error": {"code": "CONFLICT", "message": "this SSH key is already registered"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let duplicate = ifg(
        &server,
        &home,
        &["--json", "repo", "deploy-key", "add", "-", "--title", "dup"],
    )
    .write_stdin(format!("{KEY}\n"))
    .assert()
    .code(1);
    let stderr = String::from_utf8_lossy(&duplicate.get_output().stderr).into_owned();
    assert!(stderr.contains("already registered"), "{stderr}");
    assert!(!stderr.contains("AAAAC3NzaC1lZDI1NTE5"), "{stderr}");
}

#[tokio::test]
async fn deploy_key_delete_is_repo_scoped_and_requires_confirmation_or_yes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/keys"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([deploy_key(4, true)])))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/a/r/keys/4"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/a/r/keys/99"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&server)
        .await;

    // Cross-repo / unknown ID: not found, no confirmation, no DELETE.
    let missing = ifg(
        &server,
        &home,
        &["--no-input", "repo", "deploy-key", "delete", "99"],
    )
    .assert()
    .code(8);
    assert!(String::from_utf8_lossy(&missing.get_output().stderr).contains("not found"));

    // --no-input without --yes refuses before any write.
    let refused = ifg(
        &server,
        &home,
        &["--no-input", "repo", "deploy-key", "delete", "4"],
    )
    .assert()
    .code(2);
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
    assert!(stderr.contains("--no-input"), "{stderr}");
    assert!(stderr.contains("--yes"), "{stderr}");

    let deleted = ifg(
        &server,
        &home,
        &[
            "--json",
            "--no-input",
            "repo",
            "deploy-key",
            "delete",
            "4",
            "--yes",
        ],
    )
    .assert()
    .success();
    assert_eq!(
        stdout_json(deleted.get_output()),
        json!({"id": 4, "deleted": true})
    );
}

#[tokio::test]
async fn ruleset_list_and_view_distinguish_branch_and_tag_and_gh_model() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/branches/protection"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([branch_rule(1)])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/tags/protection"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([tag_rule(1)])))
        .mount(&server)
        .await;

    let all = ifg(&server, &home, &["--json", "ruleset", "list"])
        .assert()
        .success();
    let value = stdout_json(all.get_output());
    let items = value.as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["kind"], "branch");
    assert_eq!(items[0]["model"], "ironforge_branch_protection");
    assert_eq!(items[0]["github_ruleset_equivalent"], false);
    assert_eq!(items[0]["branch_name"], "main");
    assert_eq!(items[1]["kind"], "tag");
    assert_eq!(items[1]["model"], "ironforge_tag_protection");
    assert_eq!(items[1]["github_ruleset_equivalent"], false);
    assert_eq!(items[1]["pattern"], "v*");

    let only_tag = ifg(
        &server,
        &home,
        &["--json", "ruleset", "list", "--kind", "tag"],
    )
    .assert()
    .success();
    let items = stdout_json(only_tag.get_output());
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["kind"], "tag");

    let human = ifg(&server, &home, &["ruleset", "list"]).assert().success();
    let text = String::from_utf8_lossy(&human.get_output().stdout);
    assert!(text.contains("KIND"), "{text}");
    assert!(text.contains("branch"), "{text}");
    assert!(text.contains("tag"), "{text}");

    // IDs collide across kinds: viewing tag #1 must return the tag rule even
    // though branch #1 exists.
    let viewed_tag = ifg(
        &server,
        &home,
        &["--json", "ruleset", "view", "1", "--kind", "tag"],
    )
    .assert()
    .success();
    let tag = stdout_json(viewed_tag.get_output());
    assert_eq!(tag["kind"], "tag");
    assert_eq!(tag["pattern"], "v*");
    assert_eq!(tag["github_ruleset_equivalent"], false);

    // A missing ID is not found within the selected kind.
    let missing = ifg(&server, &home, &["ruleset", "view", "99", "--kind", "tag"])
        .assert()
        .code(8);
    assert!(String::from_utf8_lossy(&missing.get_output().stderr).contains("not found"));
}

#[tokio::test]
async fn ruleset_check_passes_through_preflight_and_prints_all_sections() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/protection/check"))
        .respond_with(ResponseTemplate::new(200).set_body_json(preflight_response("denied")))
        .expect(2)
        .mount(&server)
        .await;

    let json = ifg(
        &server,
        &home,
        &[
            "--json",
            "ruleset",
            "check",
            "release/1.0",
            "--kind",
            "branch",
            "--action",
            "direct-commit",
        ],
    )
    .assert()
    .success();
    let value = stdout_json(json.get_output());
    assert_eq!(value["decision"], "denied");
    assert_eq!(value["model"], "ironforge_protection");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let url = url::Url::parse(requests[0].url.as_str()).unwrap();
    let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(pairs.get("kind").map(String::as_str), Some("branch"));
    assert_eq!(
        pairs.get("ref_name").map(String::as_str),
        Some("release/1.0")
    );
    assert_eq!(
        pairs.get("action").map(String::as_str),
        Some("direct_commit")
    );

    let human = ifg(&server, &home, &["ruleset", "check", "main"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&human.get_output().stdout);
    assert!(text.contains("Decision: DENIED"), "{text}");
    assert!(text.contains("Rejection reasons:"), "{text}");
    assert!(text.contains("Matched rules (1):"), "{text}");
    assert!(text.contains("Applies to:"), "{text}");
    assert!(text.contains("Effective requirements:"), "{text}");
    assert!(text.contains("Unknowns:"), "{text}");
    assert!(text.contains("Merge: unknown"), "{text}");
    assert!(text.contains("branch-limited: true"), "{text}");
}

#[tokio::test]
async fn ruleset_check_rejects_tag_direct_commit_and_explains_old_server() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let refused = ifg(
        &server,
        &home,
        &[
            "ruleset",
            "check",
            "v1",
            "--kind",
            "tag",
            "--action",
            "direct-commit",
        ],
    )
    .assert()
    .code(2);
    assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains("branches only"));
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/protection/check"))
        .respond_with(ResponseTemplate::new(404).set_body_string("<html>not found</html>"))
        .expect(1)
        .mount(&server)
        .await;
    let old = ifg(&server, &home, &["ruleset", "check", "main"])
        .assert()
        .code(1);
    let stderr = String::from_utf8_lossy(&old.get_output().stderr);
    assert!(
        stderr.contains("server does not support protection preflight"),
        "{stderr}"
    );
}

#[tokio::test]
async fn ruleset_create_builds_branch_and_tag_bodies_and_validates_before_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/branches/protection"))
        .and(body_json(json!({
            "branch_name": "release/*",
            "require_pr": true,
            "required_status_checks": ["ci", "lint"],
            "require_approval": true,
            "required_approvals": 2,
            "allowed_push_user_ids": [5, 8]
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(branch_rule(3)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/a/r/tags/protection"))
        .and(body_json(json!({
            "pattern": "v*",
            "allowed_user_ids": [5]
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(tag_rule(3)))
        .expect(1)
        .mount(&server)
        .await;

    let branch = ifg(
        &server,
        &home,
        &[
            "--json",
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "release/*",
            "--require-pr",
            "--required-status-check",
            "ci",
            "--required-status-check",
            "lint",
            "--require-approval",
            "--required-approvals",
            "2",
            "--allowed-push-user",
            "5",
            "--allowed-push-user",
            "8",
        ],
    )
    .assert()
    .success();
    let created = stdout_json(branch.get_output());
    assert_eq!(created["kind"], "branch");
    assert_eq!(created["model"], "ironforge_branch_protection");
    assert_eq!(created["github_ruleset_equivalent"], false);

    let tag = ifg(
        &server,
        &home,
        &[
            "--json",
            "ruleset",
            "create",
            "--kind",
            "tag",
            "--pattern",
            "v*",
            "--allowed-user",
            "5",
        ],
    )
    .assert()
    .success();
    assert_eq!(stdout_json(tag.get_output())["kind"], "tag");

    // Kind-specific options and invalid patterns fail before any request.
    for args in [
        vec![
            "ruleset",
            "create",
            "--kind",
            "tag",
            "--pattern",
            "v*",
            "--require-pr",
        ],
        vec![
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "main",
            "--allowed-user",
            "5",
        ],
        vec![
            "ruleset",
            "create",
            "--kind",
            "tag",
            "--pattern",
            "refs/tags/v*",
        ],
        vec![
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "bad pattern",
        ],
    ] {
        ifg(&server, &home, &args).assert().code(2);
    }
}

#[tokio::test]
async fn ruleset_edit_preserves_unspecified_fields_and_guards_overwrites() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/branches/protection"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([branch_rule(1)])))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/a/r/branches/protection/1"))
        .and(body_json(json!({"require_pr": false})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 1,
            "branch_name": "main",
            "require_pr": false,
            "require_status_check": false,
            "required_status_checks": null,
            "require_approval": false,
            "required_approvals": null,
            "allow_force_push": false,
            "require_signed_commits": false,
            "allowed_push_user_ids": null,
            "created_at": "2026-12-20T00:00:00Z",
            "updated_at": "2026-12-21T00:00:00Z"
        })))
        .expect(1)
        .mount(&server)
        .await;

    // --no-input without --yes refuses before PATCH (GET is read-only).
    let refused = ifg(
        &server,
        &home,
        &[
            "--no-input",
            "ruleset",
            "edit",
            "1",
            "--kind",
            "branch",
            "--no-require-pr",
        ],
    )
    .assert()
    .code(2);
    assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains("--yes"));

    // No field changes -> usage error before any request.
    let empty = ifg(
        &server,
        &home,
        &["ruleset", "edit", "1", "--kind", "branch"],
    )
    .assert()
    .code(2);
    assert!(String::from_utf8_lossy(&empty.get_output().stderr).contains("at least one field"));

    let edited = ifg(
        &server,
        &home,
        &[
            "--json",
            "--no-input",
            "ruleset",
            "edit",
            "1",
            "--kind",
            "branch",
            "--no-require-pr",
            "--yes",
        ],
    )
    .assert()
    .success();
    let value = stdout_json(edited.get_output());
    assert_eq!(value["kind"], "branch");
    assert_eq!(value["concurrency"], "unchecked_last_write_wins");
    assert_eq!(value["require_pr"], false);

    // Tag edit sends the full allowed_user_ids list the server requires.
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/tags/protection"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([tag_rule(1)])))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/a/r/tags/protection/1"))
        .and(body_json(json!({"allowed_user_ids": []})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 1,
            "pattern": "v*",
            "allowed_user_ids": [],
            "created_at": "2026-12-20T00:00:00Z",
            "updated_at": "2026-12-21T00:00:00Z"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let cleared = ifg(
        &server,
        &home,
        &[
            "--json",
            "--no-input",
            "ruleset",
            "edit",
            "1",
            "--kind",
            "tag",
            "--clear-allowed-users",
            "--yes",
        ],
    )
    .assert()
    .success();
    assert_eq!(
        stdout_json(cleared.get_output())["allowed_user_ids"],
        json!([])
    );

    // Tag edit with only a tag pattern cannot rename it: no field to change.
    let tag_empty = ifg(&server, &home, &["ruleset", "edit", "1", "--kind", "tag"])
        .assert()
        .code(2);
    assert!(String::from_utf8_lossy(&tag_empty.get_output().stderr).contains("at least one field"));
}

#[tokio::test]
async fn ruleset_delete_requires_confirmation_and_checks_kind_scoped_id() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/branches/protection"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([branch_rule(1)])))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/a/r/branches/protection/1"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/a/r/branches/protection/99"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&server)
        .await;

    let missing = ifg(
        &server,
        &home,
        &["--no-input", "ruleset", "delete", "99", "--kind", "branch"],
    )
    .assert()
    .code(8);
    assert!(String::from_utf8_lossy(&missing.get_output().stderr).contains("not found"));

    let refused = ifg(
        &server,
        &home,
        &["--no-input", "ruleset", "delete", "1", "--kind", "branch"],
    )
    .assert()
    .code(2);
    assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains("--yes"));

    let deleted = ifg(
        &server,
        &home,
        &[
            "--json",
            "--no-input",
            "ruleset",
            "delete",
            "1",
            "--kind",
            "branch",
            "--yes",
        ],
    )
    .assert()
    .success();
    assert_eq!(
        stdout_json(deleted.get_output()),
        json!({"kind": "branch", "id": 1, "deleted": true})
    );
}

#[test]
fn schema_reports_effects_and_structured_output_for_new_commands() {
    let home = TempDir::new().unwrap();
    for (path, effect, json_supported) in [
        (vec!["repo", "deploy-key", "list"], "read", true),
        (vec!["repo", "deploy-key", "view"], "read", true),
        (vec!["repo", "deploy-key", "add"], "write", true),
        (vec!["repo", "deploy-key", "delete"], "destructive", true),
        (vec!["ruleset", "list"], "read", true),
        (vec!["ruleset", "view"], "read", true),
        (vec!["ruleset", "check"], "read", true),
        (vec!["ruleset", "create"], "write", true),
        (vec!["ruleset", "edit"], "write", true),
        (vec!["ruleset", "delete"], "destructive", true),
    ] {
        let mut command = Command::cargo_bin("ifg").unwrap();
        command
            .current_dir(home.path())
            .env("XDG_CONFIG_HOME", home.path())
            .env("HOME", home.path())
            .env("IRONFORGE_URL", "http://127.0.0.1:9")
            .env_remove("IRONFORGE_PAT")
            .env_remove("IRONFORGE_TOKEN")
            .env_remove("IFG_NO_INPUT")
            .arg("schema")
            .args(&path);
        let output = command.assert().success().get_output().clone();
        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
        let node = &doc["commands"][0];
        assert_eq!(node["effect"], effect, "{path:?}");
        assert_eq!(node["json_supported"], json_supported, "{path:?}");
        assert_eq!(node["accepts_idempotency_key"], false, "{path:?}");
    }
}

#[tokio::test]
async fn ruleset_list_supports_fields_and_jsonl() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/branches/protection"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([branch_rule(1)])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/tags/protection"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([tag_rule(2)])))
        .mount(&server)
        .await;
    let output = ifg(
        &server,
        &home,
        &["--fields", "kind,id", "--jsonl", "ruleset", "list"],
    )
    .assert()
    .success();
    let lines: Vec<Value> = String::from_utf8_lossy(&output.get_output().stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines,
        vec![
            json!({"kind": "branch", "id": 1}),
            json!({"kind": "tag", "id": 2})
        ]
    );
}
