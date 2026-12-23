//! P2 group B real E2E: repository deploy keys and branch/tag protection
//! rules/preflight against an isolated IronForge instance.
//!
//! Run: `bash scripts/e2e-docker.sh --repo-policy` (or set `IFG_E2E_URL` to a
//! disposable instance and run `cargo test -p ifg-e2e --test p2_repo_policy
//! --locked -- --ignored --nocapture`).
//!
//! Real Git transfers are performed over HTTP with PATs and, when
//! `IFG_E2E_SSH_PORT` is provided by the runner, over SSH with temporary
//! deploy keys. The preflight verdicts are compared with the actual push and
//! PR results; when the SSH port is absent the SSH assertions are skipped and
//! the test does not claim SSH transfer coverage.

use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Output};
use std::time::Duration;

use assert_cmd::Command as IfgCommand;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

fn e2e_url() -> String {
    std::env::var("IFG_E2E_URL").unwrap_or_else(|_| "http://localhost:8080".into())
}

fn run_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "p2b-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn anonymous() -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p2b-e2e")
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

fn pat_client(pat: &str) -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p2b-e2e")
        .token(Secret::new(pat))
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

struct Account {
    username: String,
    pat: String,
    id: i64,
}

async fn register(prefix: &str) -> Account {
    let id = run_id();
    let username = format!("{id}-{prefix}");
    let password = "Zq7!Pass-e2e-p2b";
    let client = anonymous();
    let raw = client
        .raw(
            Method::POST,
            "users/register",
            Some(&json!({
                "username": username,
                "email": format!("{username}@ifg.invalid"),
                "password": password,
            })),
        )
        .await
        .expect("register");
    let jwt = serde_json::from_slice::<Value>(&raw).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let raw = pat_client(&jwt)
        .raw(
            Method::POST,
            "users/tokens",
            Some(&json!({"name": format!("{id}-pat"), "scopes": "repo,user"})),
        )
        .await
        .expect("PAT");
    let pat = serde_json::from_slice::<Value>(&raw).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let raw = pat_client(&pat)
        .raw(Method::GET, "users/me", None)
        .await
        .expect("users/me");
    let me = serde_json::from_slice::<Value>(&raw).unwrap();
    Account {
        username,
        pat,
        id: me["id"].as_i64().unwrap(),
    }
}

struct Harness {
    home: TempDir,
}

impl Harness {
    fn new() -> Self {
        Self {
            home: TempDir::new().unwrap(),
        }
    }

    fn ifg(&self, pat: Option<&str>, args: &[&str]) -> IfgCommand {
        let mut command = IfgCommand::cargo_bin("ifg").unwrap();
        command
            .env("XDG_CONFIG_HOME", self.home.path())
            .env("IRONFORGE_URL", e2e_url())
            .env_remove("IFG_NO_INPUT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY");
        match pat {
            Some(token) => {
                command.env("IRONFORGE_PAT", token);
            }
            None => {
                command.env_remove("IRONFORGE_PAT");
            }
        }
        command.args(args);
        command
    }

    fn ok(&self, pat: Option<&str>, args: &[&str]) -> String {
        let output = self.ifg(pat, args).assert().success();
        String::from_utf8(output.get_output().stdout.clone()).unwrap()
    }

    fn json(&self, pat: Option<&str>, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(pat, args)).expect("JSON stdout")
    }
}

fn git_env(command: &mut StdCommand) {
    command.envs([
        ("GIT_AUTHOR_NAME", "ifg-e2e"),
        ("GIT_AUTHOR_EMAIL", "ifg-e2e@ifg.invalid"),
        ("GIT_COMMITTER_NAME", "ifg-e2e"),
        ("GIT_COMMITTER_EMAIL", "ifg-e2e@ifg.invalid"),
        ("GIT_TERMINAL_PROMPT", "0"),
    ]);
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = git_try(dir, args);
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn git_try(dir: &Path, args: &[&str]) -> Output {
    let mut command = StdCommand::new("git");
    command.args(args).current_dir(dir);
    git_env(&mut command);
    command.output().expect("git is installed")
}

fn git_ssh(dir: &Path, key: &Path, args: &[&str]) -> Output {
    let mut command = StdCommand::new("git");
    command.args(args).current_dir(dir).env(
        "GIT_SSH_COMMAND",
        format!(
            "ssh -i {} -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR",
            key.display()
        ),
    );
    git_env(&mut command);
    command.output().expect("git is installed")
}

fn http_url(owner: &str, repo: &str) -> String {
    format!("{}/git/{}/{}.git", e2e_url(), owner, repo)
}

/// Git over HTTP with the token in a per-command header, never in the URL,
/// arguments or logs.
fn git_http(dir: &Path, pat: &str, args: &[&str]) -> Output {
    let mut command = StdCommand::new("git");
    command
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "http.extraHeader")
        .env("GIT_CONFIG_VALUE_0", format!("Authorization: Bearer {pat}"));
    git_env(&mut command);
    command.output().expect("git is installed")
}

