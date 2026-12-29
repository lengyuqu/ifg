//! Exercise discovery through the CLI without using the user's Git or IronForge state.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockBuilder, MockServer, ResponseTemplate};

const CAPABILITIES: &str = "/api/v1/repos/owner/anchor/collaboration/capabilities";
const GROUPS: &str = "/api/v1/repos/owner/anchor/collaboration/groups";
const PAT: &str = "isolated-fixture-token";
const NOW: &str = "2026-12-29T08:05:00.123456Z";
const OID: &str = "1234567890123456789012345678901234567890";

fn cli(home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(home.path())
        .env("HOME", home.path())
        .env("IRONFORGE_CONFIG_DIR", home.path().join("config"))
        .env_remove("IRONFORGE_HOST")
        .env_remove("IRONFORGE_PAT")
        .env_remove("IRONFORGE_TOKEN")
        .env_remove("IRONFORGE_URL")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .env("IFG_NO_INPUT", "1");
    cmd
}

fn batch_list(home: &TempDir, root: &Path) -> Command {
    let mut cmd = cli(home);
    cmd.args(["collab", "batch", "list", "--root"]).arg(root);
    cmd
}

fn remote(home: &TempDir, server: &MockServer) -> Command {
    let mut cmd = cli(home);
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", PAT)
        .args(["-R", "owner/anchor", "collab"]);
    cmd
}

fn read_json(out: &Output) -> Value {
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("one JSON object")
}

fn read_error(out: &Output) -> Value {
    assert!(out.stdout.is_empty());
    let stderr = std::str::from_utf8(&out.stderr).unwrap();
    assert!(!stderr.contains(PAT));
    let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    error["error"].clone()
}

fn write_plan(root: &Path, directory: &str, id: &str, revision: u64) -> PathBuf {
    let dir = root.join(directory);
    fs::create_dir_all(&dir).unwrap();
    let mut plan = json!({
        "schema": "ifg.collab.batch/1",
        "batch_id": id, "revision": revision, "title": "Shared title",
        "repos": [{"id": "cli", "kind": "git", "identity": "example.invalid/owner/cli",
                   "target_ref": "refs/heads/main", "base_oid": OID}],
        "checks": [{"id": "test", "kind": "test", "accepts": ["manual"], "expected": {"selection": "tests"}}],
        "items": [
            {"id": "A1", "repo": "cli", "group": "a", "title": "active", "branch": "a", "required": true,
             "delivery": "remote", "required_checks": ["test"]},
            {"id": "B1", "repo": "cli", "group": "b", "title": "optional", "branch": "b", "required": false,
             "delivery": "remote", "required_checks": []},
            {"id": "C1", "repo": "cli", "group": "c", "title": "cancelled", "branch": "c", "required": true,
             "delivery": "remote", "required_checks": ["test"], "disposition": "cancelled", "reason": "Deferred"}
        ]
    });
    if revision > 1 {
        plan["previous_revision"] = json!(revision - 1);
        plan["change_note"] = json!("Revised plan");
    }
    fs::write(dir.join("batch.json"), plan.to_string()).unwrap();
    dir
}

