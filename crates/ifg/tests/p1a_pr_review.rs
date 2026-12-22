//! P1 A-group: PR diff helpers, auto-merge disable, merge queue, inline
//! comments/replies/thread resolution, and suggestion preview/apply.

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn ifg(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_fixture")
        .env("XDG_CONFIG_HOME", home.path())
        .args(["-R", "alice/demo"]);
    cmd
}

fn text_diff() -> Value {
    json!({
        "base_branch": "main",
        "head_branch": "feature",
        "stats": {"files_changed": 1, "total_additions": 1, "total_deletions": 1},
        "files_changed": [{
            "path": "a.txt",
            "status": "modified",
            "additions": 1,
            "deletions": 1,
            "patch": "diff --git a/a.txt b/a.txt\nindex 1111111..2222222 100644\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n",
            "lines": [],
            "patch_omitted": false
        }]
    })
}

async fn mount_diff(server: &MockServer, body: Value) {
    mount_diff_n(server, body, 1).await;
}

async fn mount_diff_n(server: &MockServer, body: Value, times: u64) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/diff"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .expect(times)
        .mount(server)
        .await;
}

#[tokio::test]
async fn diff_name_only_lists_paths_and_patch_is_applicable_by_git() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let mut body = text_diff();
    body["files_changed"].as_array_mut().unwrap().push(json!({
        "path": "b.txt",
        "status": "added",
        "additions": 1,
        "deletions": 0,
        "patch": "diff --git a/b.txt b/b.txt\nnew file mode 100644\nindex 0000000..3333333\n--- /dev/null\n+++ b/b.txt\n@@ -0,0 +1 @@\n+added\n",
        "lines": [],
        "patch_omitted": false
    }));
    mount_diff_n(&server, body.clone(), 2).await;

    let names = ifg(&server, &home)
        .args(["pr", "diff", "5", "--name-only"])
        .assert()
        .success();
    assert_eq!(names.get_output().stdout, b"a.txt\nb.txt\n");
    assert!(names.get_output().stderr.is_empty());

    let patched = ifg(&server, &home)
        .args(["pr", "diff", "5", "--patch"])
        .assert()
        .success();
    let patch = patched.get_output().stdout.clone();
    assert_eq!(
        String::from_utf8(patch.clone()).unwrap(),
        body["files_changed"][0]["patch"]
            .as_str()
            .unwrap()
            .to_string()
            + body["files_changed"][1]["patch"].as_str().unwrap()
    );

    // Prove the printed bytes are a patch git accepts.
    let repo = TempDir::new().unwrap();
    let git = |args: &[&str], stdin: Option<&[u8]>| {
        use std::io::Write;
        let mut child = std::process::Command::new("git")
            .args(args)
            .current_dir(repo.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(input) = stdin {
            child.stdin.as_mut().unwrap().write_all(input).unwrap();
        }
        child.wait_with_output().unwrap()
    };
    assert!(git(&["init", "-q"], None).status.success());
    std::fs::write(repo.path().join("a.txt"), "old\n").unwrap();
    let applied = git(&["apply", "--check", "-"], Some(&patch));
    assert!(
        applied.status.success(),
        "git apply --check rejected patch: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
}

#[tokio::test]
async fn diff_patch_refuses_binary_truncated_and_incomplete_content() {
    // Binary file: git apply cannot consume "Binary files ... differ".
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let mut body = text_diff();
    body["files_changed"].as_array_mut().unwrap().push(json!({
        "path": "logo.png",
        "status": "added",
        "additions": 0,
        "deletions": 0,
        "patch": "diff --git a/logo.png b/logo.png\nnew file mode 100644\nindex 0000000..1111111\nBinary files /dev/null and b/logo.png differ\n",
        "lines": [],
        "patch_omitted": false
    }));
    mount_diff(&server, body).await;
    let binary = ifg(&server, &home)
        .args(["pr", "diff", "5", "--patch"])
        .assert()
        .failure();
    assert!(binary.get_output().stdout.is_empty());
    let stderr = String::from_utf8_lossy(&binary.get_output().stderr);
    assert!(stderr.contains("binary file(s)"), "{stderr}");
    assert!(stderr.contains("logo.png"), "{stderr}");

    // Truncated/omitted patch must not print a partial patch.
    for broken in [
        json!({"patch_omitted": true, "patch": null}),
        json!({"patch_omitted": false, "patch": null}),
    ] {
        let server = MockServer::start().await;
        let mut body = text_diff();
        body["files_changed"][0]["patch_omitted"] = broken["patch_omitted"].clone();
        body["files_changed"][0]["patch"] = broken["patch"].clone();
        mount_diff(&server, body).await;
        let out = ifg(&server, &home)
            .args(["pr", "diff", "5", "--patch"])
            .assert()
            .failure();
        assert!(out.get_output().stdout.is_empty());
        let stderr = String::from_utf8_lossy(&out.get_output().stderr);
        assert!(stderr.contains("a.txt"), "{stderr}");
    }

    // Top-level truncation flag.
    let server = MockServer::start().await;
    let mut body = text_diff();
    body["files_truncated"] = json!(true);
    mount_diff(&server, body).await;
    let out = ifg(&server, &home)
        .args(["pr", "diff", "5", "--patch"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("truncated"), "{stderr}");

    // Plain-text fallback containing a binary hunk.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/diff"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "diff --git a/x.bin b/x.bin\nBinary files a/x.bin and b/x.bin differ\n",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "diff", "5", "--patch"])
        .assert()
        .failure();
    assert!(out.get_output().stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("binary"));
}

#[tokio::test]
async fn diff_name_only_handles_plain_text_diff() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/diff"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "diff --git a/x.txt b/x.txt\n--- a/x.txt\n+++ b/x.txt\n@@ -1 +1 @@\n-a\n+b\n",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "diff", "5", "--name-only"])
        .assert()
        .success();
    assert_eq!(out.get_output().stdout, b"x.txt\n");
}

#[tokio::test]
async fn diff_flags_conflict_before_any_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    ifg(&server, &home)
        .args(["pr", "diff", "5", "--name-only", "--patch"])
        .assert()
        .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn disable_auto_merge_calls_delete_and_never_merges() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/auto-merge"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 1, "number": 5, "auto_merge_enabled": false
        })))
        .expect(1)
        .mount(&server)
        .await;

    let out = ifg(&server, &home)
        .args(["pr", "merge", "5", "--disable-auto"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stdout).contains("Auto-merge disabled"));

    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/auto-merge"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"auto_merge_enabled": false})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["--json", "pr", "merge", "5", "--disable-auto"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["auto_merge_enabled"], false);
    let requests = server.received_requests().await.unwrap();
    assert!(requests.iter().all(|req| req.method.as_str() != "POST"));

    // Conflicting flags are refused locally.
    let server = MockServer::start().await;
    ifg(&server, &home)
        .args(["pr", "merge", "5", "--disable-auto", "--auto"])
        .assert()
        .code(2);
    ifg(&server, &home)
        .args(["pr", "merge", "5", "--disable-auto", "--squash"])
        .assert()
        .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn merge_queue_list_add_and_remove() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/merge-queue"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 1, "position": 1, "pr_id": 9, "pr_number": 7, "title": "Queued",
             "strategy": "squash", "status": "queued", "enqueued_by_id": 1}
        ])))
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "queue", "list"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&out.get_output().stdout);
    assert!(
        text.contains("#7") && text.contains("Queued") && text.contains("squash"),
        "{text}"
    );
    let out = ifg(&server, &home)
        .args(["--json", "pr", "queue", "list"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value[0]["pr_number"], 7);

    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/pulls/7/merge-queue"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "entry": {"id": 1, "status": "queued", "strategy": "squash"},
            "process": {"merged": [], "failed": [], "waiting_reason": "approval required"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "queue", "add", "7", "--squash"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&out.get_output().stdout);
    assert!(
        text.contains("Added alice/demo#7") && text.contains("approval required"),
        "{text}"
    );
    let requests = server.received_requests().await.unwrap();
    let put = requests
        .iter()
        .find(|req| req.method.as_str() == "PUT")
        .unwrap();
    let body: Value = serde_json::from_slice(&put.body).unwrap();
    assert_eq!(body["strategy"], "squash");

    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/pulls/7/merge-queue"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "queue", "remove", "7"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stdout).contains("Removed"));
}