fn git_http_ok(dir: &Path, pat: &str, args: &[&str]) -> String {
    let output = git_http(dir, pat, args);
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn push_commit(clone: &Path, pat: &str, branch: &str, file: &str) -> Output {
    git_http_ok(clone, pat, &["checkout", "-q", "-B", branch, "origin/main"]);
    std::fs::write(clone.join(file), format!("content {branch} {file}")).unwrap();
    git_http_ok(clone, pat, &["add", file]);
    git_http_ok(
        clone,
        pat,
        &["commit", "-q", "-m", &format!("commit on {branch}")],
    );
    let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
    git_http(clone, pat, &["push", "-q", "origin", &refspec])
}

fn push_tag(clone: &Path, pat: &str, tag: &str) -> Output {
    git_http_ok(clone, pat, &["tag", "-f", tag]);
    let refspec = format!("refs/tags/{tag}:refs/tags/{tag}");
    git_http(clone, pat, &["push", "-q", "origin", &refspec])
}

async fn add_collaborator(
    owner_pat: &str,
    owner: &str,
    repo: &str,
    username: &str,
    permission: &str,
) {
    let raw = pat_client(owner_pat)
        .raw(
            Method::POST,
            &format!("repos/{owner}/{repo}/collaborators"),
            Some(&json!({"username": username, "permission": permission})),
        )
        .await
        .expect("add collaborator");
    let value: Value = serde_json::from_slice(&raw).unwrap();
    assert!(value["user_id"].is_number(), "{value}");
}

async fn create_repo(h: &Harness, owner: &Account, name: &str, private: bool) {
    let mut args = vec!["repo", "create", name, "--init"];
    if private {
        args.push("--private");
    }
    h.ok(Some(&owner.pat), &args);
}

async fn cleanup(h: &Harness, owner: &Account, names: &[String]) {
    for name in names {
        let full = format!("{}/{}", owner.username, name);
        let _ = h
            .ifg(
                Some(&owner.pat),
                &["--no-input", "repo", "delete", &full, "--yes"],
            )
            .assert();
    }
}

async fn create_token(pat: &str, body: Value) -> String {
    let raw = pat_client(pat)
        .raw(Method::POST, "users/tokens", Some(&body))
        .await
        .expect("create token");
    serde_json::from_slice::<Value>(&raw).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string()
}

fn keypair(dir: &Path, name: &str) -> (PathBuf, String) {
    let private = dir.join(name);
    let status = StdCommand::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&private)
        .args(["-C", "ifg-p2b-e2e"])
        .status()
        .expect("ssh-keygen is installed");
    assert!(status.success(), "ssh-keygen failed");
    let public = std::fs::read_to_string(private.with_extension("pub")).unwrap();
    (private, public.trim().to_string())
}

fn blob_of(public: &str) -> &str {
    public.split_whitespace().nth(1).expect("key blob")
}

