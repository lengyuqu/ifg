//! P1 A-group: `pr checkout` worktrees, detached/custom branch markers,
//! re-entry, conflicts, cleanup, and dirty work tree safety.

use assert_cmd::Command;
use serde_json::json;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn git(dir: &Path, args: &[&str]) -> String {
    let result = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .envs([
            ("GIT_AUTHOR_NAME", "ifg-test"),
            ("GIT_AUTHOR_EMAIL", "test@example.invalid"),
            ("GIT_COMMITTER_NAME", "ifg-test"),
            ("GIT_COMMITTER_EMAIL", "test@example.invalid"),
            (
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            ),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8_lossy(&result.stdout).trim().to_string()
}

fn git_status(dir: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
        .status
        .success()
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

struct Fixture {
    _root: TempDir,
    home: TempDir,
    work: PathBuf,
    target: PathBuf,
    server: MockServer,
    sha1: String,
    sha2: String,
}

fn pull(number: i64, branch: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": number, "repo_id": 1, "number": number, "title": format!("PR {number}"),
        "state": "open", "author_id": 1, "head_branch": branch, "base_branch": "main",
        "head_repo_id": null, "head_sha": "0123456789abcdef0123456789abcdef01234567"
    }))
}

async fn fixture() -> Fixture {
    let server = MockServer::start().await;
    let root = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let work = root.path().join("work");
    let target = root.path().join("target.git");
    std::fs::create_dir(&work).unwrap();
    git(
        root.path(),
        &["init", "--bare", "-b", "main", target.to_str().unwrap()],
    );
    git(&work, &["init", "-b", "main"]);
    std::fs::write(work.join("base.txt"), "base\n").unwrap();
    git(&work, &["add", "base.txt"]);
    git(&work, &["commit", "-m", "base"]);
    let origin = work.join("target.git");
    let _ = origin;
    git(
        &work,
        &["remote", "add", "origin", target.to_str().unwrap()],
    );
    git(&work, &["push", "origin", "main"]);
    for branch in ["feature1", "feature2"] {
        git(&work, &["checkout", "-b", branch, "main"]);
        std::fs::write(work.join("base.txt"), format!("{branch}\n")).unwrap();
        git(&work, &["add", "base.txt"]);
        git(&work, &["commit", "-m", branch]);
        git(&work, &["push", "origin", branch]);
        git(&work, &["checkout", "main"]);
    }
    let sha1 = git(&work, &["rev-parse", "feature1"]);
    let sha2 = git(&work, &["rev-parse", "feature2"]);
    let forge_url = format!("{}/git/alice/demo.git", server.uri());
    git(&work, &["remote", "set-url", "origin", &forge_url]);
    git(
        &work,
        &[
            "config",
            &format!("url.{}.insteadOf", target.display()),
            &forge_url,
        ],
    );
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/1"))
        .respond_with(pull(1, "feature1"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/2"))
        .respond_with(pull(2, "feature2"))
        .mount(&server)
        .await;
    Fixture {
        _root: root,
        home,
        work,
        target,
        server,
        sha1,
        sha2,
    }
}

#[tokio::test]
async fn parallel_worktrees_custom_branch_detached_and_reentry() {
    let fx = fixture().await;
    let root = fx.work.parent().unwrap();
    let wt1 = root.join("wt1");
    let wt2 = root.join("wt2");
    let marker_base = format!("{}/git/alice/demo.git", fx.server.uri());

    // Dirty main worktree must stay untouched while other worktrees are created.
    std::fs::write(fx.work.join("base.txt"), "dirty main\n").unwrap();
    std::fs::write(fx.work.join("local-note.txt"), "keep me\n").unwrap();
    let main_head = git(&fx.work, &["rev-parse", "HEAD"]);

    ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "1",
            "--worktree",
            wt1.to_str().unwrap(),
            "--branch",
            "custom-one",
        ])
        .assert()
        .success();
    assert_eq!(git(&wt1, &["branch", "--show-current"]), "custom-one");
    assert_eq!(git(&wt1, &["rev-parse", "HEAD"]), fx.sha1);
    assert_eq!(
        git(
            &fx.work,
            &["config", "--local", "--get", "branch.custom-one.ifgPull"]
        ),
        format!("{marker_base}#1")
    );
    assert_eq!(git(&fx.work, &["branch", "--show-current"]), "main");
    assert_eq!(git(&fx.work, &["rev-parse", "HEAD"]), main_head);
    assert_eq!(
        std::fs::read_to_string(fx.work.join("base.txt")).unwrap(),
        "dirty main\n"
    );
    assert_eq!(
        std::fs::read_to_string(fx.work.join("local-note.txt")).unwrap(),
        "keep me\n"
    );

    // Second PR in parallel, detached with a per-worktree marker.
    ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "2",
            "--worktree",
            wt2.to_str().unwrap(),
            "--detach",
        ])
        .assert()
        .success();
    assert!(!git_status(
        &wt2,
        &["symbolic-ref", "--quiet", "--short", "HEAD"]
    ));
    assert_eq!(git(&wt2, &["rev-parse", "HEAD"]), fx.sha2);
    assert_eq!(
        git(&wt2, &["config", "--worktree", "--get", "ifg.pull"]),
        format!("{marker_base}#2")
    );
    // Main worktree does not inherit the detached worktree's marker.
    assert!(!git_status(
        &fx.work,
        &["config", "--worktree", "--get", "ifg.pull"]
    ));

    // Re-entry updates the worktree fast-forward only.
    let updater = root.join("updater");
    git(
        root,
        &[
            "clone",
            fx.target.to_str().unwrap(),
            updater.to_str().unwrap(),
        ],
    );
    git(&updater, &["checkout", "feature1"]);
    std::fs::write(updater.join("base.txt"), "feature1 v2\n").unwrap();
    git(&updater, &["add", "base.txt"]);
    git(&updater, &["commit", "-m", "feature1 v2"]);
    git(&updater, &["push", "origin", "feature1"]);
    let updated_sha = git(&updater, &["rev-parse", "HEAD"]);
    ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "1",
            "--worktree",
            wt1.to_str().unwrap(),
            "--branch",
            "custom-one",
        ])
        .assert()
        .success();
    assert_eq!(git(&wt1, &["rev-parse", "HEAD"]), updated_sha);
    assert_eq!(git(&wt1, &["branch", "--show-current"]), "custom-one");

    // Detached re-entry at the same commit is a no-op success.
    ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "2",
            "--worktree",
            wt2.to_str().unwrap(),
            "--detach",
        ])
        .assert()
        .success();
    assert_eq!(git(&wt2, &["rev-parse", "HEAD"]), fx.sha2);
    assert_eq!(git(&wt2, &["branch", "--show-current"]), "");
}