#[tokio::test]
async fn queue_remove_404_is_not_reported_as_success() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/pulls/7/merge-queue"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "pull request is not queued"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "queue", "remove", "7"])
        .assert()
        .code(8);
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("not queued"));
}

#[tokio::test]
async fn inline_comment_suggestion_and_reply_bodies() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/comments"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 99, "path": "src/a.rs", "line": 10, "body": "fix"
        })))
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args([
            "--json",
            "pr",
            "comment",
            "5",
            "-b",
            "fix",
            "--path",
            "src/a.rs",
            "--line",
            "10",
            "--start-line",
            "8",
            "--side",
            "right",
            "--suggestion",
            "let x = 1;",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["id"], 99);
    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["path"], "src/a.rs");
    assert_eq!(body["line"], 10);
    assert_eq!(body["start_line"], 8);
    assert_eq!(body["side"], "RIGHT");
    assert_eq!(body["suggestion"], "let x = 1;");

    // Reply resolves the parent path without asking for --path.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 7, "path": "src/a.rs", "line": 3, "body": "parent"}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/comments"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 100, "path": "src/a.rs", "body": "reply", "reply_to_id": 7
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "comment", "5", "-b", "reply", "--reply-to", "7"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stdout).contains("Replied to comment #7"));
    let requests = server.received_requests().await.unwrap();
    let post = requests
        .iter()
        .find(|req| req.method.as_str() == "POST")
        .unwrap();
    let body: Value = serde_json::from_slice(&post.body).unwrap();
    assert_eq!(body["path"], "src/a.rs");
    assert_eq!(body["reply_to_id"], 7);
    assert_eq!(body["body"], "reply");

    // A missing parent is not guessed.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "comment", "5", "-b", "reply", "--reply-to", "404"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("not found"));
}

