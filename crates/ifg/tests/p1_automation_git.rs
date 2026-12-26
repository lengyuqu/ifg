use assert_cmd::Command;
use serde_json::json;
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

fn command(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .args(["--no-input", "-R", "alice/demo"]);
    cmd
}

#[tokio::test]
async fn debug_retry_is_refused_before_any_write() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"pipeline": {"id":7}})))
        .expect(1)
        .mount(&server)
        .await;
    let output = command(&server, &home)
        .args(["ci", "retry", "7", "--debug"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&output.get_output().stderr).contains("not supported"));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn expired_watch_stops_before_emitting_events() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/events"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "events": [{"id": 12, "type": "push"}], "next_cursor": 12, "cursor_expired": true
        })))
        .expect(1)
        .mount(&server)
        .await;
    let output = command(&server, &home)
        .args(["events", "watch", "--since", "1", "--jsonl"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&output.get_output().stderr).contains("expired"));
    assert!(output.get_output().stdout.is_empty());
}

#[test]
fn clone_rejects_zero_depth_before_network() {
    Command::cargo_bin("ifg")
        .unwrap()
        .args(["repo", "clone", "alice/demo", "--depth", "0"])
        .assert()
        .code(2);
}

#[tokio::test]
async fn clone_depth_and_branch_use_real_git_transport() {
    use std::process::Command as Process;
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let source = home.path().join("source");
    std::fs::create_dir_all(&source).unwrap();
    let git = |args: &[&str]| {
        let result = Process::new("git")
            .current_dir(&source)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&result.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.invalid"]);
    std::fs::write(source.join("file"), "first").unwrap();
    git(&["add", "file"]);
    git(&["commit", "-qm", "first"]);
    git(&["tag", "feature"]);
    git(&["checkout", "-qb", "feature"]);
    std::fs::write(source.join("file"), "second").unwrap();
    git(&["commit", "-qam", "second"]);
    let dest = home.path().join("clone");
    let config = home.path().join("gitconfig");
    let rewrite = format!("{}/git/alice/demo.git", server.uri());
    std::fs::write(
        &config,
        format!(
            "[url \"file://{}\"]\n    insteadOf = {}\n",
            source.display(),
            rewrite
        ),
    )
    .unwrap();
    command(&server, &home)
        .env("GIT_CONFIG_GLOBAL", &config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "repo",
            "clone",
            "alice/demo",
            dest.to_str().unwrap(),
            "--depth",
            "1",
            "--branch",
            "feature",
            "--single-branch",
        ])
        .assert()
        .success();
    let shallow = Process::new("git")
        .args([
            "-C",
            dest.to_str().unwrap(),
            "rev-parse",
            "--is-shallow-repository",
        ])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&shallow.stdout).trim(), "true");
    let branch = Process::new("git")
        .args(["-C", dest.to_str().unwrap(), "branch", "--show-current"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&branch.stdout).trim(), "feature");
    assert_eq!(
        std::fs::read_to_string(dest.join("file")).unwrap(),
        "second"
    );
}