#[tokio::test]
async fn conflict_cases_do_not_overwrite_or_leave_partial_state() {
    let fx = fixture().await;
    let root = fx.work.parent().unwrap();
    let wt1 = root.join("wt1");
    let marker_base = format!("{}/git/alice/demo.git", fx.server.uri());
    ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "1",
            "--worktree",
            wt1.to_str().unwrap(),
            "--branch",
            "custom-one",
        ])
        .assert()
        .success();

    // Existing non-worktree directory.
    let existing = root.join("existing");
    std::fs::create_dir(&existing).unwrap();
    std::fs::write(existing.join("keep.txt"), "data").unwrap();
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "2",
            "--worktree",
            existing.to_str().unwrap(),
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(
        stderr.contains("already exists and is not a worktree"),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(existing.join("keep.txt")).unwrap(),
        "data"
    );

    // Branch already checked out at another worktree.
    let wt3 = root.join("wt3");
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "2",
            "--worktree",
            wt3.to_str().unwrap(),
            "--branch",
            "custom-one",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("already checked out at"), "{stderr}");
    assert!(!wt3.exists());

    // Existing unassociated local branch.
    git(&fx.work, &["branch", "taken", "main"]);
    let taken_head = git(&fx.work, &["rev-parse", "taken"]);
    let wt4 = root.join("wt4");
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "2",
            "--worktree",
            wt4.to_str().unwrap(),
            "--branch",
            "taken",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("not associated with PR #2"), "{stderr}");
    assert!(!wt4.exists());
    assert_eq!(git(&fx.work, &["rev-parse", "taken"]), taken_head);

    // Existing worktree belongs to another PR.
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "2",
            "--worktree",
            wt1.to_str().unwrap(),
            "--branch",
            "custom-one",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(
        stderr.contains("not associated with this pull request"),
        "{stderr}"
    );
    assert_eq!(git(&wt1, &["rev-parse", "HEAD"]), fx.sha1);

    // Invalid branch name is a usage error before any fetch/side effect.
    ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "2",
            "--branch",
            "a..b",
        ])
        .assert()
        .code(2);
    // --branch and --detach conflict.
    ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "2",
            "--branch",
            "x",
            "--detach",
        ])
        .assert()
        .code(2);

    // Failure while creating a worktree cleans up the new branch and marker.
    let blocker = root.join("blocker");
    std::fs::write(&blocker, "not a directory").unwrap();
    let bad_path = blocker.join("wt");
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "2",
            "--worktree",
            bad_path.to_str().unwrap(),
            "--branch",
            "cleanup-check",
        ])
        .assert()
        .failure();
    assert!(!out.get_output().stderr.is_empty());
    assert!(!git_status(
        &fx.work,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "refs/heads/cleanup-check"
        ]
    ));
    assert!(!git_status(
        &fx.work,
        &["config", "--local", "--get", "branch.cleanup-check.ifgPull"]
    ));

    // Diverged local branch in a worktree: re-entry refuses, keeps the commit.
    std::fs::write(wt1.join("local.txt"), "local\n").unwrap();
    git(&wt1, &["add", "local.txt"]);
    git(&wt1, &["commit", "-m", "local work"]);
    let diverged = git(&wt1, &["rev-parse", "HEAD"]);
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "1",
            "--worktree",
            wt1.to_str().unwrap(),
            "--branch",
            "custom-one",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("diverged"), "{stderr}");
    assert_eq!(git(&wt1, &["rev-parse", "HEAD"]), diverged);
    assert_eq!(git(&wt1, &["branch", "--show-current"]), "custom-one");
    // Marker remains the exact host/repository association.
    assert_eq!(
        git(
            &fx.work,
            &["config", "--local", "--get", "branch.custom-one.ifgPull"]
        ),
        format!("{marker_base}#1")
    );
}