#[tokio::test]
#[ignore = "needs a live IronForge with deploy keys and SSH (scripts/e2e-docker.sh --repo-policy)"]
async fn deploy_key_lifecycle_permissions_and_real_ssh_transfer() {
    let h = Harness::new();
    let owner = register("own").await;
    let writer = register("wr").await;
    let reader = register("rd").await;
    let stranger = register("st").await;
    let id = run_id();
    let repo_name = format!("{id}-keys");
    let other_name = format!("{id}-other");
    create_repo(&h, &owner, &repo_name, true).await;
    create_repo(&h, &owner, &other_name, true).await;
    let repo = format!("{}/{}", owner.username, repo_name);
    let other_repo = format!("{}/{}", owner.username, other_name);
    add_collaborator(
        &owner.pat,
        &owner.username,
        &repo_name,
        &writer.username,
        "write",
    )
    .await;
    add_collaborator(
        &owner.pat,
        &owner.username,
        &repo_name,
        &reader.username,
        "read",
    )
    .await;

    // Deploy keys are admin-only and separate from account SSH keys.
    for account in [&writer, &reader, &stranger] {
        h.ifg(
            Some(&account.pat),
            &["-R", &repo, "repo", "deploy-key", "list"],
        )
        .assert()
        .code(4);
    }

    let (read_private, read_public) = keypair(h.home.path(), "deploy-read");
    let (write_private, write_public) = keypair(h.home.path(), "deploy-write");
    let (other_private, other_public) = keypair(h.home.path(), "deploy-other");
    let (user_private, user_public) = keypair(h.home.path(), "account-key");

    // Local input validation: private key, empty and multiple/mixed inputs are
    // refused before any request and never echoed.
    let private_file = h.home.path().join("id_ed25519");
    std::fs::copy(&read_private, &private_file).unwrap();
    let private_text = std::fs::read_to_string(&private_file).unwrap();
    let private_body = private_text.lines().nth(1).unwrap_or("");
    let rejected = h
        .ifg(
            Some(&owner.pat),
            &[
                "-R",
                &repo,
                "repo",
                "deploy-key",
                "add",
                private_file.to_str().unwrap(),
                "--title",
                "bad",
            ],
        )
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&rejected.get_output().stderr).into_owned();
    assert!(stderr.contains("private key material"), "{stderr}");
    assert!(
        !stderr.contains(private_body),
        "private material echoed: {stderr}"
    );
    let empty_file = h.home.path().join("empty.pub");
    std::fs::write(&empty_file, " \n").unwrap();
    h.ifg(
        Some(&owner.pat),
        &[
            "-R",
            &repo,
            "repo",
            "deploy-key",
            "add",
            empty_file.to_str().unwrap(),
            "--title",
            "bad",
        ],
    )
    .assert()
    .code(2);
    let mixed_file = h.home.path().join("mixed.pub");
    std::fs::write(&mixed_file, format!("{read_public}\n{write_public}\n")).unwrap();
    let mixed = h
        .ifg(
            Some(&owner.pat),
            &[
                "-R",
                &repo,
                "repo",
                "deploy-key",
                "add",
                mixed_file.to_str().unwrap(),
                "--title",
                "bad",
            ],
        )
        .assert()
        .code(2);
    let mixed_stderr = String::from_utf8_lossy(&mixed.get_output().stderr).into_owned();
    assert!(
        !mixed_stderr.contains(blob_of(&read_public)),
        "{mixed_stderr}"
    );
    assert!(
        !mixed_stderr.contains(blob_of(&write_public)),
        "{mixed_stderr}"
    );

    // Add read-only (file, default) and read-write (stdin, explicit flag).
    let read_pub_file = h.home.path().join("read.pub");
    std::fs::write(&read_pub_file, format!("{read_public}\n")).unwrap();
    let read_key = h.json(
        Some(&owner.pat),
        &[
            "--json",
            "-R",
            &repo,
            "repo",
            "deploy-key",
            "add",
            read_pub_file.to_str().unwrap(),
            "--title",
            "reader",
        ],
    );
    assert_eq!(read_key["read_only"], true);
    assert!(read_key["fingerprint"]
        .as_str()
        .unwrap()
        .starts_with("SHA256:"));
    assert_eq!(read_key["public_key"], read_public);
    let read_id = read_key["id"].as_i64().unwrap().to_string();

    let write_key = h
        .ifg(
            Some(&owner.pat),
            &[
                "--json",
                "-R",
                &repo,
                "repo",
                "deploy-key",
                "add",
                "-",
                "--title",
                "writer",
                "--allow-write",
            ],
        )
        .write_stdin(format!("{write_public}\n"))
        .assert()
        .success();
    let write_key: Value = serde_json::from_slice(&write_key.get_output().stdout).unwrap();
    assert_eq!(write_key["read_only"], false);
    let write_id = write_key["id"].as_i64().unwrap().to_string();

    // List/view emphasize fingerprint, permission and last use.
    let listed = h.ok(
        Some(&owner.pat),
        &["-R", &repo, "repo", "deploy-key", "list"],
    );
    assert!(listed.contains("FINGERPRINT"), "{listed}");
    assert!(
        listed.contains(read_key["fingerprint"].as_str().unwrap()),
        "{listed}"
    );
    assert!(listed.contains("read-only"), "{listed}");
    assert!(listed.contains("read-write"), "{listed}");
    let viewed = h.json(
        Some(&owner.pat),
        &[
            "--json",
            "-R",
            &repo,
            "repo",
            "deploy-key",
            "view",
            &read_id,
        ],
    );
    assert_eq!(viewed["fingerprint"], read_key["fingerprint"]);

    // Duplicate public key: rejected globally, without echoing material.
    let duplicate = h
        .ifg(
            Some(&owner.pat),
            &[
                "--json",
                "-R",
                &repo,
                "repo",
                "deploy-key",
                "add",
                "-",
                "--title",
                "duplicate",
            ],
        )
        .write_stdin(format!("{read_public}\n"))
        .assert()
        .code(1);
    let duplicate_stderr = String::from_utf8_lossy(&duplicate.get_output().stderr).into_owned();
    assert!(
        duplicate_stderr.contains("already registered"),
        "{duplicate_stderr}"
    );
    assert!(
        !duplicate_stderr.contains(blob_of(&read_public)),
        "{duplicate_stderr}"
    );

    // The same key cannot be both an account SSH key and a deploy key.
    let user_pub_file = h.home.path().join("user.pub");
    std::fs::write(&user_pub_file, format!("{user_public}\n")).unwrap();
    let user_pub = std::fs::read_to_string(&user_pub_file).unwrap();
    let raw = pat_client(&owner.pat)
        .raw(
            Method::POST,
            "users/ssh-keys",
            Some(&json!({"title": "account key", "key": user_pub.trim()})),
        )
        .await
        .expect("add account ssh key");
    assert_eq!(
        serde_json::from_slice::<Value>(&raw).unwrap()["title"],
        "account key"
    );
    let cross_kind = h
        .ifg(
            Some(&owner.pat),
            &[
                "-R",
                &repo,
                "repo",
                "deploy-key",
                "add",
                user_pub_file.to_str().unwrap(),
                "--title",
                "not-a-deploy-key",
            ],
        )
        .assert()
        .code(1);
    assert!(String::from_utf8_lossy(&cross_kind.get_output().stderr).contains("already registered"));

    // Cross-repository ID: a key in another repo is not found here.
    let other_pub_file = h.home.path().join("other.pub");
    std::fs::write(&other_pub_file, format!("{other_public}\n")).unwrap();
    let other_key = h.json(
        Some(&owner.pat),
        &[
            "--json",
            "-R",
            &other_repo,
            "repo",
            "deploy-key",
            "add",
            other_pub_file.to_str().unwrap(),
            "--title",
            "other",
        ],
    );
    let other_id = other_key["id"].as_i64().unwrap().to_string();
    h.ifg(
        Some(&owner.pat),
        &[
            "--no-input",
            "-R",
            &repo,
            "repo",
            "deploy-key",
            "delete",
            &other_id,
            "--yes",
        ],
    )
    .assert()
    .code(8);
    let other_list = h.json(
        Some(&owner.pat),
        &["--json", "-R", &other_repo, "repo", "deploy-key", "list"],
    );
    assert_eq!(other_list.as_array().unwrap().len(), 1);

    // Real SSH transfer with temporary deploy keys, when the runner exposes
    // the SSH port. A read-only key clones but cannot push; a read-write key
    // pushes; the server records last_used_at for both.
    if let Ok(port) = std::env::var("IFG_E2E_SSH_PORT") {
        let ssh_url = format!(
            "ssh://git@127.0.0.1:{port}/{}/{}.git",
            owner.username, repo_name
        );
        let read_clone_parent = h.home.path().join("ssh-read");
        std::fs::create_dir_all(&read_clone_parent).unwrap();
        let cloned = git_ssh(
            &read_clone_parent,
            &read_private,
            &["clone", "-q", &ssh_url, "clone"],
        );
        assert!(
            cloned.status.success(),
            "read-only deploy key clone failed: {}",
            String::from_utf8_lossy(&cloned.stderr)
        );
        let read_clone = read_clone_parent.join("clone");
        git(&read_clone, &["checkout", "-q", "-b", "ssh-read-denied"]);
        std::fs::write(read_clone.join("denied.txt"), "denied").unwrap();
        git(&read_clone, &["add", "denied.txt"]);
        git(&read_clone, &["commit", "-q", "-m", "read-only key push"]);
        let denied = git_ssh(
            &read_clone,
            &read_private,
            &["push", "-q", "origin", "ssh-read-denied"],
        );
        assert!(
            !denied.status.success(),
            "read-only deploy key must not push"
        );

        let write_clone_parent = h.home.path().join("ssh-write");
        std::fs::create_dir_all(&write_clone_parent).unwrap();
        let cloned = git_ssh(
            &write_clone_parent,
            &write_private,
            &["clone", "-q", &ssh_url, "clone"],
        );
        assert!(
            cloned.status.success(),
            "read-write deploy key clone failed: {}",
            String::from_utf8_lossy(&cloned.stderr)
        );
        let write_clone = write_clone_parent.join("clone");
        git(&write_clone, &["checkout", "-q", "-b", "ssh-write-ok"]);
        std::fs::write(write_clone.join("ok.txt"), "ok").unwrap();
        git(&write_clone, &["add", "ok.txt"]);
        git(&write_clone, &["commit", "-q", "-m", "read-write key push"]);
        let pushed = git_ssh(
            &write_clone,
            &write_private,
            &["push", "-q", "origin", "ssh-write-ok"],
        );
        assert!(
            pushed.status.success(),
            "read-write deploy key push failed: {}",
            String::from_utf8_lossy(&pushed.stderr)
        );
        let branches = h.json(Some(&owner.pat), &["--json", "-R", &repo, "branch", "list"]);
        assert!(
            branches
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == "ssh-write-ok"),
            "pushed branch missing: {branches}"
        );
        let read_after = h.json(
            Some(&owner.pat),
            &[
                "--json",
                "-R",
                &repo,
                "repo",
                "deploy-key",
                "view",
                &read_id,
            ],
        );
        assert!(read_after["last_used_at"].is_string(), "{read_after}");
        let write_after = h.json(
            Some(&owner.pat),
            &[
                "--json",
                "-R",
                &repo,
                "repo",
                "deploy-key",
                "view",
                &write_id,
            ],
        );
        assert!(write_after["last_used_at"].is_string(), "{write_after}");
    } else {
        eprintln!("IFG_E2E_SSH_PORT is not set; skipping real SSH deploy-key transfer assertions");
    }

    // Delete is repo-scoped, needs --yes under --no-input, and never touches
    // an unknown ID.
    let refused = h
        .ifg(
            Some(&owner.pat),
            &[
                "--no-input",
                "-R",
                &repo,
                "repo",
                "deploy-key",
                "delete",
                &read_id,
            ],
        )
        .assert()
        .code(2);
    assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains("--yes"));
    let still_there = h.json(
        Some(&owner.pat),
        &["--json", "-R", &repo, "repo", "deploy-key", "list"],
    );
    assert_eq!(still_there.as_array().unwrap().len(), 2);
    let deleted = h.json(
        Some(&owner.pat),
        &[
            "--json",
            "--no-input",
            "-R",
            &repo,
            "repo",
            "deploy-key",
            "delete",
            &read_id,
            "--yes",
        ],
    );
    assert_eq!(deleted["deleted"], true);
    let remaining = h.json(
        Some(&owner.pat),
        &["--json", "-R", &repo, "repo", "deploy-key", "list"],
    );
    assert_eq!(remaining.as_array().unwrap().len(), 1);

    // Archived repository: SSH deploy-key management stays admin-scoped and
    // readable, while a deploy-key push is refused by the server.
    let raw = pat_client(&owner.pat)
        .raw(Method::POST, &format!("repos/{repo}/archive"), None)
        .await
        .expect("archive");
    assert_eq!(
        serde_json::from_slice::<Value>(&raw).unwrap()["archived"],
        true
    );
    let archived_list = h.json(
        Some(&owner.pat),
        &["--json", "-R", &repo, "repo", "deploy-key", "list"],
    );
    assert_eq!(archived_list.as_array().unwrap().len(), 1);
    if let Ok(port) = std::env::var("IFG_E2E_SSH_PORT") {
        let ssh_url = format!(
            "ssh://git@127.0.0.1:{port}/{}/{}.git",
            owner.username, repo_name
        );
        let archived_clone_parent = h.home.path().join("ssh-archived");
        std::fs::create_dir_all(&archived_clone_parent).unwrap();
        let _ = git_ssh(
            &archived_clone_parent,
            &write_private,
            &["clone", "-q", &ssh_url, "clone"],
        );
        if archived_clone_parent.join("clone").exists() {
            let clone = archived_clone_parent.join("clone");
            git(&clone, &["checkout", "-q", "-b", "ssh-archived-push"]);
            std::fs::write(clone.join("archived.txt"), "archived").unwrap();
            git(&clone, &["add", "archived.txt"]);
            git(&clone, &["commit", "-q", "-m", "archived push"]);
            let output = git_ssh(
                &clone,
                &write_private,
                &["push", "-q", "origin", "ssh-archived-push"],
            );
            assert!(
                !output.status.success(),
                "archived repository must refuse deploy-key pushes"
            );
        }
    }
    let _ = (
        reader.id,
        stranger.id,
        write_private,
        other_private,
        user_private,
    );
    cleanup(&h, &owner, &[repo_name, other_name]).await;
}

