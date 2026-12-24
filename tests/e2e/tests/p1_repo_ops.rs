//! D-group real E2E against a disposable IronForge instance: branch/tag
//! lifecycle (with git ls-remote verification), commit diff/signature,
//! stars/watches, fork --org, topics, transfer with P0 release asset
//! regression, mirrors using the same isolated instance and test PATs, and
//! repository autolinks. Run:
//!   cargo test -p ifg-e2e --test p1_repo_ops --locked -- --ignored

use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use assert_cmd::Command as IfgCommand;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

fn e2e_url() -> String {
    std::env::var("IFG_E2E_URL").unwrap_or_else(|_| "http://localhost:8080".into())
}

/// URL that reaches the server from inside the container (for mirror clients).
fn internal_url() -> String {
    std::env::var("IFG_E2E_INTERNAL_URL").unwrap_or_else(|_| e2e_url())
}

fn run_id() -> String {
    format!(
        "ro-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
            % 1_000_000_000_000
    )
}

fn anonymous() -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p1-repo-ops-e2e")
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

fn pat_client(pat: &str) -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p1-repo-ops-e2e")
        .token(Secret::new(pat))
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

struct Account {
    username: String,
    pat: String,
    id: i64,
    home_path: PathBuf,
    _home: TempDir,
}

impl Account {
    async fn bootstrap(suffix: &str) -> Self {
        let id = run_id();
        let username = format!("{id}-{suffix}");
        let password = "Zq7!Pass-repo-ops";
        let registered: Value = serde_json::from_slice(
            &anonymous()
                .raw(
                    Method::POST,
                    "users/register",
                    Some(&json!({
                        "username": username,
                        "email": format!("{username}@ifg.invalid"),
                        "password": password
                    })),
                )
                .await
                .expect("register account"),
        )
        .unwrap();
        let jwt = registered["token"].as_str().expect("register token");
        let created: Value = serde_json::from_slice(
            &pat_client(jwt)
                .raw(
                    Method::POST,
                    "users/tokens",
                    Some(&json!({
                        "name": format!("{username}-pat"),
                        "scopes": "repo,user"
                    })),
                )
                .await
                .expect("create PAT"),
        )
        .unwrap();
        let pat = created["token"].as_str().expect("PAT token").to_string();
        let me: Value = serde_json::from_slice(
            &pat_client(&pat)
                .raw(Method::GET, "users/me", None)
                .await
                .expect("me"),
        )
        .unwrap();
        let id = me["id"].as_i64().expect("user id");
        let home = TempDir::new().unwrap();
        Self {
            username,
            pat,
            id,
            home_path: home.path().to_path_buf(),
            _home: home,
        }
    }

    fn ifg(&self) -> IfgCommand {
        let mut command = IfgCommand::cargo_bin("ifg").unwrap();
        command
            .env("XDG_CONFIG_HOME", &self.home_path)
            .env("IRONFORGE_URL", e2e_url())
            .env("IRONFORGE_PAT", &self.pat)
            .env_remove("IFG_NO_INPUT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .timeout(Duration::from_secs(90));
        command
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        self.ifg().args(args).output().expect("ifg runs")
    }

    fn run_with_stdin(&self, args: &[&str], stdin: &str) -> std::process::Output {
        self.ifg()
            .args(args)
            .write_stdin(stdin.to_string())
            .output()
            .expect("ifg runs")
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "ifg {args:?} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("utf-8 stdout")
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).expect("JSON stdout")
    }