#[tokio::test]
async fn dirty_workspace_conflict_fails_without_overwriting_or_stashing() {
    let server = MockServer::start().await;
    let root = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let work = root.path().join("work");
    let target = root.path().join("target.git");
    std::fs::create_dir(&work).unwrap();
    git(
        root.path(),
        &["init", "--bare", "-b", "main", target.to_str().unwrap()],
    );
    git(&work, &["init", "-b", "main"]);
    std::fs::write(work.join("base.txt"), "base\n").unwrap();
    git(&work, &["add", "base.txt"]);
    git(&work, &["commit", "-m", "base"]);
    git(
        &work,
        &["remote", "add", "origin", target.to_str().unwrap()],
    );
    git(&work, &["push", "origin", "main"]);
    git(&work, &["checkout", "-b", "feature", "main"]);
    std::fs::write(work.join("base.txt"), "from pr\n").unwrap();
    git(&work, &["add", "base.txt"]);
    git(&work, &["commit", "-m", "feature"]);
    git(&work, &["push", "origin", "feature"]);
    let pr_sha = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["checkout", "main"]);
    let forge_url = format!("{}/git/alice/demo.git", server.uri());
    git(&work, &["remote", "set-url", "origin", &forge_url]);
    git(
        &work,
        &[
            "config",
            &format!("url.{}.insteadOf", target.display()),
            &forge_url,
        ],
    );
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pulls/1"))
        .respond_with(pull(1, "feature"))
        .mount(&server)
        .await;

    // Conflicting local edit: fails, keeps content, branch and no stash.
    std::fs::write(work.join("base.txt"), "local edit\n").unwrap();
    std::fs::write(work.join("untracked.txt"), "keep\n").unwrap();
    let out = ifg(&server, &home, &work)
        .args(["-R", "alice/demo", "pr", "checkout", "1"])
        .assert()
        .failure();
    assert!(!out.get_output().stderr.is_empty());
    assert_eq!(
        std::fs::read_to_string(work.join("base.txt")).unwrap(),
        "local edit\n"
    );
    assert_eq!(
        std::fs::read_to_string(work.join("untracked.txt")).unwrap(),
        "keep\n"
    );
    assert_eq!(git(&work, &["branch", "--show-current"]), "main");
    assert!(!git_status(
        &work,
        &["rev-parse", "--verify", "--quiet", "refs/heads/pr-1"]
    ));
    assert!(!git_status(
        &work,
        &["config", "--local", "--get", "branch.pr-1.ifgPull"]
    ));
    assert_eq!(git(&work, &["stash", "list"]), "");

    // Non-conflicting dirty file is carried along, not overwritten or stashed.
    std::fs::write(work.join("base.txt"), "base\n").unwrap();
    ifg(&server, &home, &work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "1",
            "--branch",
            "dirty-safe",
        ])
        .assert()
        .success();
    assert_eq!(git(&work, &["branch", "--show-current"]), "dirty-safe");
    assert_eq!(git(&work, &["rev-parse", "HEAD"]), pr_sha);
    assert_eq!(
        std::fs::read_to_string(work.join("base.txt")).unwrap(),
        "from pr\n"
    );
    assert_eq!(
        std::fs::read_to_string(work.join("untracked.txt")).unwrap(),
        "keep\n"
    );
    assert_eq!(git(&work, &["stash", "list"]), "");
}

