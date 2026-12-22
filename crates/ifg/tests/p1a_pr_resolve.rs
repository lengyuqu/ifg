//! P1 A-group: unified PR resolution (number, same-host URL, branch) and
//! consistent identification across `pr view`, `pr status` and `status`,
//! including custom branches and detached worktrees.

use assert_cmd::Command;
use serde_json::{json, Value};
use std::path::Path;
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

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
        .current_dir(dir);
    cmd
}

fn page(data: Vec<Value>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "data": data,
        "pagination": {"page":1,"per_page":100,"total":data.len(),"total_pages":1,
                       "has_next":false,"has_prev":false}
    }))
}

fn pr(number: i64, branch: &str) -> Value {
    json!({
        "id": number, "repo_id": 1, "number": number, "title": format!("PR {number}"),
        "state": "open", "author_id": 1, "head_branch": branch, "base_branch": "main",
        "head_sha": "abc123", "head_repo_id": null, "future_field": "kept"
    })
}

async fn mount_common(server: &MockServer, pulls: Vec<Value>, number: i64) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr(9, "something-else")))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/repos/alice/demo/pulls/{number}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr(number, "feature")))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(page(pulls))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 1, "username": "alice", "email": null, "display_name": null,
            "avatar_url": null, "is_admin": false
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/review-requests"))
        .respond_with(page(vec![]))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines"))
        .respond_with(page(vec![
            json!({"id": 4, "repo_id": 1, "ref_name": "refs/pull/12/head",
                   "commit_sha": "abc123", "status": "success", "trigger_type": "pull_request"}),
            json!({"id": 5, "repo_id": 1, "ref_name": "refs/heads/feature",
                   "commit_sha": "other", "status": "success", "trigger_type": "push"}),
        ]))
        .mount(server)
        .await;
}

fn init_repo(dir: &Path, branch: &str) {
    git(dir, &["init", "-b", branch]);
    git(dir, &["config", "user.email", "t@example.invalid"]);
    git(dir, &["config", "user.name", "t"]);
    git(dir, &["commit", "--allow-empty", "-m", "init"]);
}

#[tokio::test]
async fn pr_url_selects_repo_and_rejects_contradictions() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let empty = TempDir::new().unwrap();
    let url = format!("{}/alice/demo/pull/12", server.uri());
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr(12, "feature")))
        .expect(1)
        .mount(&server)
        .await;

    // No -R: the URL names the repository.
    let out = ifg(&server, &home, empty.path())
        .args(["--json", "pr", "view", &url])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["number"], 12);

    // Matching -R is accepted... on a fresh server/mock.
    let server = MockServer::start().await;
    let url = format!("{}/alice/demo/pull/12", server.uri());
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr(12, "feature")))
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home, empty.path())
        .args(["-R", "alice/demo", "pr", "view", &url])
        .assert()
        .success();

    // Conflicting -R repository is refused before any request.
    let server = MockServer::start().await;
    let url = format!("{}/alice/demo/pull/12", server.uri());
    let out = ifg(&server, &home, empty.path())
        .args(["-R", "bob/other", "pr", "view", &url])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("points at alice/demo"), "{stderr}");
    assert!(stderr.contains("bob/other"), "{stderr}");
    assert!(server.received_requests().await.unwrap().is_empty());

    // Cross-host URL is refused against the configured IRONFORGE_URL.
    let server = MockServer::start().await;
    let out = ifg(&server, &home, empty.path())
        .args(["pr", "view", "https://other.example.com/alice/demo/pull/12"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(
        stderr.contains("does not match the target pull request URL")
            || stderr.contains("selected host"),
        "{stderr}"
    );
    assert!(server.received_requests().await.unwrap().is_empty());

    // Non-PR URL is a usage error.
    let server = MockServer::start().await;
    let out = ifg(&server, &home, empty.path())
        .args([
            "pr",
            "view",
            &format!("{}/alice/demo/issues/12", server.uri()),
        ])
        .assert()
        .code(2);
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("invalid pull request URL"));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn branch_selector_is_unique_or_refused_and_pr_name_is_not_inferred() {
    // Unique open PR for the branch.
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    init_repo(repo.path(), "feature");
    mount_common(&server, vec![pr(12, "feature")], 12).await;
    let out = ifg(&server, &home, repo.path())
        .args(["-R", "alice/demo", "--json", "pr", "view", "feature"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["number"], 12);

    // Two open PRs with the same branch: ambiguity is an error, not a guess.
    let server = MockServer::start().await;
    mount_common(&server, vec![pr(12, "feature"), pr(13, "feature")], 12).await;
    let out = ifg(&server, &home, repo.path())
        .args(["-R", "alice/demo", "pr", "view", "feature"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("multiple open pull requests"), "{stderr}");
    assert!(stderr.contains("#12") && stderr.contains("#13"), "{stderr}");
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.url.path() != "/api/v1/repos/alice/demo/pulls/12"));

    // A branch called pr-12 is only a branch unless it carries a marker.
    let server = MockServer::start().await;
    let repo = TempDir::new().unwrap();
    init_repo(repo.path(), "pr-12");
    git(
        repo.path(),
        &[
            "remote",
            "add",
            "origin",
            &format!("{}/git/alice/demo.git", server.uri()),
        ],
    );
    mount_common(&server, vec![pr(13, "other")], 12).await;
    let out = ifg(&server, &home, repo.path())
        .args(["pr", "view"])
        .assert()
        .failure();
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.url.path() != "/api/v1/repos/alice/demo/pulls/12"));
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("no open PR"));

    // A marker for another host is ignored too.
    git(
        repo.path(),
        &[
            "config",
            "--local",
            "branch.pr-12.ifgPull",
            "https://other.example.com/git/alice/demo.git#12",
        ],
    );
    let out = ifg(&server, &home, repo.path())
        .args(["pr", "view"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("no open PR"));
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.url.path() != "/api/v1/repos/alice/demo/pulls/12"));
}