    fn json_stdin(&self, args: &[&str], stdin: &str) -> Value {
        let output = self.run_with_stdin(args, stdin);
        assert!(
            output.status.success(),
            "ifg {args:?} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("JSON stdout")
    }

    fn fail(&self, args: &[&str], expected_code: i32) -> String {
        let output = self.run(args);
        assert!(
            !output.status.success(),
            "ifg {args:?} unexpectedly succeeded: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(
            output.status.code(),
            Some(expected_code),
            "ifg {args:?}: stderr {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = StdCommand::new("git")
            .args(args)
            .current_dir(dir)
            .envs([
                ("GIT_AUTHOR_NAME", "ifg-e2e"),
                ("GIT_AUTHOR_EMAIL", "ifg-e2e@ifg.invalid"),
                ("GIT_COMMITTER_NAME", "ifg-e2e"),
                ("GIT_COMMITTER_EMAIL", "ifg-e2e@ifg.invalid"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_CONFIG_COUNT", "1"),
            ])
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", e2e_url().trim_end_matches('/')),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.pat),
            )
            .output()
            .expect("git is installed");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn ls_remote(&self, repo: &str) -> Vec<(String, String)> {
        let dir = self._home.path();
        let url = format!("{}/git/{repo}.git", e2e_url().trim_end_matches('/'));
        let output = self.git(dir, &["ls-remote", &url]);
        output
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                Some((parts.next()?.to_string(), parts.next()?.to_string()))
            })
            .collect()
    }

    fn remote_ref(&self, repo: &str, reference: &str) -> Option<String> {
        self.ls_remote(repo)
            .into_iter()
            .find(|(_, name)| name == reference)
            .map(|(sha, _)| sha)
    }
}

fn clone_repo(account: &Account, repo: &str, dir: &Path) -> PathBuf {
    let url = format!("{}/git/{repo}.git", e2e_url().trim_end_matches('/'));
    account.git(dir, &["clone", &url, "clone"]);
    dir.join("clone")
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

async fn create_org(account: &Account, name: &str) {
    let response = account
        .client()
        .raw(
            Method::POST,
            "orgs",
            Some(&json!({"name": name, "display_name": name})),
        )
        .await
        .expect("create org");
    let _: Value = serde_json::from_slice(&response).expect("org JSON");
}

async fn add_member(owner: &Account, org: &str, member_id: i64, role: &str) {
    let _: Value = serde_json::from_slice(
        &owner
            .client()
            .raw(
                Method::POST,
                &format!("orgs/{org}/members"),
                Some(&json!({"user_id": member_id, "role": role})),
            )
            .await
            .expect("add org member"),
    )
    .expect("member JSON");
}

impl Account {
    fn client(&self) -> Client {
        pat_client(&self.pat)
    }
}

#[tokio::test]
#[ignore = "needs a disposable IronForge (scripts/e2e-docker.sh --repo-ops)"]
async fn repo_ops_end_to_end() {
    let owner = Account::bootstrap("owner").await;
    let member = Account::bootstrap("member").await;
    let outsider = Account::bootstrap("outsider").await;
    let id = run_id();
    let org = format!("{id}-org");
    let org2 = format!("{id}-org2");
    create_org(&owner, &org).await;
    add_member(&owner, &org, member.id, "member").await;
    create_org(&outsider, &org2).await;

    // ── Source repository and real Git refs ────────────────────────────────
    let source_name = "source";
    let source = format!("{}/{}", owner.username, source_name);
    owner.ok(&["repo", "create", source_name, "--init"]);
    let work = TempDir::new().unwrap();
    let clone = clone_repo(&owner, &source, work.path());
    write_file(&clone.join("a.txt"), "one\n");
    owner.git(&clone, &["add", "-A"]);
    owner.git(&clone, &["commit", "-m", "first"]);
    let sha1 = owner.git(&clone, &["rev-parse", "HEAD"]);
    owner.git(&clone, &["branch", "feature/one"]);
    owner.git(&clone, &["tag", "v1"]);
    owner.git(&clone, &["push", "origin", "main"]);
    owner.git(&clone, &["push", "origin", "refs/heads/feature/one"]);
    owner.git(&clone, &["push", "origin", "refs/tags/v1"]);
    write_file(&clone.join("a.txt"), "two\n");
    owner.git(&clone, &["add", "-A"]);
    owner.git(&clone, &["commit", "-m", "second"]);
    let sha2 = owner.git(&clone, &["rev-parse", "HEAD"]);
    owner.git(&clone, &["push", "origin", "main"]);
    // A branch and a tag sharing a short name but pointing at different commits.
    owner.git(&clone, &["branch", "shared", &sha1]);
    owner.git(&clone, &["tag", "shared", &sha2]);
    owner.git(&clone, &["push", "origin", "refs/heads/shared"]);
    owner.git(&clone, &["push", "origin", "refs/tags/shared"]);
    assert_eq!(
        owner.remote_ref(&source, "refs/heads/main").as_deref(),
        Some(sha2.as_str())
    );
    assert_eq!(
        owner.remote_ref(&source, "refs/tags/shared").as_deref(),
        Some(sha2.as_str())
    );

    // ── Branch/tag creation: short names, full refs, commits, ambiguity ────
    let created = owner.json(&[
        "--json",
        "-R",
        &source,
        "branch",
        "create",
        "feature/api",
        "--from",
        "refs/tags/v1",
    ]);
    assert_eq!(created["sha"], sha1);
    assert_eq!(
        owner
            .remote_ref(&source, "refs/heads/feature/api")
            .as_deref(),
        Some(sha1.as_str())
    );
    let created = owner.json(&[
        "--json",
        "-R",
        &source,
        "branch",
        "create",
        "feature/short",
        "--from",
        "main",
    ]);
    assert_eq!(created["sha"], sha2);
    let ambiguous = owner.fail(
        &[
            "--json", "-R", &source, "branch", "create", "amb", "--from", "shared",
        ],
        1,
    );
    assert!(
        ambiguous.contains("ambiguous") || ambiguous.contains("ref"),
        "{ambiguous}"
    );
    assert!(owner.remote_ref(&source, "refs/heads/amb").is_none());
    let tag = owner.json(&[
        "--json",
        "-R",
        &source,
        "tag",
        "create",
        "v2",
        "--from",
        "refs/heads/feature/api",
    ]);
    assert_eq!(tag["sha"], sha1);
    let from_commit = owner.json(&[
        "--json", "-R", &source, "tag", "create", "v3", "--from", &sha2,
    ]);
    assert_eq!(from_commit["sha"], sha2);
    assert_eq!(
        owner.remote_ref(&source, "refs/tags/v3").as_deref(),
        Some(sha2.as_str())
    );

    // ── Branch rename: preview, expected SHA, protection, dry run ──────────
    let preview = owner.json(&[
        "--json",
        "-R",
        &source,
        "branch",
        "rename",
        "feature/api",
        "feature/api2",
        "--dry-run",
    ]);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["sha"], sha1);
    assert_eq!(
        owner
            .remote_ref(&source, "refs/heads/feature/api")
            .as_deref(),
        Some(sha1.as_str())
    );
    owner.fail(
        &[
            "-R",
            &source,
            "branch",
            "rename",
            "feature/api",
            "feature/api2",
        ],
        2,
    );
    let renamed = owner.json(&[
        "--json",
        "-R",
        &source,
        "branch",
        "rename",
        "feature/api",
        "feature/api2",
        "--yes",
    ]);
    assert_eq!(renamed["dry_run"], false);
    assert_eq!(renamed["sha"], sha1);
    assert!(owner
        .remote_ref(&source, "refs/heads/feature/api")
        .is_none());
    assert_eq!(
        owner
            .remote_ref(&source, "refs/heads/feature/api2")
            .as_deref(),
        Some(sha1.as_str())
    );
    owner.fail(
        &[
            "-R",
            &source,
            "branch",
            "rename",
            "feature/api2",
            "feature/api3",
            "--expected-sha",
            &sha2,
            "--yes",
        ],
        1,
    );
    assert_eq!(
        owner
            .remote_ref(&source, "refs/heads/feature/api2")
            .as_deref(),
        Some(sha1.as_str())
    );
    assert!(owner
        .remote_ref(&source, "refs/heads/feature/api3")
        .is_none());
    owner.fail(
        &["-R", &source, "branch", "rename", "main", "next", "--yes"],
        1,
    );
    assert_eq!(
        owner.remote_ref(&source, "refs/heads/main").as_deref(),
        Some(sha2.as_str())
    );
    assert!(owner.remote_ref(&source, "refs/heads/next").is_none());

    // Tag delete preview / stale SHA / actual delete.
    let preview = owner.json(&["--json", "-R", &source, "tag", "delete", "v2", "--dry-run"]);
    assert_eq!(preview["sha"], sha1);
    owner.fail(
        &[
            "-R",
            &source,
            "tag",
            "delete",
            "v2",
            "--expected-sha",
            &sha2,
            "--yes",
        ],
        1,
    );
    assert_eq!(
        owner.remote_ref(&source, "refs/tags/v2").as_deref(),
        Some(sha1.as_str())
    );
    owner.ok(&["-R", &source, "tag", "delete", "v2", "--yes"]);
    assert!(owner.remote_ref(&source, "refs/tags/v2").is_none());

    // ── Permissions, revocation and archived repositories ──────────────────
    member.fail(
        &[
            "-R",
            &source,
            "branch",
            "create",
            "member-try",
            "--from",
            "main",
        ],
        4,
    );
    assert!(owner.remote_ref(&source, "refs/heads/member-try").is_none());
    owner.ok(&[
        "-R",
        &source,
        "repo",
        "collaborators",
        "add",
        &member.username,
        "--permission",
        "write",
    ]);
    let member_branch = member.json(&[
        "--json",
        "-R",
        &source,
        "branch",
        "create",
        "member-branch",
        "--from",
        "main",
    ]);
    assert_eq!(member_branch["sha"], sha2);
    assert_eq!(
        owner
            .remote_ref(&source, "refs/heads/member-branch")
            .as_deref(),
        Some(sha2.as_str())
    );
    owner.ok(&[
        "-R",
        &source,
        "repo",
        "collaborators",
        "remove",
        &member.username,
        "--yes",
    ]);
    member.fail(
        &["-R", &source, "branch", "delete", "member-branch", "--yes"],
        4,
    );
    assert_eq!(
        owner
            .remote_ref(&source, "refs/heads/member-branch")
            .as_deref(),
        Some(sha2.as_str())
    );
    owner.ok(&["-R", &source, "repo", "archive", "--yes"]);
    member.fail(
        &[
            "-R",
            &source,
            "branch",
            "create",
            "archived-try",
            "--from",
            "main",
        ],
        4,
    );
    assert!(owner
        .remote_ref(&source, "refs/heads/archived-try")
        .is_none());
    owner.ok(&["-R", &source, "repo", "unarchive", "--yes"]);

    // ── Commit diff and signature ───────────────────────────────────────────
    let diff = owner.json(&["--json", "-R", &source, "commit", "diff", &sha2]);
    assert_eq!(diff["commit_sha"], sha2);
    assert_eq!(diff["stats"]["files_changed"], 1);
    assert_eq!(diff["files_changed"][0]["path"], "a.txt");
    let signature = owner.json(&["--json", "-R", &source, "commit", "signature", &sha2]);
    assert_eq!(signature["verified"], false);
    assert_eq!(signature["status"], "no_signature");
    owner.fail(&["-R", &source, "commit", "signature", "not-hex"], 2);

    // ── Stars and watches ───────────────────────────────────────────────────
    let starred = member.json(&["--json", "-R", &source, "repo", "star"]);
    assert_eq!(starred["starred"], true);
    let again = member.json(&["--json", "-R", &source, "repo", "star"]);
    assert_eq!(again["starred"], true);
    let people = owner.json(&["--json", "-R", &source, "repo", "stargazers"]);
    assert!(people
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["username"] == member.username.as_str()));
    let unstarred = member.json(&["--json", "-R", &source, "repo", "unstar"]);
    assert_eq!(unstarred["starred"], false);
    let people = owner.json(&["--json", "-R", &source, "repo", "stargazers"]);
    assert!(people
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["username"] != member.username.as_str()));

    member.json(&["--json", "-R", &source, "repo", "watch"]);
    let watching = owner.json(&["--json", "-R", &source, "repo", "watchers"]);
    assert!(watching
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["username"] == member.username.as_str()));
    member.json(&[
        "--json", "-R", &source, "repo", "watch", "--state", "ignoring",
    ]);
    let watching = owner.json(&["--json", "-R", &source, "repo", "watchers"]);
    assert!(watching
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["username"] != member.username.as_str()));
    let stopped = member.json(&["--json", "-R", &source, "repo", "unwatch"]);
    assert_eq!(stopped["watch_state"], "not_watching");

    // ── Topics and server-side topic filtering ──────────────────────────────
    let edited = owner.json(&[
        "--json",
        "-R",
        &source,
        "repo",
        "edit",
        "--add-topic",
        "Rust",
        "--add-topic",
        "ops",
    ]);
    assert_eq!(edited["topics"], json!(["rust", "ops"]));
    owner.ok(&["repo", "create", "other", "--init"]);
    let filtered = owner.json(&[
        "--json",
        "repo",
        "list",
        &owner.username,
        "--topic",
        "rust",
        "--limit",
        "1",
    ]);
    let names: Vec<_> = filtered
        .as_array()
        .unwrap()
        .iter()
        .map(|repo| repo["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, vec![source_name.to_string()]);
    owner.fail(
        &["-R", &source, "repo", "edit", "--add-topic", "bad topic"],
        2,
    );

    // ── fork --org: membership, collision, personal fallback ───────────────
    outsider.fail(&["-R", &source, "repo", "fork", "--org", &org, "--json"], 4);
    let forked = member.json(&["--json", "-R", &source, "repo", "fork", "--org", &org]);
    assert!(forked["org_id"].as_i64().is_some());
    assert_eq!(forked["name"], source_name);
    let org_source = format!("{org}/{source_name}");
    let viewed = member.json(&["--json", "-R", &org_source, "repo", "view"]);
    assert_eq!(viewed["name"], source_name);
    member.fail(&["-R", &source, "repo", "fork", "--org", &org, "--json"], 1);
    let personal = outsider.json(&["--json", "-R", &source, "repo", "fork"]);
    assert!(personal["org_id"].is_null());
    let personal_repo = format!("{}/{}", outsider.username, source_name);
    assert_eq!(
        outsider.json(&["--json", "-R", &personal_repo, "repo", "view"])["name"],
        source_name
    );

    // ── Autolinks: preview, confirm, validation, CRUD ───────────────────────
    let preview = owner.json(&[
        "--json",
        "-R",
        &source,
        "repo",
        "autolink",
        "add",
        "TN",
        "https://tracker.example/{number}",
        "--dry-run",
    ]);
    assert_eq!(preview["dry_run"], true);
    let rule = owner.json(&[
        "--json",
        "-R",
        &source,
        "repo",
        "autolink",
        "add",
        "TN",
        "https://tracker.example/{number}",
        "--yes",
    ]);
    let rule_id = rule["id"].as_i64().unwrap();
    assert_eq!(rule["key_prefix"], "TN");
    owner.fail(
        &[
            "-R",
            &source,
            "repo",
            "autolink",
            "add",
            "tn",
            "https://other.example/{number}",
            "--yes",
        ],
        1,
    );
    owner.fail(
        &[
            "-R",
            &source,
            "repo",
            "autolink",
            "add",
            "BAD",
            "https://tracker.example/no-placeholder",
            "--yes",
        ],
        2,
    );
    let edit_preview = owner.json(&[
        "--json",
        "-R",
        &source,
        "repo",
        "autolink",
        "edit",
        &rule_id.to_string(),
        "--key-prefix",
        "TICKET",
        "--dry-run",
    ]);
    assert_eq!(edit_preview["would_update"]["key_prefix"], "TICKET");
    let edited_rule = owner.json(&[
        "--json",
        "-R",
        &source,
        "repo",
        "autolink",
        "edit",
        &rule_id.to_string(),
        "--key-prefix",
        "TICKET",
        "--yes",
    ]);
    assert_eq!(edited_rule["key_prefix"], "TICKET");
    owner.ok(&[
        "-R",
        &source,
        "repo",
        "autolink",
        "delete",
        &rule_id.to_string(),
        "--yes",
    ]);
    assert!(owner
        .json(&["--json", "-R", &source, "repo", "autolink", "list"])
        .as_array()
        .unwrap()
        .is_empty());

    // ── Rename/transfer with P0 release assets and old-path reuse ──────────
    owner.ok(&["repo", "create", "moving", "--init"]);
    let moving = format!("{}/moving", owner.username);
    let moving_work = TempDir::new().unwrap();
    let moving_clone = clone_repo(&owner, &moving, moving_work.path());
    write_file(&moving_clone.join("release.txt"), "release payload\n");
    owner.git(&moving_clone, &["add", "-A"]);
    owner.git(&moving_clone, &["commit", "-m", "release content"]);
    owner.git(&moving_clone, &["tag", "release/v1"]);
    owner.git(&moving_clone, &["push", "origin", "main"]);
    owner.git(&moving_clone, &["push", "origin", "refs/tags/release/v1"]);
    let asset = TempDir::new().unwrap();
    let asset_file = asset.path().join("asset.txt");
    write_file(&asset_file, "moving asset\n");
    let release = owner.json(&[
        "--json",
        "-R",
        &moving,
        "release",
        "create",
        "release/v1",
        "-t",
        "Moving release",
        "--verify-tag",
        asset_file.to_str().unwrap(),
    ]);
    assert_eq!(release["assets"].as_array().unwrap().len(), 1);
    let issue = owner.json(&[
        "--json",
        "-R",
        &moving,
        "issue",
        "create",
        "-t",
        "Moving issue",
        "-b",
        "issue body",
    ]);
    assert_eq!(issue["number"], 1);
    owner.ok(&[
        "-R",
        &moving,
        "wiki",
        "create",
        "Home",
        "--body",
        "wiki body",
    ]);

    let renamed = owner.json(&["--json", "-R", &moving, "repo", "rename", "moved", "--yes"]);
    assert_eq!(renamed["name"], "moved");
    let moved = format!("{}/moved", owner.username);
    let dl = TempDir::new().unwrap();
    owner.ok(&[
        "-R",
        &moved,
        "release",
        "download",
        "release/v1",
        "--output",
        dl.path().join("after-rename.txt").to_str().unwrap(),
    ]);
    assert_eq!(
        std::fs::read(dl.path().join("after-rename.txt")).unwrap(),
        b"moving asset\n"
    );
    assert_eq!(
        owner.json(&["--json", "-R", &moved, "issue", "view", "1"])["title"],
        "Moving issue"
    );
    assert!(owner
        .ok(&["-R", &moved, "wiki", "view", "Home"])
        .contains("wiki body"));
    owner.fail(
        &[
            "-R",
            &moving,
            "release",
            "download",
            "release/v1",
            "--output",
            dl.path().join("old-path.txt").to_str().unwrap(),
        ],
        8,
    );
    // Recreating the old path creates a different repository without the release.
    let recreated = owner.json(&["--json", "repo", "create", "moving", "--init"]);
    let moved_info = owner.json(&["--json", "-R", &moved, "repo", "view"]);
    assert_ne!(recreated["id"], moved_info["id"]);
    owner.fail(
        &["-R", &moving, "release", "view", "release/v1", "--json"],
        8,
    );

    // Transfer to the organization: asset stays readable by ID at the new path.
    let transferred = owner.json(&["--json", "-R", &moved, "repo", "transfer", &org, "--yes"]);
    assert!(transferred["org_id"].as_i64().is_some());
    let org_moved = format!("{org}/moved");
    owner.ok(&[
        "-R",
        &org_moved,
        "release",
        "download",
        "release/v1",
        "--output",
        dl.path().join("after-transfer.txt").to_str().unwrap(),
    ]);
    assert_eq!(
        std::fs::read(dl.path().join("after-transfer.txt")).unwrap(),
        b"moving asset\n"
    );
    assert_eq!(
        owner.json(&["--json", "-R", &org_moved, "issue", "view", "1"])["title"],
        "Moving issue"
    );
    assert!(owner
        .ok(&["-R", &org_moved, "wiki", "view", "Home"])
        .contains("wiki body"));
    owner.fail(
        &[
            "-R",
            &moved,
            "release",
            "download",
            "release/v1",
            "--output",
            dl.path().join("old-owner.txt").to_str().unwrap(),
        ],
        8,
    );
    owner.ok(&["repo", "create", "moved", "--init"]);
    owner.fail(
        &["-R", &moved, "release", "view", "release/v1", "--json"],
        8,
    );
    // A failed transfer to an unrelated organization leaves the repository intact.
    owner.fail(&["-R", &org_moved, "repo", "transfer", &org2, "--yes"], 4);
    owner.ok(&[
        "-R",
        &org_moved,
        "release",
        "download",
        "release/v1",
        "--output",
        dl.path()
            .join("after-failed-transfer.txt")
            .to_str()
            .unwrap(),
    ]);
    assert_eq!(
        std::fs::read(dl.path().join("after-failed-transfer.txt")).unwrap(),
        b"moving asset\n"
    );

    // ── Pull mirror against the same isolated instance with test credentials ─
    owner.ok(&["repo", "create", "upstream", "--init"]);
    let upstream = format!("{}/upstream", owner.username);
    let up_work = TempDir::new().unwrap();
    let up_clone = clone_repo(&owner, &upstream, up_work.path());
    write_file(&up_clone.join("mirror.txt"), "mirrored\n");
    owner.git(&up_clone, &["add", "-A"]);
    owner.git(&up_clone, &["commit", "-m", "mirror source"]);
    owner.git(&up_clone, &["push", "origin", "main"]);
    let up_sha = owner.remote_ref(&upstream, "refs/heads/main").unwrap();
    owner.ok(&["repo", "create", "pulled"]);
    let pulled = format!("{}/pulled", owner.username);
    let base_internal = internal_url();
    // Credentials embedded in the URL are rejected without echoing the secret.
    let rejected = owner.fail(
        &[
            "-R",
            &pulled,
            "repo",
            "mirror",
            "set",
            "--url",
            "http://user:secret@127.0.0.1:9/up.git",
        ],
        2,
    );
    assert!(!rejected.contains("secret"));
    let mirror = owner.json_stdin(
        &[
            "--json",
            "-R",
            &pulled,
            "repo",
            "mirror",
            "set",
            "--url",
            &format!("{base_internal}/git/{upstream}.git"),
            "--username",
            &owner.username,
            "--password-stdin",
            "--interval",
            "3600",
        ],
        &format!("{}\n", owner.pat),
    );
    assert_eq!(mirror["has_password"], true);
    assert!(mirror.get("password_encrypted").is_none());
    let mirror_text = mirror.to_string();
    assert!(!mirror_text.contains(&owner.pat));
    let status = owner.json(&["--json", "-R", &pulled, "repo", "mirror", "status"]);
    assert_eq!(status["has_password"], true);
    owner.json(&["--json", "-R", &pulled, "repo", "mirror", "sync"]);
    assert_eq!(
        owner.remote_ref(&pulled, "refs/heads/main").as_deref(),
        Some(up_sha.as_str())
    );
    assert_eq!(
        owner.ok(&[
            "-R",
            &pulled,
            "repo",
            "read-file",
            "mirror.txt",
            "--ref",
            "main"
        ]),
        "mirrored\n"
    );
    owner.ok(&["-R", &pulled, "repo", "mirror", "delete", "--yes"]);

    // A failing sync leaves the existing repository untouched.
    owner.ok(&["repo", "create", "sync-safe", "--init"]);
    let safe = format!("{}/sync-safe", owner.username);
    let safe_work = TempDir::new().unwrap();
    let safe_clone = clone_repo(&owner, &safe, safe_work.path());
    write_file(&safe_clone.join("keep.txt"), "keep me\n");
    owner.git(&safe_clone, &["add", "-A"]);
    owner.git(&safe_clone, &["commit", "-m", "keep"]);
    owner.git(&safe_clone, &["push", "origin", "main"]);
    owner.ok(&[
        "-R",
        &safe,
        "repo",
        "mirror",
        "set",
        "--url",
        &format!(
            "{base_internal}/git/{}/{}.git",
            owner.username, "missing-upstream"
        ),
    ]);
    owner.fail(&["-R", &safe, "repo", "mirror", "sync"], 1);
    assert_eq!(
        owner.ok(&[
            "-R",
            &safe,
            "repo",
            "read-file",
            "keep.txt",
            "--ref",
            "main"
        ]),
        "keep me\n"
    );
    owner.ok(&["-R", &safe, "repo", "mirror", "delete", "--yes"]);

    // ── Push mirror using a host credential for this isolated instance ──────
    let _credential: Value = serde_json::from_slice(
        &owner
            .client()
            .raw(
                Method::POST,
                "user/remote-credentials",
                Some(&json!({
                    "host": base_internal,
                    "username": owner.username,
                    "token": owner.pat,
                    "auth_scheme": "basic",
                    "label": "e2e local instance"
                })),
            )
            .await
            .expect("create remote credential"),
    )
    .unwrap();
    owner.ok(&["repo", "create", "push-src", "--init"]);
    let push_src = format!("{}/push-src", owner.username);
    let push_work = TempDir::new().unwrap();
    let push_clone = clone_repo(&owner, &push_src, push_work.path());
    write_file(&push_clone.join("push.txt"), "pushed\n");
    owner.git(&push_clone, &["add", "-A"]);
    owner.git(&push_clone, &["commit", "-m", "push mirror"]);
    owner.git(&push_clone, &["push", "origin", "main"]);
    let push_sha = owner.remote_ref(&push_src, "refs/heads/main").unwrap();
    owner.ok(&["repo", "create", "push-dst"]);
    let push_dst = format!("{}/push-dst", owner.username);
    let configured = owner.json(&[
        "--json",
        "-R",
        &push_src,
        "repo",
        "push-mirror",
        "set",
        "--url",
        &format!("{base_internal}/git/{push_dst}.git"),
        "--trigger-mode",
        "manual",
        "--push-tags",
    ]);
    assert_eq!(configured["trigger_mode"], "manual");
    let pushed = owner.json(&["--json", "-R", &push_src, "repo", "push-mirror", "sync"]);
    assert_eq!(pushed["status"], "pushed");
    assert_eq!(
        owner.remote_ref(&push_dst, "refs/heads/main").as_deref(),
        Some(push_sha.as_str())
    );
    owner.ok(&["-R", &push_src, "repo", "push-mirror", "delete", "--yes"]);

    // Leave each account's repositories disposable; the container is discarded.
}
