//! CLI regressions for the PR review flow against a controlled endpoint.
use assert_cmd::Command;
use serde_json::{json, Value};
use std::path::Path;
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PR: &str = "/api/v1/repos/alice/repo/pulls/1";
const REVIEWERS: &str = "/api/v1/repos/alice/repo/pulls/1/reviewers";
const HEAD: &str = "1111111111111111111111111111111111111111";

fn cli(server: &MockServer, temp: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_fixture")
        .env("XDG_CONFIG_HOME", temp.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", temp.path().join("git-global-config"))
        .args(["--no-input", "-R", "alice/repo", "pr"]);
    cmd
}

fn run(cmd: &mut Command) -> Value {
    let output = cmd.assert().success();
    serde_json::from_slice(&output.get_output().stdout).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let result = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join(".git/config-test-global"))
        .envs([
            ("GIT_AUTHOR_NAME", "Test"),
            ("GIT_AUTHOR_EMAIL", "test@ifg.invalid"),
            ("GIT_COMMITTER_NAME", "Test"),
            ("GIT_COMMITTER_EMAIL", "test@ifg.invalid"),
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout)
        .unwrap()
        .trim_end()
        .to_string()
}

#[tokio::test]
async fn reviewer_conflict_and_partial_state_are_reported() {
    let server = MockServer::start().await;
    let temp = TempDir::new().unwrap();
    cli(&server, &temp)
        .args([
            "edit",
            "1",
            "--add-reviewer",
            " Bob ",
            "--remove-reviewer",
            "bob",
        ])
        .assert()
        .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());

    let state = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let read_state = state.clone();
    Mock::given(method("GET"))
        .and(path(REVIEWERS))
        .respond_with(move |_: &wiremock::Request| {
            let value = if read_state.load(std::sync::atomic::Ordering::Relaxed) {
                json!([{"username":"bob"}])
            } else {
                json!([])
            };
            ResponseTemplate::new(200).set_body_json(value)
        })
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(REVIEWERS))
        .and(body_json(json!({"username":"bob"})))
        .respond_with(move |_: &wiremock::Request| {
            state.store(true, std::sync::atomic::Ordering::Relaxed);
            ResponseTemplate::new(201).set_body_json(json!({"username":"bob"}))
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(REVIEWERS))
        .and(body_json(json!({"username":"missing"})))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code":"FORBIDDEN","message":"reviewer not permitted"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = cli(&server, &temp)
        .args([
            "edit",
            "1",
            "--add-reviewer",
            "bob",
            "--add-reviewer",
            "BOB",
            "--add-reviewer",
            "missing",
            "--title",
            "metadata",
        ])
        .assert()
        .code(4);
    let err = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(err.contains("requested reviewer bob"), "{err}");
    assert!(err.contains("pr reviewers list 1"), "{err}");
    assert!(!server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .any(|req| req.method.as_str() == "PATCH"));
}

#[tokio::test]
async fn fill_modes_use_only_head_history_and_keep_multiline_messages() {
    let root = TempDir::new().unwrap();
    git(root.path(), &["init", "-b", "main"]);
    git(
        root.path(),
        &["commit", "--allow-empty", "-m", "base commit"],
    );
    git(root.path(), &["branch", "feature"]);
    git(
        root.path(),
        &["commit", "--allow-empty", "-m", "base-only change"],
    );
    git(root.path(), &["switch", "feature"]);
    git(
        root.path(),
        &[
            "commit",
            "--allow-empty",
            "-m",
            "First subject",
            "-m",
            "first line\n\nsecond paragraph",
        ],
    );
    git(
        root.path(),
        &["merge", "--no-ff", "-m", "Merge base", "main"],
    );
    git(
        root.path(),
        &[
            "commit",
            "--allow-empty",
            "-m",
            "Second subject",
            "-m",
            "second body",
        ],
    );

    for (flag, title, body) in [
        (
            "--fill-first",
            "First subject",
            "first line\n\nsecond paragraph",
        ),
        (
            "--fill-verbose",
            "First subject",
            "First subject\n\nfirst line\n\nsecond paragraph\n\nSecond subject\n\nsecond body",
        ),
        (
            "--fill",
            "First subject",
            "- First subject\n- Second subject",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/alice/repo/pulls"))
            .and(body_json(
                json!({"base":"main","head":"feature","title":title,"body":body,"draft":false}),
            ))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number":1})))
            .expect(1)
            .mount(&server)
            .await;
        run(cli(&server, &root).current_dir(root.path()).args([
            "create", "--head", "feature", "--base", "main", flag, "--json",
        ]));
    }
    let server = MockServer::start().await;
    cli(&server, &root)
        .current_dir(root.path())
        .args(["create", "--head", "main", "--base", "main", "--fill-first"])
        .assert()
        .code(2);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn legacy_server_never_receives_new_merge_or_rebase_write() {
    let server = MockServer::start().await;
    let temp = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path(PR))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(2)
        .mount(&server)
        .await;
    cli(&server, &temp)
        .args(["merge", "1", "--subject", "custom"])
        .assert()
        .failure();
    cli(&server, &temp)
        .args(["update-branch", "1", "--rebase", "--expected-head", HEAD])
        .assert()
        .failure();
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.method.as_str() == "GET"));
}