#[tokio::test]
async fn comment_flag_conflicts_are_usage_errors_before_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec!["pr", "comment", "5", "-b", "x", "--path", "a.rs"],
        vec!["pr", "comment", "5", "-b", "x", "--line", "3"],
        vec![
            "pr",
            "comment",
            "5",
            "-b",
            "x",
            "--path",
            "a.rs",
            "--line",
            "3",
            "--side",
            "LEFT",
            "--suggestion",
            "y",
        ],
        vec![
            "pr",
            "comment",
            "5",
            "-b",
            "x",
            "--reply-to",
            "7",
            "--path",
            "a.rs",
            "--line",
            "3",
        ],
    ] {
        ifg(&server, &home).args(&args).assert().code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn thread_resolution_and_reopen_send_boolean_state() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("PATCH"))
        .and(path(
            "/api/v1/repos/alice/demo/pulls/5/comments/9/resolution",
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": 9, "resolved_at": "now"})),
        )
        .expect(2)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "resolve", "5", "9"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stdout).contains("Resolved"));
    let out = ifg(&server, &home)
        .args(["pr", "resolve", "5", "9", "--reopen"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stdout).contains("Reopened"));
    let requests = server.received_requests().await.unwrap();
    let resolved: Vec<Value> = requests
        .iter()
        .map(|req| serde_json::from_slice(&req.body).unwrap())
        .collect();
    assert_eq!(resolved[0]["resolved"], true);
    assert_eq!(resolved[1]["resolved"], false);
}

#[tokio::test]
async fn thread_resolution_permission_error_is_surfaced() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("PATCH"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/comments/9/resolution"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code": "FORBIDDEN", "message": "only the thread author, PR author, or a repository writer may resolve this thread"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "resolve", "5", "9"])
        .assert()
        .code(4);
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("repository writer"));
}