#[tokio::test]
async fn batch_list_limits_reads_to_direct_plans_and_leaves_state_alone() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    write_plan(home.path(), "renamed-directory", "round1", 1);
    let second = write_plan(home.path(), "round2", "round2", 1);
    write_plan(home.path(), "nested/ignored", "ignored", 1);
    write_plan(home.path(), "nested/unrelated/.git", "ignored-git", 1);
    for file in ["local.json", "review.json", "session.json"] {
        fs::write(second.join(file), "invalid data that resume would read").unwrap();
    }
    fs::write(home.path().join("config"), "unreadable config fixture").unwrap();
    let bin = home.path().join("bin");
    fs::create_dir(&bin).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for binary in ["git", "cargo", "cargoy", "curl"] {
            let mock = bin.join(binary);
            fs::write(&mock, "#!/bin/sh\n: > unexpected-tool-call\nexit 77\n").unwrap();
            fs::set_permissions(mock, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    let mut command = batch_list(&home, home.path());
    command
        .env("PATH", &bin)
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", PAT);
    let first = command.assert().success();
    let report = read_json(first.get_output());
    assert_eq!(report["scan_complete"], true);
    assert_eq!(report["issues"], json!([]));
    assert_eq!(report["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        report["items"][0],
        json!({
            "directory": "renamed-directory", "batch_id": "round1", "revision": 1, "title": "Shared title",
            "repo_aliases": ["cli"], "group_count": 2, "required_item_count": 1, "conflict": false
        })
    );
    assert_eq!(report["items"][1]["batch_id"], "round2");
    let second = batch_list(&home, home.path())
        .arg("--json")
        .assert()
        .success();
    assert_eq!(report, read_json(second.get_output()));
    assert!(!home.path().join("unexpected-tool-call").exists());
    assert!(server.received_requests().await.unwrap().is_empty());

    let restore = cli(&home)
        .args([
            "collab",
            "resume",
            "--batch",
            "renamed-directory",
            "--offline",
        ])
        .assert()
        .success();
    assert_eq!(read_json(restore.get_output())["batch_id"], "round1");
}

#[test]
fn batch_list_orders_revisions_and_marks_conflicts_and_invalid_manifests() {
    let home = TempDir::new().unwrap();
    write_plan(home.path(), "z-copy", "batch42", 2);
    write_plan(home.path(), "v1", "batch42", 1);
    write_plan(home.path(), "a-copy", "batch42", 2);
    let good = batch_list(&home, home.path()).assert().success();
    let report = read_json(good.get_output());
    assert_eq!(report["items"][0]["directory"], "a-copy");
    assert_eq!(report["items"][1]["directory"], "z-copy");
    assert_eq!(report["items"][2]["directory"], "v1");
    assert_eq!(report["items"][0]["conflict"], true);
    assert_eq!(report["items"][1]["conflict"], true);
    assert_eq!(report["items"][2]["conflict"], false);
    let invalid = home.path().join("bad");
    fs::create_dir(&invalid).unwrap();
    fs::write(
        invalid.join("batch.json"),
        "secret contents of a broken record",
    )
    .unwrap();
    let failed = batch_list(&home, home.path()).assert().code(1);
    let partial = read_json(failed.get_output());
    assert_eq!(partial["items"], report["items"]);
    assert_eq!(partial["scan_complete"], false);
    assert_eq!(
        partial["issues"],
        json!([{"directory":"bad", "reason":"INVALID_MANIFEST"}])
    );
    assert!(!String::from_utf8_lossy(&failed.get_output().stdout).contains("secret contents"));
    let summary = batch_list(&home, home.path())
        .arg("--summary")
        .assert()
        .code(1);
    let summary = String::from_utf8_lossy(&summary.get_output().stdout);
    assert!(summary.contains("ambiguous ID and revision"));
    assert!(summary.contains("Scan incomplete."));
}

#[test]
fn batch_list_checks_the_explicit_root_and_returns_no_arbitrary_subset() {
    let home = TempDir::new().unwrap();
    let root = home.path().join("plans");
    let absent = batch_list(&home, &root).arg("--summary").assert().code(8);
    assert_eq!(read_error(absent.get_output())["kind"], "not_found");
    fs::create_dir(&root).unwrap();
    let empty = batch_list(&home, &root).assert().success();
    assert_eq!(
        read_json(empty.get_output()),
        json!({"items": [], "issues": [], "scan_complete": true})
    );
    write_plan(&root, "first", "first", 1);
    for index in 1..200 {
        fs::create_dir(root.join(index.to_string())).unwrap();
    }
    batch_list(&home, &root).assert().success();
    fs::create_dir(root.join("overflow")).unwrap();
    let excess = batch_list(&home, &root).assert().code(1);
    assert_eq!(
        read_error(excess.get_output())["reason"],
        "batch_scan_limit"
    );
    for args in [
        vec!["--host", "https://example.invalid"],
        vec!["-R", "owner/anchor"],
        vec!["--session-file", "never-open-file"],
        vec!["--summary", "--json"],
        vec!["--jq", ".items"],
    ] {
        let invalid = batch_list(&home, &root).args(args).assert().code(2);
        assert_eq!(read_error(invalid.get_output())["kind"], "usage");
    }
}

#[cfg(unix)]
#[test]
fn batch_list_ignores_indirect_directories_and_rejects_indirect_manifests() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let home = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let outside_batch = write_plan(outside.path(), "outside-plan", "secret-plan", 1);
    symlink(&outside_batch, home.path().join("linked-dir")).unwrap();
    let ordinary = home.path().join("ordinary-dir");
    fs::create_dir(&ordinary).unwrap();
    symlink(
        outside_batch.join("batch.json"),
        ordinary.join("batch.json"),
    )
    .unwrap();
    let partial = batch_list(&home, home.path()).assert().code(1);
    let report = read_json(partial.get_output());
    assert_eq!(report["items"], json!([]));
    assert_eq!(
        report["issues"],
        json!([{"directory":"ordinary-dir", "reason":"INVALID_MANIFEST"}])
    );
    let link = batch_list(&home, &home.path().join("linked-dir"))
        .assert()
        .code(1);
    assert_eq!(read_error(link.get_output())["kind"], "other");

    if !rustix::process::geteuid().is_root() {
        fs::set_permissions(&outside_batch, fs::Permissions::from_mode(0o000)).unwrap();
        let inaccessible = batch_list(&home, &outside_batch).output().unwrap();
        fs::set_permissions(&outside_batch, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(inaccessible.status.code(), Some(1));
        assert_eq!(read_error(&inaccessible)["kind"], "other");
    }
}

fn authorized(route: &str) -> MockBuilder {
    Mock::given(method("GET"))
        .and(path(route))
        .and(header("authorization", format!("Bearer {PAT}")))
}

async fn capabilities(server: &MockServer, entries: &[&str], times: u64) {
    let items: Vec<_> = entries.iter().map(|name| json!({"name": *name})).collect();
    authorized(CAPABILITIES)
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "caller": {"repo_collab_read": true},
            "capabilities": items
        })))
        .expect(times)
        .mount(server)
        .await;
}