#[tokio::test]
async fn detached_checkout_in_current_worktree_records_marker_and_refuses_divergence() {
    let fx = fixture().await;
    ifg(&fx.server, &fx.home, &fx.work)
        .args(["-R", "alice/demo", "pr", "checkout", "2", "--detach"])
        .assert()
        .success();
    assert!(!git_status(
        &fx.work,
        &["symbolic-ref", "--quiet", "--short", "HEAD"]
    ));
    assert_eq!(git(&fx.work, &["rev-parse", "HEAD"]), fx.sha2);
    assert_eq!(
        git(&fx.work, &["config", "--worktree", "--get", "ifg.pull"]),
        format!("{}/git/alice/demo.git#2", fx.server.uri())
    );
    // Re-entry is a no-op success.
    ifg(&fx.server, &fx.home, &fx.work)
        .args(["-R", "alice/demo", "pr", "checkout", "2", "--detach"])
        .assert()
        .success();
    // A local detached commit makes the PR head no longer a fast-forward;
    // re-entry refuses instead of resetting.
    git(
        &fx.work,
        &["commit", "--allow-empty", "-m", "detached local"],
    );
    let local = git(&fx.work, &["rev-parse", "HEAD"]);
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args(["-R", "alice/demo", "pr", "checkout", "2", "--detach"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("diverged"), "{stderr}");
    assert_eq!(git(&fx.work, &["rev-parse", "HEAD"]), local);
}

#[tokio::test]
async fn existing_marked_branch_can_be_attached_in_a_new_worktree() {
    let fx = fixture().await;
    let root = fx.work.parent().unwrap();
    let wt = root.join("attach-wt");
    git(&fx.work, &["branch", "pre-made", "main"]);
    git(
        &fx.work,
        &[
            "config",
            "--local",
            "branch.pre-made.ifgPull",
            &format!("{}/git/alice/demo.git#1", fx.server.uri()),
        ],
    );
    ifg(&fx.server, &fx.home, &fx.work)
        .args([
            "-R",
            "alice/demo",
            "pr",
            "checkout",
            "1",
            "--worktree",
            wt.to_str().unwrap(),
            "--branch",
            "pre-made",
        ])
        .assert()
        .success();
    assert_eq!(git(&wt, &["branch", "--show-current"]), "pre-made");
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), fx.sha1);
    assert_eq!(git(&fx.work, &["branch", "--show-current"]), "main");
}