#[tokio::test]
async fn suggestion_preview_uses_preview_route_and_apply_uses_apply_route() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/suggestions/preview"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "dry_run": true,
            "head_sha": "0123456789abcdef0123456789abcdef01234567",
            "message": "apply 2 suggestion(s) in one commit on feature",
            "files": [{
                "path": "src/a.rs", "comment_ids": [1, 2],
                "before": "old\n", "after": "new\n"
            }],
            "would": [{"effect": "apply_suggestions", "comment_ids": [1, 2]}],
            "not_evaluated": ["webhook", "ci_trigger", "notification", "merge_queue"]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "suggestion", "preview", "5", "1", "2"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&out.get_output().stdout);
    assert!(
        text.contains("Dry run")
            && text.contains("src/a.rs")
            && text.contains("- old")
            && text.contains("+ new"),
        "{text}"
    );
    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["comment_ids"], json!([1, 2]));

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(
            "/api/v1/repos/alice/demo/pulls/5/comments/1/suggestion/apply",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "comment": {"id": 1}, "commit_sha": "abcdef0123456789abcdef0123456789abcdef01"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "suggestion", "apply", "5", "1"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stdout).contains("Applied 1 suggestion"));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].url.path(),
        "/api/v1/repos/alice/demo/pulls/5/comments/1/suggestion/apply"
    );

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/suggestions/apply"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "comments": [{"id": 1}, {"id": 2}],
            "commit_sha": "abcdef0123456789abcdef0123456789abcdef01"
        })))
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home)
        .args(["pr", "suggestion", "apply", "5", "1", "2"])
        .assert()
        .success();
    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["comment_ids"], json!([1, 2]));
}

#[tokio::test]
async fn suggestion_apply_dry_run_and_old_server_preview_are_safe() {
    // `apply --dry-run` goes to the preview route, never to apply.
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/suggestions/preview"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "dry_run": true, "head_sha": "abc", "files": []
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["--json", "pr", "suggestion", "apply", "5", "1", "--dry-run"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["dry_run"], true);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].url.path(),
        "/api/v1/repos/alice/demo/pulls/5/suggestions/preview"
    );

    // Older server has no preview route: HTTP 404 or SPA HTML.
    for response in [
        ResponseTemplate::new(404)
            .set_body_json(json!({"error": {"code": "NOT_FOUND", "message": "not found"}})),
        ResponseTemplate::new(200).set_body_string("<!doctype html><html></html>"),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/alice/demo/pulls/5/suggestions/preview"))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        let out = ifg(&server, &home)
            .args(["pr", "suggestion", "preview", "5", "1"])
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&out.get_output().stderr);
        assert!(stderr.contains("not available on this server"), "{stderr}");
        assert!(stderr.contains("nothing was applied"), "{stderr}");
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
    }
}

#[tokio::test]
async fn queue_add_retries_after_503_with_the_same_idempotency_key() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let queue_path = "/api/v1/repos/alice/demo/pulls/7/merge-queue";
    Mock::given(method("PUT"))
        .and(path(queue_path))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(queue_path))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "entry": {"id": 1, "status": "queued", "strategy": "merge"},
            "process": {"merged": [], "failed": [], "waiting_reason": null}
        })))
        .mount(&server)
        .await;
    ifg(&server, &home)
        .args([
            "--idempotency-key",
            "retry-queue",
            "pr",
            "queue",
            "add",
            "7",
        ])
        .assert()
        .success();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(
            request
                .headers
                .get("idempotency-key")
                .and_then(|value| value.to_str().ok()),
            Some("retry-queue")
        );
    }
}

#[tokio::test]
async fn review_approval_refused_by_server_is_not_a_success() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/5/reviews"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {
                "code": "REVIEW_DECISION_REQUIRES_REVIEWER",
                "message": "only a requested reviewer or repository writer may approve this pull request"
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["pr", "review", "5", "--approve", "-b", "ok"])
        .assert()
        .code(4);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(
        stderr.contains("requested reviewer or repository writer"),
        "{stderr}"
    );
    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["action"], "approve");
}