fn group(id: &str) -> Value {
    json!({"id": id, "anchor_repo_id": 41, "title": "Identical title", "created_at": NOW,
           "origin": "user_content", "version": 85, "description": PAT,
           "updated_at": "private marker", "target_repo": "hidden-target"})
}

#[test]
fn discovery_schema_matches_the_leaf_output_and_session_flags() {
    let home = TempDir::new().unwrap();
    for group in ["batch", "group"] {
        let result = cli(&home)
            .args(["schema", "collab", group, "list"])
            .assert()
            .success();
        let report = read_json(result.get_output());
        let leaf = &report["commands"][0];
        assert_eq!(leaf["effect"], "read");
        assert_eq!(leaf["json_supported"], true);
        for option in ["fields_supported", "jq_supported", "jsonl_supported"] {
            assert_eq!(leaf[option], false, "{option}");
        }
        let args = leaf["args"].as_array().unwrap();
        assert!(args.iter().any(|arg| arg["name"] == "summary"));
        assert!(!args.iter().any(|arg| arg["name"] == "session_file"));
    }
}

#[tokio::test]
async fn group_list_passes_the_opaque_cursor_and_only_prints_safe_fields() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let cursor = "opaque +=/&?token";
    capabilities(&server, &["groups", "group_list"], 3).await;
    authorized(GROUPS)
        .and(query_param("limit", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [group("g2")], "as_of": NOW, "next_cursor": cursor, "total": 9
        })))
        .expect(1)
        .mount(&server)
        .await;
    authorized(GROUPS)
        .and(query_param("cursor", cursor))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [group("g1")], "as_of": NOW, "next_cursor": null
        })))
        .expect(1)
        .mount(&server)
        .await;
    authorized(GROUPS)
        .and(query_param("limit", "100"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{"id": "g1", "anchor_repo_id": 41, "title": format!("line\n{PAT}\u{1b}"),
                       "created_at": NOW, "origin": "user_content"}],
            "as_of": NOW, "next_cursor": null
        })))
        .expect(1)
        .mount(&server)
        .await;

    let first = remote(&home, &server)
        .args(["group", "list", "--limit", "1"])
        .assert()
        .success();
    let page = read_json(first.get_output());
    assert_eq!(
        page,
        json!({"items": [{
        "id": "g2", "anchor_repo_id": 41, "title": "Identical title", "created_at": NOW, "origin": "user_content"
    }], "as_of": NOW, "next_cursor": cursor})
    );
    let second = remote(&home, &server)
        .args(["group", "list", "--cursor", cursor, "--json", "-vv"])
        .env("RUST_LOG", "debug")
        .assert()
        .success();
    let next = read_json(second.get_output());
    assert_eq!(next["items"][0]["id"], "g1");
    assert_eq!(next["items"][0]["title"], page["items"][0]["title"]);
    assert!(next["next_cursor"].is_null());
    let summary = remote(&home, &server)
        .args(["group", "list", "--limit", "100", "--summary"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&summary.get_output().stdout);
    assert!(text.contains("line[REDACTED]"));
    assert!(text.contains("collab resume --group ID"));
    assert!(!text.contains(PAT) && !text.contains('\u{1b}'));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 6);
    assert!(requests
        .iter()
        .all(|request| request.method.as_str() == "GET"));
}

