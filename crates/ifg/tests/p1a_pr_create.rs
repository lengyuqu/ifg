//! P1 A-group: `pr create --body-file`, reviewers, milestone, dry-run, and
//! partial-success reporting.

use assert_cmd::Command;
use serde_json::{json, Value};
use std::path::Path;
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn ifg(server: &MockServer, home: &TempDir, dir: &Path) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_fixture")
        .env("XDG_CONFIG_HOME", home.path())
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(dir)
        .args(["-R", "alice/demo", "pr", "create"]);
    cmd
}

fn created(number: i64) -> ResponseTemplate {
    ResponseTemplate::new(201).set_body_json(json!({
        "id": 1, "repo_id": 1, "number": number, "title": "Title", "body": null,
        "state": "open", "is_draft": false, "author_id": 1,
        "head_branch": "feature", "base_branch": "main",
        "head_sha": null, "merge_commit_sha": null, "head_repo_id": null,
        "created_at": "2026-12-22T00:00:00Z"
    }))
}

fn body_of(request: &Request) -> Value {
    serde_json::from_slice(&request.body).expect("JSON request body")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .envs([
            ("GIT_AUTHOR_NAME", "t"),
            ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
            ("GIT_COMMITTER_NAME", "t"),
            ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
            (
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            ),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn body_file_and_stdin_set_the_body() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let body_file = home.path().join("pr-body.md");
    std::fs::write(&body_file, "\u{FEFF}hello\nfrom file\n").unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(created(7))
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home, work.path())
        .args([
            "--base",
            "main",
            "--head",
            "feature",
            "-t",
            "Title",
            "--body-file",
            body_file.to_str().unwrap(),
        ])
        .assert()
        .success();
    let requests = server.received_requests().await.unwrap();
    let create = requests
        .iter()
        .find(|req| req.method.as_str() == "POST")
        .unwrap();
    let body = body_of(create);
    assert_eq!(body["body"], "hello\nfrom file\n");
    assert_eq!(body["head"], "feature");
    assert_eq!(body["base"], "main");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(created(8))
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home, work.path())
        .args([
            "--base",
            "main",
            "--head",
            "feature",
            "-t",
            "Title",
            "--body-file",
            "-",
        ])
        .write_stdin("from stdin\n")
        .assert()
        .success();
    let requests = server.received_requests().await.unwrap();
    let create = requests
        .iter()
        .find(|req| req.method.as_str() == "POST")
        .unwrap();
    assert_eq!(body_of(create)["body"], "from stdin\n");
}

#[tokio::test]
async fn body_and_body_file_conflict_before_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    ifg(&server, &home, work.path())
        .args([
            "--head",
            "feature",
            "-t",
            "Title",
            "-b",
            "x",
            "--body-file",
            "f",
        ])
        .assert()
        .code(2);
    ifg(&server, &home, work.path())
        .args([
            "--head",
            "feature",
            "-t",
            "Title",
            "--editor",
            "--body-file",
            "f",
        ])
        .assert()
        .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn reviewers_are_requested_once_each_and_partial_failure_is_reported() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(created(7))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/7/reviewers"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"username": "ok"})))
        .expect(2)
        .mount(&server)
        .await;
    let out = ifg(&server, &home, work.path())
        .args([
            "--base",
            "main",
            "--head",
            "feature",
            "-t",
            "Title",
            "-r",
            "alice",
            "--reviewer",
            "bob",
            "--reviewer",
            "alice",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout);
    assert!(stdout.contains("Created alice/demo#7"), "{stdout}");
    assert!(stdout.contains("Requested review from alice"), "{stdout}");
    assert!(stdout.contains("Requested review from bob"), "{stdout}");
    let requests = server.received_requests().await.unwrap();
    let reviewers: Vec<String> = requests
        .iter()
        .filter(|req| req.url.path().ends_with("/reviewers"))
        .map(|req| body_of(req)["username"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(reviewers, vec!["alice", "bob"]);

    // Partial success: alice succeeds, bob fails. The created PR number,
    // failed operation and recovery command are all reported.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(created(7))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/7/reviewers"))
        .respond_with(|req: &Request| {
            let body = body_of(req);
            if body["username"] == "alice" {
                ResponseTemplate::new(201).set_body_json(json!({"username": "alice"}))
            } else {
                ResponseTemplate::new(404).set_body_json(json!({
                    "error": {"code": "NOT_FOUND", "message": "user not found"}
                }))
            }
        })
        .mount(&server)
        .await;
    let out = ifg(&server, &home, work.path())
        .args([
            "--base", "main", "--head", "feature", "-t", "Title", "-r", "alice", "-r", "bob",
        ])
        .assert()
        .failure();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout);
    assert!(stdout.contains("Created alice/demo#7"), "{stdout}");
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(
        stderr.contains("created pull request alice/demo#7"),
        "{stderr}"
    );
    assert!(stderr.contains("request reviewer 'bob'"), "{stderr}");
    assert!(
        stderr.contains("ifg -R alice/demo pr reviewers add 7 bob"),
        "{stderr}"
    );
    assert!(!stderr.contains("pr reviewers add 7 alice"), "{stderr}");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|req| req.url.path().ends_with("/reviewers"))
            .count(),
        2
    );

    // JSON mode keeps stdout clean on partial failure and carries the same
    // information in the final stderr error object.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(created(7))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls/7/reviewers"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "error": {"code": "VALIDATION", "message": "cannot request this reviewer"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home, work.path())
        .args([
            "--json", "--base", "main", "--head", "feature", "-t", "Title", "-r", "bob",
        ])
        .assert()
        .failure();
    assert!(out.get_output().stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    let last = stderr.lines().last().unwrap();
    let error: Value = serde_json::from_str(last).unwrap();
    let message = error["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("created pull request alice/demo#7"),
        "{message}"
    );
    assert!(message.contains("pr reviewers add 7 bob"), "{message}");

    // Multiple reviewer requests mean an idempotency key is refused up front.
    let server = MockServer::start().await;
    ifg(&server, &home, work.path())
        .env("IRONFORGE_IDEMPOTENCY_KEY", "key-1")
        .args([
            "--base", "main", "--head", "feature", "-t", "Title", "-r", "bob",
        ])
        .assert()
        .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
}