#[tokio::test]
async fn custom_branch_marker_identifies_same_pr_across_view_status_and_pr_status() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    init_repo(repo.path(), "my-topic");
    let marker = format!("{}/git/alice/demo.git#12", server.uri());
    git(
        repo.path(),
        &[
            "remote",
            "add",
            "origin",
            &format!("{}/git/alice/demo.git", server.uri()),
        ],
    );
    git(
        repo.path(),
        &["config", "--local", "branch.my-topic.ifgPull", &marker],
    );
    mount_common(&server, vec![pr(12, "feature")], 12).await;

    let view = ifg(&server, &home, repo.path())
        .args(["--json", "pr", "view"])
        .assert()
        .success();
    let view: Value = serde_json::from_slice(&view.get_output().stdout).unwrap();
    assert_eq!(view["number"], 12);

    let pr_status = ifg(&server, &home, repo.path())
        .args(["--json", "pr", "status"])
        .assert()
        .success();
    let pr_status: Value = serde_json::from_slice(&pr_status.get_output().stdout).unwrap();
    assert_eq!(pr_status["current"][0]["number"], 12);

    let status = ifg(&server, &home, repo.path())
        .args(["--json", "status"])
        .assert()
        .success();
    let status: Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert_eq!(status["branch"], "my-topic");
    assert_eq!(status["pull"]["number"], 12);
    assert_eq!(status["pull"]["future_field"], "kept");
    assert_eq!(status["runs"].as_array().unwrap().len(), 1);
    assert_eq!(status["runs"][0]["id"], 4);
}

#[tokio::test]
async fn detached_worktree_marker_identifies_same_pr_across_commands() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    init_repo(repo.path(), "main");
    git(
        repo.path(),
        &[
            "remote",
            "add",
            "origin",
            &format!("{}/git/alice/demo.git", server.uri()),
        ],
    );
    let wt = repo.path().join("detached-wt");
    git(
        repo.path(),
        &["worktree", "add", "--detach", wt.to_str().unwrap(), "HEAD"],
    );
    git(
        &wt,
        &["config", "--local", "extensions.worktreeConfig", "true"],
    );
    git(
        &wt,
        &[
            "config",
            "--worktree",
            "ifg.pull",
            &format!("{}/git/alice/demo.git#12", server.uri()),
        ],
    );
    let head = git(&wt, &["rev-parse", "HEAD"]);
    git(&wt, &["config", "--worktree", "ifg.pullHead", &head]);
    mount_common(&server, vec![pr(12, "feature")], 12).await;

    let view = ifg(&server, &home, &wt)
        .args(["--json", "pr", "view"])
        .assert()
        .success();
    let view: Value = serde_json::from_slice(&view.get_output().stdout).unwrap();
    assert_eq!(view["number"], 12);

    let pr_status = ifg(&server, &home, &wt)
        .args(["--json", "pr", "status"])
        .assert()
        .success();
    let pr_status: Value = serde_json::from_slice(&pr_status.get_output().stdout).unwrap();
    assert!(pr_status["branch"].is_null());
    assert_eq!(pr_status["current"][0]["number"], 12);

    let status = ifg(&server, &home, &wt)
        .args(["--json", "status"])
        .assert()
        .success();
    let status: Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert_eq!(status["branch"], "(detached)");
    assert_eq!(status["pull"]["number"], 12);
    assert_eq!(status["runs"].as_array().unwrap().len(), 1);
    assert_eq!(status["runs"][0]["id"], 4);
    git(repo.path(), &["commit", "--allow-empty", "-m", "unrelated"]);
    git(&wt, &["switch", "--detach", "main"]);
    ifg(&server, &home, &wt)
        .args(["pr", "view"])
        .assert()
        .failure();
}

