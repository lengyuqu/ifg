//! P1 A-group: `issue develop --checkout|--worktree` local checkout helper,
//! conflicts, preflight, re-entry, and partial-success reporting.

use assert_cmd::Command;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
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
        .current_dir(dir)
        .args(["-R", "alice/demo", "issue", "develop", "3"]);
    cmd
}

struct Fixture {
    root: TempDir,
    home: TempDir,
    work: PathBuf,
    target: PathBuf,
    server: MockServer,
    fix_sha: String,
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
    git(
        &work,
        &["remote", "add", "origin", target.to_str().unwrap()],
    );
    git(&work, &["push", "origin", "main"]);
    git(&work, &["checkout", "-b", "issue-3-fix", "main"]);
    std::fs::write(work.join("base.txt"), "issue fix\n").unwrap();
    git(&work, &["add", "base.txt"]);
    git(&work, &["commit", "-m", "issue fix"]);
    git(&work, &["push", "origin", "issue-3-fix"]);
    let fix_sha = git(&work, &["rev-parse", "HEAD"]);
    for branch in ["issue-3-div", "issue-3-json"] {
        git(&work, &["checkout", "-b", branch, "main"]);
        git(&work, &["push", "origin", branch]);
    }
    git(&work, &["checkout", "main"]);
    git(
        &work,
        &["branch", "-D", "issue-3-fix", "issue-3-div", "issue-3-json"],
    );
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
    Fixture {
        root,
        home,
        work,
        target,
        server,
        fix_sha,
    }
}

async fn mount_develop(server: &MockServer, branch: &str, sha: &str, times: u64) {
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues/3/develop"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "name": branch, "base": "main", "sha": sha
        })))
        .expect(times)
        .mount(server)
        .await;
}

#[tokio::test]
async fn develop_checkout_branch_and_reentry() {
    let fx = fixture().await;
    mount_develop(&fx.server, "issue-3-fix", &fx.fix_sha, 2).await;
    // Untracked work in the current checkout must survive.
    std::fs::write(fx.work.join("untracked.txt"), "keep\n").unwrap();
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args(["--checkout"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout);
    assert!(stdout.contains("Created branch issue-3-fix"), "{stdout}");
    assert!(
        stdout.contains("Checked out branch 'issue-3-fix'"),
        "{stdout}"
    );
    assert_eq!(git(&fx.work, &["branch", "--show-current"]), "issue-3-fix");
    assert_eq!(git(&fx.work, &["rev-parse", "HEAD"]), fx.fix_sha);
    assert_eq!(
        std::fs::read_to_string(fx.work.join("untracked.txt")).unwrap(),
        "keep\n"
    );
    // Re-entry on the created branch is a no-op success.
    ifg(&fx.server, &fx.home, &fx.work)
        .args(["--checkout"])
        .assert()
        .success();
    assert_eq!(git(&fx.work, &["branch", "--show-current"]), "issue-3-fix");
    assert_eq!(git(&fx.work, &["rev-parse", "HEAD"]), fx.fix_sha);
}

#[tokio::test]
async fn develop_worktree_creates_updates_and_reenters() {
    let fx = fixture().await;
    let wt = fx.root.path().join("issue-wt");
    mount_develop(&fx.server, "issue-3-fix", &fx.fix_sha, 2).await;
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args(["--worktree", wt.to_str().unwrap()])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout);
    assert!(
        stdout.contains("Checked out branch 'issue-3-fix' in worktree"),
        "{stdout}"
    );
    assert_eq!(git(&wt, &["branch", "--show-current"]), "issue-3-fix");
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), fx.fix_sha);
    assert_eq!(git(&fx.work, &["branch", "--show-current"]), "main");
    assert_eq!(
        std::fs::read_to_string(fx.work.join("base.txt")).unwrap(),
        "base\n"
    );

    // Re-entry succeeds and a new server commit fast-forwards the worktree.
    ifg(&fx.server, &fx.home, &fx.work)
        .args(["--worktree", wt.to_str().unwrap()])
        .assert()
        .success();
    let updater = fx.root.path().join("updater");
    git(
        fx.root.path(),
        &[
            "clone",
            fx.target.to_str().unwrap(),
            updater.to_str().unwrap(),
        ],
    );
    git(&updater, &["checkout", "issue-3-fix"]);
    std::fs::write(updater.join("more.txt"), "more\n").unwrap();
    git(&updater, &["add", "more.txt"]);
    git(&updater, &["commit", "-m", "more"]);
    git(&updater, &["push", "origin", "issue-3-fix"]);
    let new_sha = git(&updater, &["rev-parse", "HEAD"]);
    let server = MockServer::start().await;
    // Same fixture repo but a fresh server: update its insteadOf mapping.
    let forge_url = format!("{}/git/alice/demo.git", server.uri());
    git(&fx.work, &["remote", "set-url", "origin", &forge_url]);
    git(
        &fx.work,
        &[
            "config",
            &format!("url.{}.insteadOf", fx.target.display()),
            &forge_url,
        ],
    );
    mount_develop(&server, "issue-3-fix", &new_sha, 1).await;
    ifg(&server, &fx.home, &fx.work)
        .args(["--worktree", wt.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), new_sha);
}

