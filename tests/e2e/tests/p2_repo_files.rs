//! P2 group A real E2E: repository content reading, templates, browse URLs,
//! filtered repository listings and publishing an existing local repository
//! against an isolated IronForge instance.
//!
//! Run against a disposable server/container:
//!   IFG_E2E_URL=http://127.0.0.1:PORT \
//!   cargo test -p ifg-e2e --test p2_repo_files -- --ignored --nocapture

use std::path::Path;
use std::process::{Command as StdCommand, Output, Stdio};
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
        "p2a-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn anonymous() -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p2a-e2e")
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

fn pat_client(pat: &str) -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p2a-e2e")
        .token(Secret::new(pat))
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

async fn register_user(prefix: &str) -> (String, String, String) {
    let client = anonymous();
    for _ in 0..50 {
        if client.health().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let id = run_id();
    let username = format!("{prefix}-{id}");
    let password = "Zq7!Pass-e2e-p2a";
    let raw = client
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
    (username, pat, jwt)
}

struct Harness {
    home: TempDir,
    user: String,
    pat: String,
}

impl Harness {
    async fn new() -> Self {
        let (user, pat, _) = register_user("p2a").await;
        Self {
            home: TempDir::new().unwrap(),
            user,
            pat,
        }
    }

    fn ifg_with_pat(&self, pat: &str) -> IfgCommand {
        let mut command = IfgCommand::cargo_bin("ifg").unwrap();
        command
            .env("XDG_CONFIG_HOME", self.home.path())
            .env("IRONFORGE_URL", e2e_url())
            .env("IRONFORGE_PAT", pat)
            .env_remove("IFG_NO_INPUT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .env("GIT_TERMINAL_PROMPT", "0");
        command
    }

    fn ifg(&self) -> IfgCommand {
        self.ifg_with_pat(&self.pat)
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let output = self.ifg().args(args).assert().success();
        String::from_utf8(output.get_output().stdout.clone()).expect("utf8 stdout")
    }

    fn run_bytes(&self, args: &[&str]) -> Vec<u8> {
        let output = self.ifg().args(args).assert().success();
        output.get_output().stdout.clone()
    }

    fn run_fail(&self, args: &[&str]) -> String {
        let output = self.ifg().args(args).assert().failure();
        String::from_utf8_lossy(&output.get_output().stderr).to_string()
    }

    fn repo_url(&self, repo: &str) -> String {
        format!(
            "{}/git/{}/{}.git",
            e2e_url().trim_end_matches('/'),
            self.user,
            repo
        )
    }
}

fn git_env(command: &mut StdCommand, token: Option<&str>) {
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "");
    for key in ["GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_0", "GIT_CONFIG_VALUE_0"] {
        command.env_remove(key);
    }
    if let Some(token) = token {
        command
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.extraheader")
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {token}"),
            );
    }
}

fn git(cwd: &Path, args: &[&str], token: Option<&str>) -> Output {
    let mut command = StdCommand::new("git");
    command.current_dir(cwd).args(args);
    git_env(&mut command, token);
    command.output().expect("run git")
}