#[tokio::test]
async fn marker_for_another_repository_is_not_used() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    init_repo(repo.path(), "my-topic");
    git(
        repo.path(),
        &[
            "remote",
            "add",
            "origin",
            &format!("{}/git/alice/demo.git", server.uri()),
        ],
    );
    git(
        repo.path(),
        &[
            "config",
            "--local",
            "branch.my-topic.ifgPull",
            &format!("{}/git/bob/other.git#12", server.uri()),
        ],
    );
    mount_common(&server, vec![], 12).await;
    let out = ifg(&server, &home, repo.path())
        .args(["pr", "view"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("no open PR"));
}

#[tokio::test]
async fn closed_pr_is_not_current_while_explicit_view_still_works() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    init_repo(repo.path(), "my-topic");
    git(
        repo.path(),
        &[
            "remote",
            "add",
            "origin",
            &format!("{}/git/alice/demo.git", server.uri()),
        ],
    );
    git(
        repo.path(),
        &[
            "config",
            "--local",
            "branch.my-topic.ifgPull",
            &format!("{}/git/alice/demo.git#12", server.uri()),
        ],
    );
    let mut closed = pr(12, "feature");
    closed["state"] = json!("closed");
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(closed))
        .mount(&server)
        .await;
    mount_common(&server, vec![], 12).await;

    let view = ifg(&server, &home, repo.path())
        .args(["--json", "pr", "view"])
        .assert()
        .success();
    let view: Value = serde_json::from_slice(&view.get_output().stdout).unwrap();
    assert_eq!(view["number"], 12);
    assert_eq!(view["state"], "closed");

    let status = ifg(&server, &home, repo.path())
        .args(["--json", "status"])
        .assert()
        .success();
    let status: Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert!(status["pull"].is_null());
    assert_eq!(status["runs"], json!([]));

    let pr_status = ifg(&server, &home, repo.path())
        .args(["--json", "pr", "status"])
        .assert()
        .success();
    let pr_status: Value = serde_json::from_slice(&pr_status.get_output().stdout).unwrap();
    assert_eq!(pr_status["current"], json!([]));
}

#[tokio::test]
async fn status_follows_the_current_pr_head_sha_after_it_changes() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    init_repo(repo.path(), "my-topic");
    git(
        repo.path(),
        &[
            "remote",
            "add",
            "origin",
            &format!("{}/git/alice/demo.git", server.uri()),
        ],
    );
    git(
        repo.path(),
        &[
            "config",
            "--local",
            "branch.my-topic.ifgPull",
            &format!("{}/git/alice/demo.git#12", server.uri()),
        ],
    );
    let mut current = pr(12, "feature");
    current["head_sha"] = json!("new-head");
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(current))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines"))
        .respond_with(page(vec![
            json!({"id": 1, "repo_id": 1, "ref_name": "refs/pull/12/head",
                   "commit_sha": "old-head", "status": "success", "trigger_type": "pull_request"}),
            json!({"id": 2, "repo_id": 1, "ref_name": "refs/pull/12/head",
                   "commit_sha": "new-head", "status": "success", "trigger_type": "pull_request"}),
        ]))
        .mount(&server)
        .await;
    // `status` fetches the PR list, whose item carries the new head SHA.
    let mut listed = pr(12, "feature");
    listed["head_sha"] = json!("new-head");
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(page(vec![listed]))
        .mount(&server)
        .await;

    let status = ifg(&server, &home, repo.path())
        .args(["--json", "status"])
        .assert()
        .success();
    let status: Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert_eq!(status["pull"]["number"], 12);
    let ids: Vec<i64> = status["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|run| run["id"].as_i64())
        .collect();
    assert_eq!(ids, vec![2]);
}