#[tokio::test]
async fn filtered_legacy_diff_checks_rename_sides_and_patch_integrity() {
    let server = MockServer::start().await;
    let temp = TempDir::new().unwrap();
    let diff = concat!(
        "diff --git a/old name b/new name\nsimilarity index 100%\nrename from old name\nrename to new name\n",
        "diff --git \"a/dir/\\344\\270\\255 file\" \"b/dir/\\344\\270\\255 file\"\n",
        "deleted file mode 100644\n--- \"a/dir/\\344\\270\\255 file\"\n+++ /dev/null\n@@ -1 +0,0 @@\n-text\n",
        "diff --git a/image.bin b/image.bin\nBinary files a/image.bin and b/image.bin differ\n",
    );
    Mock::given(method("GET"))
        .and(path(format!("{PR}/diff")))
        .respond_with(ResponseTemplate::new(200).set_body_string(diff))
        .mount(&server)
        .await;
    let output = cli(&server, &temp)
        .args([
            "diff",
            "1",
            "--name-only",
            "--exclude",
            "old *",
            "--exclude",
            "*.bin",
        ])
        .assert()
        .success();
    assert_eq!(output.get_output().stdout, "dir/中 file\n".as_bytes());
    let output = cli(&server, &temp)
        .args([
            "diff",
            "1",
            "--patch",
            "--exclude",
            "new *",
            "--exclude",
            "*.bin",
        ])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(text.starts_with("diff --git \"a/dir/"));
    assert!(!text.contains("rename") && !text.contains("image.bin"));
    cli(&server, &temp)
        .args(["diff", "1", "--patch", "--exclude", "old *"])
        .assert()
        .failure();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{PR}/diff")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"files_truncated":true,"files_changed":[]})),
        )
        .mount(&server)
        .await;
    let failed = cli(&server, &temp)
        .args(["diff", "1", "--name-only", "--exclude", "*.bin"])
        .assert()
        .failure();
    assert!(failed.get_output().stdout.is_empty());
}

#[tokio::test]
async fn checkout_submodule_recursion_is_opt_in_and_preserves_dirty_files() {
    let server = MockServer::start().await;
    let temp = TempDir::new().unwrap();
    let create = |name: &str| {
        let dir = temp.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        git(&dir, &["init", "-b", "main"]);
        git(&dir, &["commit", "--allow-empty", "-m", "initial"]);
        dir
    };
    let nested = create("nested");
    std::fs::write(nested.join("nested.txt"), "nested content\n").unwrap();
    git(&nested, &["add", "."]);
    git(&nested, &["commit", "-m", "nested"]);
    let child = create("child");
    std::fs::write(child.join("child.txt"), "initial content\n").unwrap();
    git(&child, &["add", "child.txt"]);
    git(&child, &["commit", "-m", "child"]);
    git(
        &child,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            nested.to_str().unwrap(),
            "nested",
        ],
    );
    git(&child, &["commit", "-am", "add nested submodule"]);

    let main = create("main");
    let remote = temp.path().join("remote.git");
    git(&main, &["init", "--bare", remote.to_str().unwrap()]);
    git(
        &main,
        &["remote", "add", "fixture", remote.to_str().unwrap()],
    );
    git(&main, &["switch", "-c", "feature"]);
    git(
        &main,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            child.to_str().unwrap(),
            "child",
        ],
    );
    git(&main, &["commit", "-am", "add child"]);
    git(&main, &["push", "fixture", "feature"]);
    git(&main, &["switch", "main"]);
    git(
        &main,
        &[
            "config",
            &format!("url.{}.insteadOf", remote.display()),
            &format!("{}/git/alice/repo.git", server.uri()),
        ],
    );
    Mock::given(method("GET")).and(path(PR))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":1, "number":1, "repo_id":1, "author_id":1, "head_branch":"feature", "base_branch":"main",
            "title":"Checkout", "state":"open",
        }))).mount(&server).await;

    let target = temp.path().join("linked");
    let args = ["checkout", "1", "--worktree", target.to_str().unwrap()];
    cli(&server, &temp)
        .current_dir(&main)
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args(args)
        .assert()
        .success();
    assert!(!target.join("child/child.txt").exists());
    cli(&server, &temp)
        .current_dir(&main)
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args(args)
        .arg("--recurse-submodules")
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(target.join("child/nested/nested.txt")).unwrap(),
        "nested content\n"
    );

    std::fs::write(target.join("child/child.txt"), "local dirty file\n").unwrap();
    std::fs::write(child.join("child.txt"), "new committed content\n").unwrap();
    git(&child, &["commit", "-am", "update child"]);
    git(&main, &["switch", "feature"]);
    git(&main.join("child"), &["fetch", "origin", "main"]);
    git(&main.join("child"), &["switch", "--detach", "FETCH_HEAD"]);
    git(&main, &["commit", "-am", "move child gitlink"]);
    git(&main, &["push", "fixture", "feature"]);
    git(&main, &["switch", "main"]);
    let failed = cli(&server, &temp)
        .current_dir(&main)
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args(args)
        .arg("--recurse-submodules")
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&failed.get_output().stderr);
    assert!(
        stderr.contains("recursive submodule update failed"),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("child/child.txt")).unwrap(),
        "local dirty file\n"
    );
    assert_eq!(
        git(&target, &["rev-parse", "HEAD"]),
        git(&main, &["rev-parse", "feature"])
    );
}