async fn mount_milestones(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/milestones"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"id": 5, "repo_id": 1, "title": "v1", "state": "open"}
            ],
            "pagination": {"page":1,"per_page":100,"total":1,"total_pages":1,
                           "has_next":false,"has_prev":false}
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn milestone_is_resolved_by_title_and_unknown_is_refused_before_create() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    mount_milestones(&server).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(created(7))
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home, work.path())
        .args([
            "--base",
            "main",
            "--head",
            "feature",
            "-t",
            "Title",
            "--milestone",
            "v1",
            "--json",
        ])
        .assert()
        .success();
    let requests = server.received_requests().await.unwrap();
    let post = requests
        .iter()
        .find(|req| req.method.as_str() == "POST")
        .unwrap();
    assert_eq!(body_of(post)["milestone_id"], 5);

    let server = MockServer::start().await;
    mount_milestones(&server).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(created(7))
        .expect(0)
        .mount(&server)
        .await;
    let out = ifg(&server, &home, work.path())
        .args([
            "--base",
            "main",
            "--head",
            "feature",
            "-t",
            "Title",
            "--milestone",
            "missing",
        ])
        .assert()
        .code(2);
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("no milestone 'missing'"));
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.method.as_str() != "POST"));
}

#[tokio::test]
async fn dry_run_previews_without_push_and_without_followups() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    git(work.path(), &["init", "-b", "feature"]);
    git(
        work.path(),
        &["commit", "--allow-empty", "-m", "unpushed commit"],
    );
    let forge_url = format!("{}/git/alice/demo.git", server.uri());
    git(work.path(), &["remote", "add", "origin", &forge_url]);
    let plan = json!({
        "dry_run": true,
        "would": [{
            "effect": "pull_request_create",
            "number": 9,
            "head_branch": "feature",
            "head_repo_id": null,
            "head_sha": "0123456789abcdef0123456789abcdef01234567",
            "base_branch": "main",
            "base_sha": "1111111111111111111111111111111111111111",
            "draft": false,
            "publishes_pull_ref": true
        }],
        "head_branch_found": true,
        "base_branch_found": true,
        "existing_open_pull_requests": [],
        "not_evaluated": ["webhook", "notification", "codeowner_review_requests"]
    });
    let server = MockServer::start().await;
    mount_milestones(&server).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(ResponseTemplate::new(200).set_body_json(plan.clone()))
        .expect(1)
        .mount(&server)
        .await;
    // Replace origin remote to point at this server.
    let forge_url = format!("{}/git/alice/demo.git", server.uri());
    git(work.path(), &["remote", "set-url", "origin", &forge_url]);
    let out = ifg(&server, &home, work.path())
        .args([
            "--base",
            "main",
            "-t",
            "Title",
            "--milestone",
            "v1",
            "--reviewer",
            "bob",
            "--dry-run",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout);
    assert!(stdout.contains("Dry run"), "{stdout}");
    assert!(stdout.contains("no branch was published"), "{stdout}");
    assert!(stdout.contains("would create alice/demo#9"), "{stdout}");
    assert!(stdout.contains("milestone: v1"), "{stdout}");
    assert!(stdout.contains("would request reviewers: bob"), "{stdout}");
    let requests = server.received_requests().await.unwrap();
    let post = requests
        .iter()
        .find(|req| req.method.as_str() == "POST")
        .unwrap();
    let body = body_of(post);
    assert_eq!(body["dry_run"], true);
    assert_eq!(body["milestone_id"], 5);
    assert_eq!(body["base"], "main");
    // No reviewer request and no ref was pushed/published by the local side.
    assert_eq!(
        requests
            .iter()
            .filter(|req| req.url.path().ends_with("/reviewers"))
            .count(),
        0
    );
    assert!(!std::process::Command::new("git")
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            "refs/remotes/origin/feature"
        ])
        .current_dir(work.path())
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(
        git(work.path(), &["remote", "get-url", "origin"]),
        forge_url
    );
    assert!(!forge_url.contains("ifp_"));

    // JSON mode returns the server plan as-is.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(ResponseTemplate::new(200).set_body_json(plan.clone()))
        .expect(1)
        .mount(&server)
        .await;
    let empty = TempDir::new().unwrap();
    let out = ifg(&server, &home, empty.path())
        .args([
            "--json",
            "--base",
            "main",
            "--head",
            "feature",
            "-t",
            "Title",
            "--dry-run",
        ])
        .assert()
        .success();
    let returned: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(returned, plan);

    // A server that does not understand dry_run must be called out, not
    // silently treated as a preview.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(created(9))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home, empty.path())
        .args([
            "--base",
            "main",
            "--head",
            "feature",
            "-t",
            "Title",
            "--dry-run",
        ])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("did not honor --dry-run"));
}