async fn check(h: &Harness, pat: &str, repo: &str, args: &[&str]) -> Value {
    let mut full = vec!["--json", "-R", repo, "ruleset", "check"];
    full.extend_from_slice(args);
    h.json(Some(pat), &full)
}

async fn check_anon(h: &Harness, repo: &str, args: &[&str]) -> Value {
    let mut full = vec!["--json", "-R", repo, "ruleset", "check"];
    full.extend_from_slice(args);
    h.json(None, &full)
}

#[tokio::test]
#[ignore = "needs a live IronForge with protection preflight (scripts/e2e-docker.sh --repo-policy)"]
async fn protection_rules_preflight_matches_real_push_tag_pat_archive_and_pr() {
    let h = Harness::new();
    let owner = register("own").await;
    let writer = register("wr").await;
    let reader = register("rd").await;
    let stranger = register("st").await;
    let id = run_id();
    let repo_name = format!("{id}-policy");
    let pr_repo_name = format!("{id}-pr");
    let pub_repo_name = format!("{id}-pub");
    create_repo(&h, &owner, &repo_name, true).await;
    create_repo(&h, &owner, &pr_repo_name, true).await;
    create_repo(&h, &owner, &pub_repo_name, false).await;
    let repo = format!("{}/{}", owner.username, repo_name);
    let pr_repo = format!("{}/{}", owner.username, pr_repo_name);
    let pub_repo = format!("{}/{}", owner.username, pub_repo_name);
    add_collaborator(
        &owner.pat,
        &owner.username,
        &repo_name,
        &writer.username,
        "write",
    )
    .await;
    add_collaborator(
        &owner.pat,
        &owner.username,
        &repo_name,
        &reader.username,
        "read",
    )
    .await;

    let writer_id = writer.id.to_string();
    // Create protection rules through the CLI (admin-only).
    for args in [
        vec![
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "release/*",
            "--require-pr",
        ],
        vec![
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "release/1.0",
            "--allow-force-push",
        ],
        vec![
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "main",
            "--require-pr",
            "--require-approval",
            "--required-approvals",
            "1",
            "--allow-force-push",
        ],
        vec![
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "signed",
            "--require-pr",
            "--allow-force-push",
            "--require-signed-commits",
            "--allowed-push-user",
            writer_id.as_str(),
        ],
        vec![
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "shared",
            "--require-pr",
        ],
        vec!["ruleset", "create", "--kind", "tag", "--pattern", "v*"],
        vec![
            "ruleset",
            "create",
            "--kind",
            "tag",
            "--pattern",
            "v1.0",
            "--allowed-user",
            writer_id.as_str(),
        ],
        vec![
            "ruleset",
            "create",
            "--kind",
            "tag",
            "--pattern",
            "shared",
            "--allowed-user",
            writer_id.as_str(),
        ],
    ] {
        let mut full = vec!["-R", repo.as_str()];
        full.extend(args);
        h.ok(Some(&owner.pat), &full);
    }
    // Duplicate and invalid rules are rejected; non-admins cannot create.
    h.ifg(
        Some(&owner.pat),
        &[
            "-R",
            &repo,
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "main",
        ],
    )
    .assert()
    .code(1);
    h.ifg(
        Some(&owner.pat),
        &[
            "-R",
            &repo,
            "ruleset",
            "create",
            "--kind",
            "tag",
            "--pattern",
            "refs/tags/v*",
        ],
    )
    .assert()
    .code(2);
    h.ifg(
        Some(&writer.pat),
        &[
            "-R",
            &repo,
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "nope",
        ],
    )
    .assert()
    .code(4);

    // list/view are read-visible to read-only members; IDs are per kind.
    let listed = h.json(
        Some(&reader.pat),
        &["--json", "-R", &repo, "ruleset", "list"],
    );
    let items = listed.as_array().unwrap();
    assert!(items
        .iter()
        .any(|rule| rule["kind"] == "branch" && rule["branch_name"] == "main"));
    assert!(items
        .iter()
        .any(|rule| rule["kind"] == "tag" && rule["pattern"] == "v*"));
    assert!(items
        .iter()
        .all(|rule| rule["github_ruleset_equivalent"] == false));
    let tag_id = items
        .iter()
        .find(|rule| rule["kind"] == "tag" && rule["pattern"] == "shared")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let tag_id_str = tag_id.to_string();
    let viewed_tag = h.json(
        Some(&reader.pat),
        &[
            "--json",
            "-R",
            &repo,
            "ruleset",
            "view",
            &tag_id_str,
            "--kind",
            "tag",
        ],
    );
    assert_eq!(viewed_tag["kind"], "tag");
    assert_eq!(viewed_tag["pattern"], "shared");

    // Edit preserves unspecified fields and requires --yes under --no-input.
    let edit_rule = h.json(
        Some(&owner.pat),
        &[
            "--json",
            "-R",
            &repo,
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "editme",
            "--require-pr",
            "--require-approval",
            "--required-approvals",
            "3",
        ],
    );
    let edit_id = edit_rule["id"].as_i64().unwrap().to_string();
    h.ifg(
        Some(&owner.pat),
        &[
            "--no-input",
            "-R",
            &repo,
            "ruleset",
            "edit",
            &edit_id,
            "--kind",
            "branch",
            "--no-require-pr",
        ],
    )
    .assert()
    .code(2);
    let edited = h.json(
        Some(&owner.pat),
        &[
            "--json",
            "--no-input",
            "-R",
            &repo,
            "ruleset",
            "edit",
            &edit_id,
            "--kind",
            "branch",
            "--no-require-pr",
            "--yes",
        ],
    );
    assert_eq!(edited["require_pr"], false);
    assert_eq!(edited["require_approval"], true);
    assert_eq!(edited["required_approvals"], 3);
    assert_eq!(edited["concurrency"], "unchecked_last_write_wins");
    // Tag edit replaces allowed_user_ids; pattern stays unchanged.
    let edit_tag = h.json(
        Some(&owner.pat),
        &[
            "--json",
            "--no-input",
            "-R",
            &repo,
            "ruleset",
            "edit",
            tag_id_str.as_str(),
            "--kind",
            "tag",
            "--clear-allowed-users",
            "--yes",
        ],
    );
    assert_eq!(edit_tag["pattern"], "shared");
    assert_eq!(edit_tag["allowed_user_ids"], json!([]));
    // Restore the tag allowlist so the real push comparison below succeeds.
    h.json(
        Some(&owner.pat),
        &[
            "--json",
            "--no-input",
            "-R",
            &repo,
            "ruleset",
            "edit",
            tag_id_str.as_str(),
            "--kind",
            "tag",
            "--allowed-user",
            writer_id.as_str(),
            "--yes",
        ],
    );
    // Delete guards: --no-input without --yes writes nothing; --yes deletes.
    h.ifg(
        Some(&owner.pat),
        &[
            "--no-input",
            "-R",
            &repo,
            "ruleset",
            "delete",
            &edit_id,
            "--kind",
            "branch",
        ],
    )
    .assert()
    .code(2);
    let still = h.json(
        Some(&owner.pat),
        &[
            "--json", "-R", &repo, "ruleset", "view", &edit_id, "--kind", "branch",
        ],
    );
    assert_eq!(still["branch_name"], "editme");
    let deleted = h.json(
        Some(&owner.pat),
        &[
            "--json",
            "--no-input",
            "-R",
            &repo,
            "ruleset",
            "delete",
            &edit_id,
            "--kind",
            "branch",
            "--yes",
        ],
    );
    assert_eq!(
        deleted,
        json!({"kind": "branch", "id": edit_id.parse::<i64>().unwrap(), "deleted": true})
    );

    // Real Git HTTP push comparisons with a write member.
    let writer_clone_parent = h.home.path().join("writer");
    std::fs::create_dir_all(&writer_clone_parent).unwrap();
    let repo_url = http_url(&owner.username, &repo_name);
    git_http_ok(
        &writer_clone_parent,
        &writer.pat,
        &["clone", "-q", &repo_url, "clone"],
    );
    let clone = writer_clone_parent.join("clone");

    // No rule: preflight allowed and real push succeeds.
    let verdict = check(&h, &writer.pat, &repo, &["feature/ok"]).await;
    assert_eq!(verdict["decision"], "allowed", "{verdict}");
    assert_eq!(verdict["matched_rules"], json!([]));
    assert_eq!(verdict["merge"]["decision"], "unknown");
    let pushed = push_commit(&clone, &writer.pat, "feature/ok", "ok.txt");
    assert!(
        pushed.status.success(),
        "{}",
        String::from_utf8_lossy(&pushed.stderr)
    );

    // Exact and wildcard rules plus multi-rule stacking: both pushes fail and
    // the preflight names the same rejecting rule.
    for branch in ["release/2.0", "release/1.0"] {
        let verdict = check(&h, &writer.pat, &repo, &[branch]).await;
        assert_eq!(verdict["decision"], "denied", "{verdict}");
        assert_eq!(verdict["reasons"][0]["code"], "branch_protection");
        assert_eq!(
            verdict["reasons"][0]["message"],
            "push to protected branch 'release/*' is not allowed; open a pull request instead"
        );
        let output = push_commit(&clone, &writer.pat, branch, "release.txt");
        assert!(!output.status.success(), "{branch} push should be rejected");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("protected branch"), "{stderr}");
    }
    let stacked = check(&h, &writer.pat, &repo, &["release/1.0"]).await;
    assert_eq!(stacked["matched_rules"].as_array().unwrap().len(), 2);
    assert!(stacked["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["requirement"] == "require_pr" && item["effective"] == true));

    // Same-name branch and tag are independent; tag multi-rule stacking still
    // denies v1.0 (v* rule does not allowlist the writer).
    let branch_shared = check(&h, &writer.pat, &repo, &["shared", "--kind", "branch"]).await;
    assert_eq!(branch_shared["decision"], "denied", "{branch_shared}");
    assert_eq!(branch_shared["reasons"][0]["code"], "branch_protection");
    let tag_shared = check(&h, &writer.pat, &repo, &["shared", "--kind", "tag"]).await;
    assert_eq!(tag_shared["decision"], "allowed", "{tag_shared}");
    assert_eq!(tag_shared["ref"], "refs/tags/shared");
    let tag_v10 = check(&h, &writer.pat, &repo, &["v1.0", "--kind", "tag"]).await;
    assert_eq!(tag_v10["decision"], "denied", "{tag_v10}");
    assert_eq!(tag_v10["reasons"][0]["code"], "tag_protection");
    let tag_v2 = check(&h, &writer.pat, &repo, &["v2", "--kind", "tag"]).await;
    assert_eq!(tag_v2["decision"], "denied", "{tag_v2}");

    let denied_branch = push_commit(&clone, &writer.pat, "shared", "shared-branch.txt");
    assert!(!denied_branch.status.success());
    let shared_tag = push_tag(&clone, &writer.pat, "shared");
    assert!(
        shared_tag.status.success(),
        "{}",
        String::from_utf8_lossy(&shared_tag.stderr)
    );
    let denied_v10 = push_tag(&clone, &writer.pat, "v1.0");
    assert!(!denied_v10.status.success());
    let denied_v2 = push_tag(&clone, &writer.pat, "v2");
    assert!(!denied_v2.status.success());

    // Signed commits: allowlisted user is not allowed to push unsigned
    // commits; preflight says unknown, never allowed.
    let signed = check(&h, &writer.pat, &repo, &["signed"]).await;
    assert_eq!(signed["decision"], "unknown", "{signed}");
    assert_eq!(signed["unknowns"][0]["code"], "signed_commit_verification");
    assert_eq!(signed["matched_rules"][0]["allowlisted"], true);
    let signed_push = push_commit(&clone, &writer.pat, "signed", "signed.txt");
    assert!(
        !signed_push.status.success(),
        "unsigned push must be rejected"
    );

    // Admin does not bypass protection rules.
    let admin_release = check(&h, &owner.pat, &repo, &["release/1.0"]).await;
    assert_eq!(admin_release["decision"], "denied", "{admin_release}");
    let owner_clone_parent = h.home.path().join("owner-clone");
    std::fs::create_dir_all(&owner_clone_parent).unwrap();
    git_http_ok(
        &owner_clone_parent,
        &owner.pat,
        &["clone", "-q", &repo_url, "clone"],
    );
    let owner_clone = owner_clone_parent.join("clone");
    let owner_push = push_commit(&owner_clone, &owner.pat, "release/1.0", "owner-release.txt");
    assert!(
        !owner_push.status.success(),
        "admin push must be rejected too"
    );

    // Read-only member: rules visible, push refused by permission.
    let reader_verdict = check(&h, &reader.pat, &repo, &["feature/ok"]).await;
    assert_eq!(reader_verdict["decision"], "denied", "{reader_verdict}");
    assert_eq!(reader_verdict["reasons"][0]["code"], "access_denied");
    assert_eq!(reader_verdict["viewer"]["can_admin"], false);
    let reader_clone_parent = h.home.path().join("reader-clone");
    std::fs::create_dir_all(&reader_clone_parent).unwrap();
    git_http_ok(
        &reader_clone_parent,
        &reader.pat,
        &["clone", "-q", &repo_url, "clone"],
    );
    let reader_clone = reader_clone_parent.join("clone");
    let reader_push = push_commit(&reader_clone, &reader.pat, "feature/reader", "reader.txt");
    assert!(
        !reader_push.status.success(),
        "read-only member must not push"
    );

    // Stranger on a private repo cannot see rules; on a public repo the check
    // runs and denies the write.
    h.ifg(
        Some(&stranger.pat),
        &["-R", &repo, "ruleset", "check", "feature/ok"],
    )
    .assert()
    .code(4);
    h.ok(
        Some(&owner.pat),
        &[
            "-R",
            &pub_repo,
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "main",
            "--require-pr",
        ],
    );
    let stranger_public = check(&h, &stranger.pat, &pub_repo, &["main"]).await;
    assert_eq!(stranger_public["decision"], "denied", "{stranger_public}");
    assert_eq!(stranger_public["viewer"]["can_write"], false);
    assert!(stranger_public["viewer"]["can_read"].as_bool().unwrap());
    let anonymous_public = check_anon(&h, &pub_repo, &["main"]).await;
    assert_eq!(anonymous_public["decision"], "denied", "{anonymous_public}");
    assert_eq!(
        anonymous_public["reasons"][0]["code"],
        "authentication_required"
    );

    // Restricted PAT: branch limit and repo allowlist are evaluated by the
    // preflight and by real Git pushes.
    let limited_pat = create_token(
        &writer.pat,
        json!({
            "name": format!("{id}-limited"),
            "scopes": "repo:write",
            "repos": [repo],
            "refs": ["feature/*"],
        }),
    )
    .await;
    let limited_ok = check(&h, &limited_pat, &repo, &["feature/restricted"]).await;
    assert_eq!(limited_ok["decision"], "allowed", "{limited_ok}");
    assert_eq!(limited_ok["viewer"]["token"]["branch_limited"], true);
    let limited_branch = check(&h, &limited_pat, &repo, &["other/branch"]).await;
    assert_eq!(limited_branch["decision"], "denied", "{limited_branch}");
    assert_eq!(limited_branch["reasons"][0]["code"], "token_ref_limited");
    let limited_tag = check(&h, &limited_pat, &repo, &["free-tag", "--kind", "tag"]).await;
    assert_eq!(limited_tag["decision"], "denied", "{limited_tag}");
    assert_eq!(limited_tag["reasons"][0]["code"], "token_ref_limited");
    let limited_clone_parent = h.home.path().join("limited-clone");
    std::fs::create_dir_all(&limited_clone_parent).unwrap();
    git_http_ok(
        &limited_clone_parent,
        &limited_pat,
        &["clone", "-q", &repo_url, "clone"],
    );
    let limited_clone = limited_clone_parent.join("clone");
    let limited_push = push_commit(
        &limited_clone,
        &limited_pat,
        "feature/restricted",
        "restricted.txt",
    );
    assert!(
        limited_push.status.success(),
        "push inside the token limit should succeed: {}",
        String::from_utf8_lossy(&limited_push.stderr)
    );
    let limited_denied = push_commit(
        &limited_clone,
        &limited_pat,
        "other/branch",
        "restricted-bad.txt",
    );
    assert!(!limited_denied.status.success());
    let limited_tag_push = push_tag(&limited_clone, &limited_pat, "free-tag");
    assert!(!limited_tag_push.status.success());

    // Direct commit comparison: require_pr blocks REST contents writes too.
    let direct = check(
        &h,
        &writer.pat,
        &repo,
        &["shared", "--action", "direct-commit"],
    )
    .await;
    assert_eq!(direct["decision"], "denied", "{direct}");
    let raw = pat_client(&writer.pat)
        .raw(
            Method::POST,
            &format!("repos/{repo}/contents/direct.txt"),
            Some(&json!({
                "content": "aGVsbG8=",
                "message": "direct commit",
                "branch": "shared",
            })),
        )
        .await;
    assert!(raw.is_err(), "direct commit on protected branch must fail");

    // PR merge gates: ruleset check lists requirements and stays unknown;
    // real pr readiness/merge decide. The first matching rule for `main` is
    // `main` itself; its require_approval/required_approvals=1 is listed.
    let main_verdict = check(&h, &owner.pat, &repo, &["main"]).await;
    assert_eq!(main_verdict["decision"], "denied", "{main_verdict}");
    assert_eq!(main_verdict["merge"]["decision"], "unknown");
    assert!(main_verdict["merge"]["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["requirement"] == "required_approvals" && item["value"] == 1));

    // Set up the PR repository and compare readiness/merge with the rules.
    h.ok(
        Some(&owner.pat),
        &[
            "-R",
            &pr_repo,
            "ruleset",
            "create",
            "--kind",
            "branch",
            "--pattern",
            "main",
            "--require-pr",
            "--require-approval",
            "--required-approvals",
            "1",
            "--allow-force-push",
        ],
    );
    add_collaborator(
        &owner.pat,
        &owner.username,
        &pr_repo_name,
        &writer.username,
        "write",
    )
    .await;
    let pr_clone_parent = h.home.path().join("pr-writer");
    std::fs::create_dir_all(&pr_clone_parent).unwrap();
    let pr_url = http_url(&owner.username, &pr_repo_name);
    git_http_ok(
        &pr_clone_parent,
        &writer.pat,
        &["clone", "-q", &pr_url, "clone"],
    );
    let pr_clone = pr_clone_parent.join("clone");
    let pr_push = push_commit(&pr_clone, &writer.pat, "feature/pr", "pr.txt");
    assert!(
        pr_push.status.success(),
        "{}",
        String::from_utf8_lossy(&pr_push.stderr)
    );
    let created = h.json(
        Some(&writer.pat),
        &[
            "--json",
            "-R",
            &pr_repo,
            "pr",
            "create",
            "--head",
            "feature/pr",
            "--base",
            "main",
            "-t",
            "policy pr",
        ],
    );
    let number = created["number"].as_i64().unwrap().to_string();
    let pr_verdict = check(&h, &owner.pat, &pr_repo, &["main"]).await;
    assert_eq!(pr_verdict["decision"], "denied", "{pr_verdict}");
    assert_eq!(pr_verdict["merge"]["decision"], "unknown");
    let readiness = h.json(
        Some(&owner.pat),
        &["--json", "-R", &pr_repo, "pr", "readiness", &number],
    );
    assert_eq!(readiness["ready"], false, "{readiness}");
    assert!(
        readiness.to_string().contains("REQUIRED_APPROVALS_MISSING"),
        "{readiness}"
    );
    h.ifg(Some(&owner.pat), &["-R", &pr_repo, "pr", "merge", &number])
        .assert()
        .failure();
    h.ok(
        Some(&owner.pat),
        &[
            "-R",
            &pr_repo,
            "pr",
            "review",
            &number,
            "--approve",
            "-b",
            "ok",
        ],
    );
    let readiness = h.json(
        Some(&owner.pat),
        &["--json", "-R", &pr_repo, "pr", "readiness", &number],
    );
    assert_eq!(readiness["ready"], true, "{readiness}");
    h.ok(Some(&owner.pat), &["-R", &pr_repo, "pr", "merge", &number]);
    let merged = h.json(
        Some(&owner.pat),
        &["--json", "-R", &pr_repo, "pr", "view", &number],
    );
    assert_eq!(merged["state"], "merged");

    // Archived repository: preflight and real push both refuse; readers get
    // the ordinary access denial.
    let raw = pat_client(&owner.pat)
        .raw(Method::POST, &format!("repos/{repo}/archive"), None)
        .await
        .expect("archive");
    assert_eq!(
        serde_json::from_slice::<Value>(&raw).unwrap()["archived"],
        true
    );
    let archived_owner = check(&h, &owner.pat, &repo, &["feature/ok"]).await;
    assert_eq!(archived_owner["decision"], "denied", "{archived_owner}");
    assert_eq!(archived_owner["reasons"][0]["code"], "repository_archived");
    let archived_writer = check(&h, &writer.pat, &repo, &["feature/ok"]).await;
    assert_eq!(archived_writer["decision"], "denied", "{archived_writer}");
    assert_eq!(archived_writer["reasons"][0]["code"], "repository_archived");
    let archived_reader = check(&h, &reader.pat, &repo, &["feature/ok"]).await;
    assert_eq!(archived_reader["decision"], "denied", "{archived_reader}");
    assert_eq!(archived_reader["reasons"][0]["code"], "access_denied");
    let archived_push = push_commit(&clone, &writer.pat, "feature/archived", "archived.txt");
    assert!(!archived_push.status.success());
    let archived_commit = check(
        &h,
        &writer.pat,
        &repo,
        &["feature/ok", "--action", "direct-commit"],
    )
    .await;
    assert_eq!(archived_commit["decision"], "denied", "{archived_commit}");

    let _ = (stranger.id, pub_repo, pr_repo);
    cleanup(&h, &owner, &[repo_name, pr_repo_name, pub_repo_name]).await;
}