#[tokio::test]
async fn group_list_uses_the_independent_capability_and_known_id_stays_readable() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    capabilities(&server, &["groups"], 1).await;
    authorized(GROUPS)
        .respond_with(ResponseTemplate::new(405))
        .expect(0)
        .mount(&server)
        .await;
    authorized(&format!("{GROUPS}/g1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "g1", "links": {"items": [], "next_cursor": null}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let listed = remote(&home, &server)
        .args(["group", "list"])
        .assert()
        .code(1);
    let error = read_error(listed.get_output());
    assert_eq!(error["reason"], "unsupported_capability");
    assert_eq!(error["capability"], "group_list");
    assert!(error["hint"]
        .as_str()
        .unwrap()
        .contains("resume --group ID"));
    let resumed = remote(&home, &server)
        .args(["resume", "--group", "g1"])
        .assert()
        .success();
    let report = read_json(resumed.get_output());
    assert_eq!(report["discovery"]["links_complete"], true);
    assert_eq!(report["discovery"]["visible_link_count"], 0);
    assert_eq!(report["scope"]["known"], false);
}

#[tokio::test]
async fn group_list_probes_an_undetermined_server_once_and_keeps_errors() {
    let home = TempDir::new().unwrap();
    for (status, body, code, reason) in [
        (
            200,
            json!({"items": [], "next_cursor": null, "as_of": NOW}),
            0,
            Value::Null,
        ),
        (405, Value::Null, 1, json!("unsupported_capability")),
        (
            404,
            Value::Null,
            8,
            json!("endpoint_or_repository_unavailable"),
        ),
        (
            403,
            json!({"error": {"code": "FORBIDDEN", "message": PAT}}),
            4,
            Value::Null,
        ),
        (503, Value::Null, 1, Value::Null),
    ] {
        let server = MockServer::start().await;
        authorized(CAPABILITIES)
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>old server</html>"))
            .expect(1)
            .mount(&server)
            .await;
        let response = if body.is_null() {
            ResponseTemplate::new(status)
        } else {
            ResponseTemplate::new(status).set_body_json(body)
        };
        authorized(GROUPS)
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        let result = remote(&home, &server)
            .args(["group", "list"])
            .assert()
            .code(code);
        if code == 0 {
            assert_eq!(read_json(result.get_output())["items"], json!([]));
        } else {
            assert_eq!(
                read_error(result.get_output())["reason"],
                reason,
                "HTTP {status}"
            );
        }
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }
}

#[tokio::test]
async fn group_list_reauthorizes_permissions_and_refuses_invalid_pages() {
    let home = TempDir::new().unwrap();
    for (new_response, expected_code, expected_reason) in [
        (
            ResponseTemplate::new(400).set_body_json(json!({
                "error": {"code": "BAD_REQUEST", "message": "invalid cursor"}
            })),
            1,
            json!("invalid_cursor"),
        ),
        (
            ResponseTemplate::new(200).set_body_json(json!({
                "items": [group("g1")], "next_cursor": "same", "as_of": NOW
            })),
            1,
            Value::Null,
        ),
        (
            ResponseTemplate::new(200).set_body_json(json!({
                "items": [group("g1")], "as_of": NOW
            })),
            1,
            Value::Null,
        ),
    ] {
        let server = MockServer::start().await;
        capabilities(&server, &["group_list"], 1).await;
        authorized(GROUPS)
            .respond_with(new_response)
            .expect(1)
            .mount(&server)
            .await;
        let result = remote(&home, &server)
            .args(["group", "list", "--cursor", "same"])
            .assert()
            .code(expected_code);
        assert_eq!(read_error(result.get_output())["reason"], expected_reason);
    }

    for (status, expected) in [(401, 4), (403, 4), (404, 8)] {
        let server = MockServer::start().await;
        authorized(CAPABILITIES)
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({
                "error": {"code": "NOT_FOUND", "message": PAT}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let denied = remote(&home, &server)
            .args(["group", "list"])
            .assert()
            .code(expected);
        assert_eq!(read_error(denied.get_output())["http_status"], status);
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
    let server = MockServer::start().await;
    let no_auth = remote(&home, &server)
        .env_remove("IRONFORGE_PAT")
        .args(["group", "list"])
        .assert()
        .code(4);
    assert_eq!(read_error(no_auth.get_output())["kind"], "auth");
    for invalid in [
        vec!["--limit", "0"],
        vec!["--summary", "--limit", "0"],
        vec!["--limit", "101"],
        vec!["--cursor", ""],
        vec!["--session-file", "do-not-read"],
        vec!["--summary", "--json"],
    ] {
        let result = remote(&home, &server)
            .args(["group", "list"])
            .args(invalid)
            .assert()
            .code(2);
        assert_eq!(read_error(result.get_output())["kind"], "usage");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn group_resume_counts_visible_links_and_tasks_by_repository_id() {
    let home = TempDir::new().unwrap();
    let server = MockServer::start().await;
    let route = format!("{GROUPS}/g1");
    let commit = json!({"sha": OID, "commit_state": "available"});
    authorized(&route)
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "g1", "version": 4,
            "links": {"next_cursor": null, "items": [
                {"id":"l1", "target_repo":{"id":41, "owner":"team", "name":"cli"}, "task":{"id":"task2","status":"waiting"}},
                {"id":"l2", "target_repo":{"id":41, "owner":"team", "name":"cli"}, "task":{"id":"task2","status":"waiting"}, "commit":commit},
                {"id":"l3", "target_repo":{"id":42, "owner":"team", "name":"server"}, "task":{"id":"task2","status":"done"}},
                {"id":"l4", "target_repo":{"id":42, "owner":"team", "name":"server"}, "task":null, "commit":commit}
            ]}
        })))
        .expect(2)
        .mount(&server)
        .await;
    let report = remote(&home, &server)
        .args(["resume", "--group", "g1"])
        .assert()
        .success();
    let report = read_json(report.get_output());
    assert_eq!(report["discovery"]["visible_link_count"], 4);
    assert_eq!(report["discovery"]["unique_task_count"], 2);
    assert_eq!(report["discovery"]["commit_only_link_count"], 1);
    assert_eq!(report["discovery"]["local_batch_bound"], false);
    assert_eq!(report["items"][1]["linked_oid"], OID);
    assert_eq!(report["items"][3]["task_id"], Value::Null);
    assert_eq!(report["counts"]["required"], Value::Null);
    assert_eq!(report["complete"], false);
    assert_eq!(report["verdict"], "unknown");
    let summary = remote(&home, &server)
        .args(["resume", "--group", "g1", "--summary"])
        .assert()
        .success();
    let summary = String::from_utf8_lossy(&summary.get_output().stdout);
    assert!(summary.contains("Visible links 4 · unique tasks 2 · commit-only links 1"));
    assert!(summary.contains("ifg -R team/cli collab task view task2"));
    assert!(summary.contains(&format!("team/server · commit {OID} · available")));
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn group_resume_discards_previously_read_links_when_the_anchor_becomes_unavailable() {
    let home = TempDir::new().unwrap();
    let server = MockServer::start().await;
    authorized(&format!("{GROUPS}/g1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "g1", "version": 2, "links": {
                "items": [{"id":"l1", "target_repo":{"id":41, "owner":"team", "name":"cli"},
                           "task":{"id":"task2","status":"waiting"}}],
                "next_cursor": "next"
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    authorized(&format!("{GROUPS}/g1/links"))
        .and(query_param("cursor", "next"))
        .respond_with(
            ResponseTemplate::new(403)
                .set_body_json(json!({"error":{"code":"FORBIDDEN","message":PAT}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let result = remote(&home, &server)
        .args(["resume", "--group", "g1"])
        .assert()
        .success();
    let report = read_json(result.get_output());
    assert_eq!(report["discovery"]["links_complete"], false);
    assert!(report["discovery"]["visible_link_count"].is_null());
    assert!(report["discovery"]["group_version"].is_null());
    assert_eq!(report["items"], json!([]));
    assert_eq!(report["reasons"][1]["code"], "ACCESS_DENIED");
}