fn git_ok(cwd: &Path, args: &[&str], token: Option<&str>) -> String {
    let output = git(cwd, args, token);
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn git_bytes(cwd: &Path, args: &[&str]) -> Vec<u8> {
    let output = git(cwd, args, None);
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn hash_blob(cwd: &Path, bytes: &[u8]) -> String {
    use std::io::Write;
    let mut child = StdCommand::new("git")
        .current_dir(cwd)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hash-object");
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn add_blob(cwd: &Path, path: &str, bytes: &[u8]) -> String {
    let sha = hash_blob(cwd, bytes);
    let output = git(
        cwd,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{sha},{path}"),
        ],
        None,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    sha
}

fn write_commit(cwd: &Path, message: &str, parent: Option<&str>) -> String {
    let tree = git_ok(cwd, &["write-tree"], None);
    let mut args = vec!["commit-tree", &tree];
    if let Some(parent) = parent {
        args.push("-p");
        args.push(parent);
    }
    args.extend(["-m", message]);
    git_ok(cwd, &args, None)
}

fn push_ref(cwd: &Path, repo_url: &str, token: &str, sha: &str, target: &str) {
    git_ok(
        cwd,
        &["push", "-q", repo_url, &format!("{sha}:{target}")],
        Some(token),
    );
}

fn encode_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric()
            || matches!(ch, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')')
        {
            out.push(ch);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_component)
        .collect::<Vec<_>>()
        .join("/")
}

async fn api_get(pat: &str, path: &str) -> Value {
    let raw = pat_client(pat)
        .raw(Method::GET, path, None)
        .await
        .unwrap_or_else(|error| panic!("GET {path}: {error}"));
    serde_json::from_slice(&raw).unwrap()
}

async fn api_delete(pat: &str, path: &str) {
    let _ = pat_client(pat).raw(Method::DELETE, path, None).await;
}

#[tokio::test]
#[ignore = "needs a live isolated IronForge (scripts/e2e.sh)"]
async fn repository_content_templates_browse_and_filters_against_real_server() {
    let h = Harness::new().await;
    let id = run_id();
    let repo = format!("files-{id}");
    h.run_ok(&["repo", "create", &repo, "--private"]);

    let work = tempfile::tempdir().unwrap();
    git_ok(work.path(), &["init", "-q"], None);
    git_ok(work.path(), &["config", "user.name", "P2 E2E"], None);
    git_ok(
        work.path(),
        &["config", "user.email", "p2e@example.invalid"],
        None,
    );

    let unicode_path = "中文 目录/文件 名#1?.txt";
    let weird_path = "weird:a^b~c{d}.txt";
    let binary = vec![0u8, 1, 2, 0x1b, b'[', b'2', b'J', 0xff, 0xfe, 0x80];
    let invalid_utf8 = vec![0xffu8, 0xfe, b'A', b'B'];
    let text_a = "第一行\n第二行 with space\tand tab\n".as_bytes();
    let text_b = "第三行\n".as_bytes();
    for (path, bytes) in [
        (unicode_path, text_a.to_vec()),
        (weird_path, "weird path bytes\n".as_bytes().to_vec()),
        ("bin/data.bin", binary.clone()),
        ("invalid-utf8.txt", invalid_utf8.clone()),
        ("empty.txt", Vec::new()),
    ] {
        let _ = add_blob(work.path(), path, &bytes);
    }
    let sha_a = write_commit(work.path(), "first", None);
    add_blob(work.path(), unicode_path, text_b);
    let sha_b = write_commit(work.path(), "second", Some(&sha_a));

    let repo_url = h.repo_url(&repo);
    push_ref(work.path(), &repo_url, &h.pat, &sha_a, "refs/heads/main");
    push_ref(
        work.path(),
        &repo_url,
        &h.pat,
        &sha_b,
        "refs/heads/feature/中文",
    );
    push_ref(work.path(), &repo_url, &h.pat, &sha_a, "refs/heads/same");
    push_ref(work.path(), &repo_url, &h.pat, &sha_a, "refs/heads/ambig");
    push_ref(work.path(), &repo_url, &h.pat, &sha_a, "refs/tags/v1.0");
    push_ref(work.path(), &repo_url, &h.pat, &sha_b, "refs/tags/ambig");
    // Annotated tag to verify peeling.
    git_ok(
        work.path(),
        &[
            "-c",
            "user.name=P2",
            "-c",
            "user.email=p2@example.invalid",
            "tag",
            "-a",
            "v1.0-ann",
            "-m",
            "release",
            &sha_a,
        ],
        None,
    );
    push_ref(
        work.path(),
        &repo_url,
        &h.pat,
        &git_ok(work.path(), &["rev-parse", "v1.0-ann"], None),
        "refs/tags/v1.0-ann",
    );
    // Move the `same` branch forward to the second commit (fast-forward).
    push_ref(work.path(), &repo_url, &h.pat, &sha_b, "refs/heads/same");

    let target = format!("{}/{}", h.user, repo);

    // read-dir default ref and ref with slash/unicode returns path/type/object.
    let root_entries: Value =
        serde_json::from_str(&h.run_ok(&["--json", "-R", &target, "repo", "read-dir"])).unwrap();
    let root_paths: Vec<&str> = root_entries
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert!(root_paths.contains(&"中文 目录"), "{root_paths:?}");
    assert!(root_paths.contains(&"bin"), "{root_paths:?}");
    let sub_entries: Value = serde_json::from_str(&h.run_ok(&[
        "--json",
        "-R",
        &target,
        "repo",
        "read-dir",
        "中文 目录",
        "--ref",
        "feature/中文",
    ]))
    .unwrap();
    let entry = &sub_entries.as_array().unwrap()[0];
    assert_eq!(entry["path"], unicode_path);
    assert_eq!(entry["kind"], "blob");
    assert_eq!(entry["size"], text_b.len() as i64);
    assert!(entry["sha"].as_str().is_some_and(|sha| sha.len() == 40));

    // Compare raw downloaded bytes to the exact Git blob for every ref/path.
    let binary_sha = hash_blob(work.path(), &binary);
    let invalid_sha = hash_blob(work.path(), &invalid_utf8);
    let empty_sha = hash_blob(work.path(), &[]);
    let unicode_a_sha = hash_blob(work.path(), text_a);
    let unicode_b_sha = hash_blob(work.path(), text_b);
    let weird_sha = hash_blob(work.path(), b"weird path bytes\n");
    let expected_bytes = |sha: &str| git_bytes(work.path(), &["cat-file", "blob", sha]);

    for (path, git_ref, blob_sha) in [
        (unicode_path, "main", unicode_a_sha.as_str()),
        (unicode_path, "feature/中文", unicode_b_sha.as_str()),
        (unicode_path, "refs/tags/v1.0", unicode_a_sha.as_str()),
        (unicode_path, "refs/tags/v1.0-ann", unicode_a_sha.as_str()),
        (unicode_path, sha_a.as_str(), unicode_a_sha.as_str()),
        (unicode_path, sha_b.as_str(), unicode_b_sha.as_str()),
        // `same` moved to sha_b; the exact sha_a must remain unchanged.
        (unicode_path, "same", unicode_b_sha.as_str()),
        (unicode_path, sha_a.as_str(), unicode_a_sha.as_str()),
        (weird_path, "main", weird_sha.as_str()),
        ("bin/data.bin", "main", binary_sha.as_str()),
        ("invalid-utf8.txt", "main", invalid_sha.as_str()),
        ("empty.txt", "main", empty_sha.as_str()),
    ] {
        let downloaded = h.run_bytes(&["-R", &target, "repo", "read-file", path, "--ref", git_ref]);
        assert_eq!(
            downloaded,
            expected_bytes(blob_sha),
            "path {path} ref {git_ref}"
        );
    }

    // --output exact bytes, explicit --clobber and preflight failure.
    let out_dir = tempfile::tempdir().unwrap();
    let out_file = out_dir.path().join("data.bin");
    h.ifg()
        .args([
            "-R",
            &target,
            "repo",
            "read-file",
            "bin/data.bin",
            "--output",
            out_file.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(
        std::fs::read(&out_file).unwrap(),
        expected_bytes(&binary_sha)
    );
    let before = std::fs::read(&out_file).unwrap();
    let failed = h
        .ifg()
        .args([
            "-R",
            &target,
            "repo",
            "read-file",
            "bin/data.bin",
            "--output",
            out_file.to_str().unwrap(),
        ])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&failed.get_output().stderr);
    assert!(stderr.contains("--clobber"), "{stderr}");
    assert_eq!(std::fs::read(&out_file).unwrap(), before);
    h.run_ok(&[
        "-R",
        &target,
        "repo",
        "read-file",
        "bin/data.bin",
        "--ref",
        "main",
        "--output",
        out_file.to_str().unwrap(),
        "--clobber",
    ]);
    assert_eq!(
        std::fs::read(&out_file).unwrap(),
        expected_bytes(&binary_sha)
    );
    // A failed request with --clobber must not destroy the existing file.
    let failed = h
        .ifg()
        .args([
            "-R",
            &target,
            "repo",
            "read-file",
            "does-not-exist.bin",
            "--output",
            out_file.to_str().unwrap(),
            "--clobber",
        ])
        .assert()
        .failure();
    assert!(!failed.get_output().stderr.is_empty());
    assert_eq!(
        std::fs::read(&out_file).unwrap(),
        expected_bytes(&binary_sha)
    );
    assert_eq!(std::fs::read_dir(out_dir.path()).unwrap().count(), 1);

    // Same-named branch and tag without qualification fails explicitly.
    let stderr = h.run_fail(&[
        "-R",
        &target,
        "repo",
        "read-file",
        unicode_path,
        "--ref",
        "ambig",
    ]);
    assert!(stderr.contains("ambiguous"), "{stderr}");
    let from_tag = h.run_bytes(&[
        "-R",
        &target,
        "repo",
        "read-file",
        unicode_path,
        "--ref",
        "refs/tags/ambig",
    ]);
    assert_eq!(from_tag, expected_bytes(&unicode_b_sha));

    // Browse URLs match the real SPA routes and encoding.
    let browse = h.run_ok(&[
        "-R",
        &target,
        "browse",
        "--file",
        unicode_path,
        "--ref",
        "feature/中文",
        "--lines",
        "2-3",
        "--no-browser",
    ]);
    let base_url = e2e_url();
    let base = base_url.trim_end_matches('/');
    assert_eq!(
        browse.trim(),
        format!(
            "{base}/{}/{}/blob/{}?ref=feature%2F%E4%B8%AD%E6%96%87#L2-L3",
            h.user,
            repo,
            encode_path(unicode_path)
        )
    );

    // Template lists and content.
    let license = h.run_ok(&["repo", "license", "view", "mit"]);
    assert!(license.contains("MIT License"));
    let gitignore = h.run_ok(&["repo", "gitignore", "view", "rust"]);
    assert!(gitignore.contains("target"));
    let list: Value =
        serde_json::from_str(&h.run_ok(&["--json", "repo", "gitignore", "list"])).unwrap();
    assert!(list["data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["key"] == "rust"));

    // Filters on real server.
    let public_repo = format!("pub-{id}");
    h.run_ok(&["repo", "create", &public_repo, "--init"]);
    let public_arch = format!("puba-{id}");
    h.run_ok(&["repo", "create", &public_arch, "--init"]);
    h.run_ok(&[
        "repo",
        "archive",
        "-R",
        &format!("{}/{}", h.user, public_arch),
        "--yes",
    ]);
    let listed: Value = serde_json::from_str(&h.run_ok(&[
        "--json",
        "repo",
        "list",
        &h.user,
        "--visibility",
        "public",
        "--archived=true",
        "--limit",
        "10",
    ]))
    .unwrap();
    let names: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|repo| repo["name"].as_str())
        .collect();
    assert_eq!(names, vec![public_arch.as_str()], "{names:?}");
    let listed: Value = serde_json::from_str(&h.run_ok(&[
        "--json",
        "repo",
        "list",
        &h.user,
        "--visibility",
        "private",
        "--archived=false",
        "--limit",
        "10",
    ]))
    .unwrap();
    let names: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|repo| repo["name"].as_str())
        .collect();
    assert!(names.contains(&repo.as_str()), "{names:?}");

    // Private repository denied to another authenticated user.
    let (other_user, other_pat, _) = register_user("p2b").await;
    let other = Harness {
        home: TempDir::new().unwrap(),
        user: other_user,
        pat: other_pat,
    };
    let stderr = other.run_fail(&["-R", &target, "repo", "read-file", "empty.txt"]);
    assert!(
        stderr.contains("access denied") || stderr.contains("403"),
        "{stderr}"
    );
    let stderr = other.run_fail(&["-R", &target, "repo", "read-dir"]);
    assert!(
        stderr.contains("access denied") || stderr.contains("403"),
        "{stderr}"
    );

    // Repository-restricted read-only PAT can read but cannot create.
    let raw = pat_client(&h.pat)
        .raw(
            Method::POST,
            "users/tokens",
            Some(&json!({"name": format!("{id}-read"), "scopes": "repo:read"})),
        )
        .await
        .expect("scoped PAT");
    let read_pat = serde_json::from_slice::<Value>(&raw).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let bytes = h
        .ifg_with_pat(&read_pat)
        .args(["-R", &target, "repo", "read-file", "empty.txt"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert!(bytes.is_empty());
    let assertion = h
        .ifg_with_pat(&read_pat)
        .args(["repo", "create", &format!("denied-{id}")])
        .assert()
        .failure();
    assert!(!assertion.get_output().stderr.is_empty());

    // Archived repositories stay readable.
    h.run_ok(&["repo", "archive", "-R", &target, "--yes"]);
    let bytes = h.run_bytes(&[
        "-R",
        &target,
        "repo",
        "read-file",
        unicode_path,
        "--ref",
        sha_a.as_str(),
    ]);
    assert_eq!(bytes, expected_bytes(&unicode_a_sha));
    h.run_ok(&["repo", "unarchive", "-R", &target, "--yes"]);

    // Clean up created repositories.
    for name in [&repo, &public_repo, &public_arch] {
        api_delete(&h.pat, &format!("repos/{}/{name}", h.user)).await;
    }
}

#[tokio::test]
#[ignore = "needs a live isolated IronForge (scripts/e2e.sh)"]
async fn publish_local_repo_preserves_worktree_remote_credentials_and_pushes_one_branch() {
    let h = Harness::new().await;
    let id = run_id();
    let repo_name = format!("publish-{id}");

    let source = tempfile::tempdir().unwrap();
    git_ok(
        source.path(),
        &["init", "-q", "-b", "feature/publish"],
        None,
    );
    git_ok(source.path(), &["config", "user.name", "Publish E2E"], None);
    git_ok(
        source.path(),
        &["config", "user.email", "publish-e2e@example.invalid"],
        None,
    );
    std::fs::write(source.path().join("tracked.txt"), "committed content\n").unwrap();
    git_ok(source.path(), &["add", "tracked.txt"], None);
    git_ok(
        source.path(),
        &["commit", "-q", "-m", "initial commit"],
        None,
    );
    // A second branch and a tag that must not be pushed.
    git_ok(
        source.path(),
        &["checkout", "-q", "-b", "other-branch"],
        None,
    );
    std::fs::write(source.path().join("other.txt"), "other branch\n").unwrap();
    git_ok(source.path(), &["add", "other.txt"], None);
    git_ok(source.path(), &["commit", "-q", "-m", "other commit"], None);
    git_ok(source.path(), &["tag", "local-only-tag"], None);
    git_ok(source.path(), &["checkout", "-q", "feature/publish"], None);
    git_ok(
        source.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/original.git",
        ],
        None,
    );
    // Uncommitted tracked modification, untracked file and staged change.
    std::fs::write(
        source.path().join("tracked.txt"),
        "uncommitted modification\n",
    )
    .unwrap();
    std::fs::write(source.path().join("untracked.txt"), "untracked data\n").unwrap();
    let status_before = git_ok(source.path(), &["status", "--porcelain"], None);
    let diff_before = git_ok(source.path(), &["diff"], None);
    let staged_before = git_ok(source.path(), &["diff", "--cached"], None);
    let index_before = git_ok(source.path(), &["ls-files", "--stage"], None);
    let config_before = git_ok(source.path(), &["config", "--local", "--list"], None);

    let clone_parent = tempfile::tempdir().unwrap();
    let args = [
        "--json",
        "repo",
        "create",
        repo_name.as_str(),
        "--private",
        "--source",
        source.path().to_str().unwrap(),
        "--push",
        "--remote",
        "ironforge",
        "--clone",
    ];
    let output = h
        .ifg()
        .current_dir(clone_parent.path())
        .args(args)
        .assert()
        .success();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    let target = format!("{}/{}", h.user, repo_name);
    let remote_url = h.repo_url(&repo_name);
    assert_eq!(report["ok"], true);
    assert_eq!(
        report["completed"],
        json!(["create", "remote", "push", "clone"])
    );
    assert_eq!(report["failed"], Value::Null);
    assert_eq!(report["remote_url"], remote_url);
    assert_eq!(report["branch"], "feature/publish");
    assert_eq!(report["repository"]["name"], repo_name);
    assert_eq!(report["repository"]["default_branch"], "feature/publish");
    assert!(report["recovery"].as_array().unwrap().is_empty());

    // Server reflects only the selected branch and the configured default.
    let repo_info = api_get(&h.pat, &format!("repos/{target}")).await;
    assert_eq!(repo_info["default_branch"], "feature/publish");
    assert_eq!(repo_info["is_private"], true);
    let branches: Value = api_get(&h.pat, &format!("repos/{target}/branches")).await;
    assert_eq!(branches, json!(["feature/publish"]));
    let tags: Value = api_get(&h.pat, &format!("repos/{target}/tags")).await;
    assert_eq!(tags, json!([]));
    let pushed = h.run_bytes(&[
        "-R",
        &target,
        "repo",
        "read-file",
        "tracked.txt",
        "--ref",
        "feature/publish",
    ]);
    assert_eq!(pushed, b"committed content\n");

    // Source checkout, index and original remote are unchanged.
    assert_eq!(
        git_ok(source.path(), &["status", "--porcelain"], None),
        status_before
    );
    assert_eq!(git_ok(source.path(), &["diff"], None), diff_before);
    assert_eq!(
        git_ok(source.path(), &["diff", "--cached"], None),
        staged_before
    );
    assert_eq!(
        git_ok(source.path(), &["ls-files", "--stage"], None),
        index_before
    );
    let config_after = git_ok(source.path(), &["config", "--local", "--list"], None);
    assert!(config_after.contains("remote.origin.url=https://example.invalid/original.git"));
    assert!(config_after.contains(&format!("remote.ironforge.url={remote_url}")));
    assert!(
        !config_after.contains(&format!("{}@", h.user)),
        "{config_after}"
    );
    assert!(
        !config_after.contains(&h.pat),
        "token leaked into git config"
    );
    assert!(!config_before.contains("remote.ironforge"));
    assert!(!config_after.to_ascii_lowercase().contains("extraheader"));
    let remotes = git_ok(source.path(), &["remote", "-v"], None);
    assert!(!remotes.contains(&h.pat), "{remotes}");
    assert!(
        remotes.contains("origin\thttps://example.invalid/original.git"),
        "{remotes}"
    );

    // Clone directory is clean and points at the credential-free URL.
    let clone = clone_parent.path().join(&repo_name);
    assert!(clone.is_dir());
    assert_eq!(
        std::fs::read_to_string(clone.join("tracked.txt")).unwrap(),
        "committed content\n"
    );
    assert!(!clone.join("untracked.txt").exists());
    let clone_url = git_ok(&clone, &["remote", "get-url", "origin"], None);
    assert_eq!(clone_url, remote_url);
    assert!(!clone_url.contains(&h.pat));
    assert!(git_ok(&clone, &["status", "--porcelain"], None).is_empty());

    // Existing clone target is rejected before creating the remote repository.
    let occupied_name = format!("occupied-{id}");
    std::fs::create_dir(clone_parent.path().join(&occupied_name)).unwrap();
    let assertion = h
        .ifg()
        .current_dir(clone_parent.path())
        .args(["repo", "create", &occupied_name, "--clone"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(stderr.contains("already exists"), "{stderr}");
    let missing = pat_client(&h.pat)
        .raw(
            Method::GET,
            &format!("repos/{}/{occupied_name}", h.user),
            None,
        )
        .await;
    assert!(
        missing.is_err(),
        "preflight failure must not create a repository"
    );

    api_delete(&h.pat, &format!("repos/{}/{repo_name}", h.user)).await;
}