#[tokio::test]
async fn develop_conflicts_and_preflight_safety() {
    let fx = fixture().await;
    // Conflicting flags are usage errors with no request.
    ifg(&fx.server, &fx.home, &fx.work)
        .args(["--checkout", "--worktree", "x"])
        .assert()
        .code(2);
    ifg(&fx.server, &fx.home, &fx.work)
        .args(["--list", "--checkout"])
        .assert()
        .code(2);
    assert!(fx.server.received_requests().await.unwrap().is_empty());

    // Existing non-worktree directory is refused before creating a branch.
    let existing = fx.root.path().join("existing");
    std::fs::create_dir(&existing).unwrap();
    std::fs::write(existing.join("f"), "x").unwrap();
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args(["--worktree", existing.to_str().unwrap()])
        .assert()
        .code(2);
    assert!(String::from_utf8_lossy(&out.get_output().stderr)
        .contains("already exists and is not a worktree"));
    assert!(fx.server.received_requests().await.unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(existing.join("f")).unwrap(), "x");

    // Existing worktree on a different branch: server branch is created, the
    // worktree is left alone, and the error names the created branch + recovery.
    let other_wt = fx.root.path().join("other-wt");
    git(
        &fx.work,
        &[
            "worktree",
            "add",
            "-b",
            "other",
            other_wt.to_str().unwrap(),
            "main",
        ],
    );
    mount_develop(&fx.server, "issue-3-fix", &fx.fix_sha, 2).await;
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args(["--worktree", other_wt.to_str().unwrap()])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(
        stderr.contains("branch 'issue-3-fix' was created on alice/demo"),
        "{stderr}"
    );
    assert!(stderr.contains("local checkout failed"), "{stderr}");
    assert!(stderr.contains("git fetch"), "{stderr}");
    assert!(stderr.contains("refs/heads/issue-3-fix"), "{stderr}");
    assert!(!stderr.contains("ifp_fixture"), "{stderr}");
    assert_eq!(git(&other_wt, &["branch", "--show-current"]), "other");

    // Branch already checked out in another worktree.
    let busy_wt = fx.root.path().join("busy-wt");
    git(&fx.work, &["branch", "issue-3-fix", &fx.fix_sha]);
    git(
        &fx.work,
        &["worktree", "add", busy_wt.to_str().unwrap(), "issue-3-fix"],
    );
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args(["--checkout"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("already checked out at"), "{stderr}");
    assert!(
        stderr.contains("branch 'issue-3-fix' was created on alice/demo"),
        "{stderr}"
    );
    assert_eq!(git(&fx.work, &["branch", "--show-current"]), "main");
}

#[tokio::test]
async fn develop_checkout_dirty_conflict_preserves_work_and_reports_partial() {
    let fx = fixture().await;
    mount_develop(&fx.server, "issue-3-fix", &fx.fix_sha, 1).await;
    std::fs::write(fx.work.join("base.txt"), "local edit\n").unwrap();
    std::fs::write(fx.work.join("untracked.txt"), "keep\n").unwrap();
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args(["--checkout"])
        .assert()
        .failure();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout);
    assert!(stdout.contains("Created branch issue-3-fix"), "{stdout}");
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(
        stderr.contains("branch 'issue-3-fix' was created on alice/demo"),
        "{stderr}"
    );
    assert!(stderr.contains("local checkout failed"), "{stderr}");
    assert!(stderr.contains("recover with: git fetch"), "{stderr}");
    assert!(!stderr.contains("ifp_fixture"), "{stderr}");
    // Local work untouched and no branch/marker/stash left behind.
    assert_eq!(
        std::fs::read_to_string(fx.work.join("base.txt")).unwrap(),
        "local edit\n"
    );
    assert_eq!(
        std::fs::read_to_string(fx.work.join("untracked.txt")).unwrap(),
        "keep\n"
    );
    assert_eq!(git(&fx.work, &["branch", "--show-current"]), "main");
    assert!(!git_ok(
        &fx.work,
        &["rev-parse", "--verify", "--quiet", "refs/heads/issue-3-fix"]
    ));
    assert_eq!(git(&fx.work, &["stash", "list"]), "");
}

#[tokio::test]
async fn develop_diverged_branch_partial_failure_json() {
    let fx = fixture().await;
    // Local branch with a commit the server branch does not have.
    git(&fx.work, &["branch", "issue-3-json", "main"]);
    git(&fx.work, &["checkout", "issue-3-json"]);
    git(&fx.work, &["commit", "--allow-empty", "-m", "local only"]);
    let local_sha = git(&fx.work, &["rev-parse", "HEAD"]);
    git(&fx.work, &["checkout", "main"]);
    mount_develop(&fx.server, "issue-3-json", &fx.fix_sha, 1).await;
    let out = ifg(&fx.server, &fx.home, &fx.work)
        .args(["--json", "--checkout"])
        .assert()
        .failure();
    assert!(out.get_output().stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    let last = stderr.lines().last().unwrap();
    let error: Value = serde_json::from_str(last).unwrap();
    let message = error["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("branch 'issue-3-json' was created on alice/demo"),
        "{message}"
    );
    assert!(message.contains("diverged"), "{message}");
    assert!(message.contains("recover with: git fetch"), "{message}");
    assert!(!message.contains("ifp_fixture"), "{message}");
    assert_eq!(
        git(&fx.work, &["rev-parse", "refs/heads/issue-3-json"]),
        local_sha
    );
    assert_eq!(git(&fx.work, &["branch", "--show-current"]), "main");
}
