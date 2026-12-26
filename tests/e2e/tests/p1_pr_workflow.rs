//! P1 group A real E2E against a disposable IronForge instance: PR editing,
//! labels/assignees, milestones, base changes, comment ownership, server-side
//! list filters, fork/same-name branches, pagination, bound auto-merge/queue,
//! merge conflicts, revert differences and permission revocation.
//!
//! Run with the pinned image via bash scripts/e2e-docker.sh --pr-workflow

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

fn run_id(tag: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!(
        "p1a-{tag}-{}{:02}",
        nanos % 100_000_000,
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn anonymous() -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p1a-pr-e2e")
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

fn pat_client(pat: &str) -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p1a-pr-e2e")
        .token(Secret::new(pat))
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

struct User {
    name: String,
    pat: String,
    home: TempDir,
    client: Client,
}

impl User {
    fn ifg(&self) -> IfgCommand {
        let mut cmd = IfgCommand::cargo_bin("ifg").unwrap();
        cmd.env("XDG_CONFIG_HOME", self.home.path())
            .env("IRONFORGE_URL", e2e_url())
            .env("IRONFORGE_PAT", &self.pat)
            .env_remove("IFG_NO_INPUT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .timeout(Duration::from_secs(120));
        cmd
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let output = self.ifg().args(args).output().unwrap();
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        )
    }

    fn run_stdin(&self, args: &[&str], stdin: &str) -> (i32, String, String) {
        let output = self
            .ifg()
            .args(args)
            .write_stdin(stdin.to_string())
            .output()
            .unwrap();
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, stdout, stderr) = self.run(args);
        assert_eq!(code, 0, "ifg {args:?} failed: {stderr}");
        stdout
    }

    fn json(&self, args: &[&str]) -> Value {
        let stdout = self.ok(args);
        serde_json::from_str(&stdout)
            .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {stdout}"))
    }
}

async fn register(tag: &str) -> User {
    let client = anonymous();
    let mut healthy = false;
    for _ in 0..30 {
        if client.health().await.is_ok() {
            healthy = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(healthy, "no IronForge at {}", e2e_url());
    let id = run_id(tag);
    let username = format!("{id}-u");
    let password = "Zq7!Pass-p1a-e2e";
    let registered = client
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
    let registered: Value = serde_json::from_slice(&registered).unwrap();
    let jwt = registered["token"].as_str().expect("jwt").to_string();
    let created = pat_client(&jwt)
        .raw(
            Method::POST,
            "users/tokens",
            Some(&json!({"name": format!("{id}-pat"), "scopes": "repo,user"})),
        )
        .await
        .expect("create PAT");
    let created: Value = serde_json::from_slice(&created).unwrap();
    let pat = created["token"].as_str().expect("pat").to_string();
    User {
        name: username,
        client: pat_client(&pat),
        pat,
        home: TempDir::new().unwrap(),
    }
}

fn git(dir: &Path, args: &[&str], pat: &str) -> String {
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
        .env("GIT_CONFIG_VALUE_0", format!("Authorization: Bearer {pat}"))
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

fn clone_repo(user: &User, owner: &str, repo: &str, dir: &Path) {
    let parent = dir.parent().unwrap();
    std::fs::create_dir_all(parent).unwrap();
    let url = format!("{}/git/{owner}/{repo}.git", e2e_url());
    git(
        parent,
        &["clone", "-q", &url, dir.to_str().unwrap()],
        &user.pat,
    );
}

fn write_file(dir: &Path, path: &str, content: &str) {
    let target = dir.join(path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(target, content).unwrap();
}

fn commit_on_branch(dir: &Path, branch: &str, path: &str, content: &str, message: &str, pat: &str) {
    let current = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"], pat);
    if current != branch {
        let exists = git(dir, &["branch", "--list", branch], pat);
        if exists.is_empty() {
            git(dir, &["checkout", "-q", "-b", branch], pat);
        } else {
            git(dir, &["checkout", "-q", branch], pat);
        }
    }
    write_file(dir, path, content);
    git(dir, &["add", "-A"], pat);
    git(dir, &["commit", "-q", "-m", message], pat);
    git(dir, &["push", "-q", "origin", branch], pat);
}

async fn api(user: &User, method: Method, path: &str, body: Option<Value>) -> Value {
    let bytes = user
        .client
        .raw(method, path, body.as_ref())
        .await
        .unwrap_or_else(|error| panic!("{path}: {error}"));
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }
}

async fn api_status(user: &User, method: Method, path: &str, body: Option<Value>) -> u16 {
    match user.client.raw(method, path, body.as_ref()).await {
        Ok(_) => 200,
        Err(error) => error.status().unwrap_or(0),
    }
}

async fn create_repo(user: &User, name: &str, private: bool) -> String {
    let value = api(
        user,
        Method::POST,
        "repos",
        Some(json!({"name": name, "is_private": private, "auto_init": true})),
    )
    .await;
    assert_eq!(value["name"], name, "create repo {name}: {value}");
    format!("{}/{}", user.name, name)
}

async fn create_pr(user: &User, repo: &str, head: &str, base: &str, title: &str) -> i64 {
    let value = user.json(&[
        "-R", repo, "pr", "create", "--head", head, "--base", base, "-t", title, "--json",
    ]);
    value["number"].as_i64().expect("PR number")
}

fn temp_dir() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("repo");
    (dir, path)
}

// ── 1. edit, labels/assignees, milestone, base, comments ────────────────

#[tokio::test]
#[ignore = "needs a live IronForge with P1 A server changes"]
async fn pr_edit_assignments_base_milestone_and_comments() {
    let alice = register("edit-a").await;
    let bob = register("edit-b").await;
    let charlie = register("edit-c").await;
    let name = run_id("edit-repo");
    let repo = create_repo(&alice, &name, false).await;
    let other = create_repo(&alice, &format!("{name}-other"), false).await;
    let (_tmp, dir) = temp_dir();
    clone_repo(&alice, &alice.name, &name, &dir);
    commit_on_branch(&dir, "feature", "a.txt", "one\n", "add a", &alice.pat);
    // A second base branch for the base-change check.
    git(
        &dir,
        &["checkout", "-q", "-b", "develop", "main"],
        &alice.pat,
    );
    git(&dir, &["push", "-q", "origin", "develop"], &alice.pat);

    for label in ["bug", "ui", "extra"] {
        let created = api(
            &alice,
            Method::POST,
            &format!("repos/{repo}/labels"),
            Some(json!({"name": label, "color": "ff0000"})),
        )
        .await;
        assert!(created["id"].as_i64().is_some());
    }
    let milestone = api(
        &alice,
        Method::POST,
        &format!("repos/{repo}/milestones"),
        Some(json!({"title": "v1"})),
    )
    .await;
    let milestone_id = milestone["id"].as_i64().unwrap();
    let foreign = api(
        &alice,
        Method::POST,
        &format!("repos/{other}/milestones"),
        Some(json!({"title": "foreign"})),
    )
    .await;
    let foreign_id = foreign["id"].as_i64().unwrap();

    // pr create assigns labels, assignees and milestone; follow-ups run.
    let created = alice.json(&[
        "-R",
        &repo,
        "pr",
        "create",
        "--head",
        "feature",
        "--base",
        "main",
        "-t",
        "Feature PR",
        "--label",
        "bug",
        "--label",
        "ui",
        "--assignee",
        &bob.name,
        "--milestone",
        "v1",
        "--json",
    ]);
    let number = created["number"].as_i64().unwrap();
    let labels = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{number}/labels"),
        None,
    )
    .await;
    assert_eq!(labels["labels"], json!(["bug", "ui"]));
    let stored = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{number}/assignees"),
        None,
    )
    .await;
    assert_eq!(stored["assignees"], json!([bob.name]));
    let row = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{number}"),
        None,
    )
    .await;
    assert_eq!(row["milestone_id"], milestone_id);

    // Partial failure after creation: an unknown reviewer fails the follow-up,
    // reports the created PR and a recovery command, and leaves the PR open.
    git(
        &dir,
        &["checkout", "-q", "-b", "partial", "main"],
        &alice.pat,
    );
    write_file(&dir, "partial.txt", "partial\n");
    git(&dir, &["add", "-A"], &alice.pat);
    git(&dir, &["commit", "-q", "-m", "partial"], &alice.pat);
    git(&dir, &["push", "-q", "origin", "partial"], &alice.pat);
    let (code, stdout, stderr) = alice.run(&[
        "-R",
        &repo,
        "pr",
        "create",
        "--head",
        "partial",
        "--base",
        "main",
        "-t",
        "Partial PR",
        "--reviewer",
        "ghost-reviewer-p1a",
    ]);
    assert_ne!(code, 0, "unknown reviewer must fail: {stdout} {stderr}");
    assert!(stderr.contains("created pull request"), "{stderr}");
    assert!(stderr.contains("pr reviewers add"), "{stderr}");
    let prs = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls?state=open"),
        None,
    )
    .await;
    assert_eq!(prs["data"].as_array().unwrap().len(), 2);

    // Incremental label/assignee edits via CLI.
    let edited = alice.json(&[
        "-R",
        &repo,
        "pr",
        "edit",
        &number.to_string(),
        "--add-label",
        "extra",
        "--remove-label",
        "ui",
        "--add-assignee",
        &alice.name,
        "--remove-assignee",
        &bob.name,
        "--json",
    ]);
    assert_eq!(edited["label_names"], json!(["bug", "extra"]));
    assert_eq!(edited["assignees"], json!([alice.name]));
    let stored = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{number}/assignees"),
        None,
    )
    .await;
    assert_eq!(stored["assignees"], json!([alice.name]));
    let denied = api_status(
        &bob,
        Method::POST,
        &format!("repos/{repo}/pulls/{number}/labels"),
        Some(json!({"labels": ["bug"]})),
    )
    .await;
    assert_eq!(denied, 403, "non-writer cannot change labels");

    // Milestone: remove, set, and reject a milestone of another repository.
    let cleared = alice.json(&[
        "-R",
        &repo,
        "pr",
        "edit",
        &number.to_string(),
        "--remove-milestone",
        "--json",
    ]);
    assert!(cleared["milestone_id"].is_null());
    let set = alice.json(&[
        "-R",
        &repo,
        "pr",
        "edit",
        &number.to_string(),
        "--milestone",
        "v1",
        "--json",
    ]);
    assert_eq!(set["milestone_id"], milestone_id);
    let cross = api_status(
        &alice,
        Method::PATCH,
        &format!("repos/{repo}/pulls/{number}"),
        Some(json!({"milestone_id": foreign_id})),
    )
    .await;
    assert_eq!(cross, 400, "cross-repository milestone must be refused");
    let (code, _, stderr) = alice.run(&[
        "-R",
        &repo,
        "pr",
        "edit",
        &number.to_string(),
        "--milestone",
        "foreign",
    ]);
    assert_eq!(code, 2, "unknown local milestone title: {stderr}");

    // --body-file from stdin and from a file.
    let (code, stdout, stderr) = alice.run_stdin(
        &[
            "-R",
            &repo,
            "pr",
            "edit",
            &number.to_string(),
            "--body-file",
            "-",
            "--json",
        ],
        "body from stdin\n",
    );
    assert_eq!(code, 0, "stdin body: {stderr}");
    let value: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(value["body"], "body from stdin\n");
    let body_file = alice.home.path().join("pr-body.md");
    std::fs::write(&body_file, "body from file").unwrap();
    let value = alice.json(&[
        "-R",
        &repo,
        "pr",
        "edit",
        &number.to_string(),
        "--body-file",
        body_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(value["body"], "body from file");

    // Base change updates the diff's base branch.
    let changed = alice.json(&[
        "-R",
        &repo,
        "pr",
        "edit",
        &number.to_string(),
        "--base",
        "develop",
        "--json",
    ]);
    assert_eq!(changed["base_branch"], "develop");
    let diff = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{number}/diff"),
        None,
    )
    .await;
    assert_eq!(diff["base_branch"], "develop");

    // Comments: general comments are separate from review threads; only the
    // author edits their own latest comment.
    let first = alice.json(&[
        "-R",
        &repo,
        "pr",
        "comment",
        &number.to_string(),
        "-b",
        "alice first",
        "--json",
    ]);
    let alice_comment_id = first["id"].as_i64().unwrap();
    let second = bob.json(&[
        "-R",
        &repo,
        "pr",
        "comment",
        &number.to_string(),
        "-b",
        "bob comment",
        "--json",
    ]);
    let bob_comment_id = second["id"].as_i64().unwrap();
    // Bob posts an inline review thread too.
    let inline = bob.json(&[
        "-R",
        &repo,
        "pr",
        "comment",
        &number.to_string(),
        "--path",
        "a.txt",
        "--line",
        "1",
        "-b",
        "inline thread",
        "--json",
    ]);
    let inline_review_id = inline["review_id"].as_i64().unwrap();
    // Use the inline comment ID, never its review ID or the PR number.
    let inline_id = inline["id"].as_i64().unwrap().to_string();
    let file = bob.home.path().join("evidence.txt");
    let copy = bob.home.path().join("download.txt");
    std::fs::write(&file, b"review evidence").unwrap();
    let attachment = |args: &[&str]| {
        let mut cmd = vec!["-R", &repo, "pr", "attachment"];
        cmd.extend_from_slice(args);
        cmd.extend_from_slice(&["--comment", "--json"]);
        bob.json(&cmd)
    };
    let uploaded = attachment(&["upload", &inline_id, file.to_str().unwrap()]);
    let asset_id = uploaded["id"].as_i64().unwrap().to_string();
    assert_eq!(attachment(&["list", &inline_id])[0]["id"], uploaded["id"]);
    assert_eq!(
        attachment(&["view", &inline_id, &asset_id])["name"],
        "evidence.txt"
    );
    attachment(&[
        "download",
        &inline_id,
        &asset_id,
        "--output",
        copy.to_str().unwrap(),
    ]);
    assert_eq!(std::fs::read(copy).unwrap(), b"review evidence");
    assert_eq!(
        attachment(&["delete", &inline_id, &asset_id, "--yes"])["deleted"],
        true
    );
    assert_eq!(attachment(&["list", &inline_id]), json!([]));
    // Alice edits her own latest general comment, not Bob's newer one.
    let edited = alice.json(&[
        "-R",
        &repo,
        "pr",
        "comment",
        &number.to_string(),
        "--edit-last",
        "-b",
        "alice edited",
        "--json",
    ]);
    assert_eq!(edited["id"], alice_comment_id);
    assert_eq!(edited["body"], "alice edited");
    // Charlie has no general comment: --edit-last must refuse and not touch others.
    let (code, _, stderr) = charlie.run(&[
        "-R",
        &repo,
        "pr",
        "comment",
        &number.to_string(),
        "--edit-last",
        "-b",
        "hijack",
    ]);
    assert_eq!(code, 8, "no own comment: {stderr}");
    assert!(stderr.contains("another user"), "{stderr}");
    let hijack = api_status(
        &bob,
        Method::PATCH,
        &format!("repos/{repo}/pulls/{number}/reviews/{alice_comment_id}"),
        Some(json!({"body": "hijack"})),
    )
    .await;
    assert_eq!(hijack, 403);
    let thread_edit = api_status(
        &bob,
        Method::PATCH,
        &format!("repos/{repo}/pulls/{number}/reviews/{inline_review_id}"),
        Some(json!({"body": "not a general comment"})),
    )
    .await;
    assert_eq!(thread_edit, 409);
    let reviews = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{number}/reviews"),
        None,
    )
    .await;
    let bob_still = reviews
        .as_array()
        .unwrap()
        .iter()
        .find(|review| review["id"].as_i64() == Some(bob_comment_id))
        .unwrap();
    assert_eq!(bob_still["body"], "bob comment");

    // create-if-none creates only when no general comment exists.
    let (_tmp2, dir2) = temp_dir();
    clone_repo(&alice, &alice.name, &name, &dir2);
    commit_on_branch(&dir2, "second", "b.txt", "two\n", "add b", &alice.pat);
    let pr2 = create_pr(&alice, &repo, "second", "main", "Second PR").await;
    // Only an inline thread exists on PR 2.
    let _ = bob.json(&[
        "-R",
        &repo,
        "pr",
        "comment",
        &pr2.to_string(),
        "--path",
        "b.txt",
        "--line",
        "1",
        "-b",
        "thread only",
        "--json",
    ]);
    let created_comment = alice.json(&[
        "-R",
        &repo,
        "pr",
        "comment",
        &pr2.to_string(),
        "--create-if-none",
        "-b",
        "general comment",
        "--json",
    ]);
    assert_eq!(created_comment["body"], "general comment");
    let skipped = alice.json(&[
        "-R",
        &repo,
        "pr",
        "comment",
        &pr2.to_string(),
        "--create-if-none",
        "-b",
        "again",
        "--json",
    ]);
    assert_eq!(skipped["created"], false);
    assert_eq!(skipped["skipped"], true);
    // delete-last requires confirmation; --yes deletes and reports the id.
    let (code, _, _) = alice.run(&[
        "-R",
        &repo,
        "pr",
        "comment",
        &pr2.to_string(),
        "--delete-last",
    ]);
    assert_eq!(code, 2, "non-interactive delete needs --yes");
    let deleted = alice.json(&[
        "-R",
        &repo,
        "pr",
        "comment",
        &pr2.to_string(),
        "--delete-last",
        "--yes",
        "--json",
    ]);
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["id"], created_comment["id"]);

    // Authenticated OpenAPI lists the new endpoints.
    let openapi_out = StdCommand::new("curl")
        .args([
            "-fsS",
            "-H",
            &format!("Authorization: Bearer {}", alice.pat),
            &format!("{}/api-docs/openapi.json", e2e_url()),
        ])
        .output()
        .expect("curl");
    assert!(
        openapi_out.status.success(),
        "openapi request failed: {}",
        String::from_utf8_lossy(&openapi_out.stderr)
    );
    let openapi: Value = serde_json::from_slice(&openapi_out.stdout).unwrap();
    for path in [
        "/repos/{owner}/{name}/pulls/{number}/labels",
        "/repos/{owner}/{name}/pulls/{number}/assignees",
        "/repos/{owner}/{name}/pulls/{number}/labels/{label}",
        "/repos/{owner}/{name}/pulls/{number}/assignees/{username}",
    ] {
        assert!(
            openapi["paths"].get(path).is_some(),
            "openapi missing {path}"
        );
    }
}

// ── 2. list filters, pagination, fork and same-name branch ──────────────

#[tokio::test]
#[ignore = "needs a live IronForge with P1 A server changes"]
async fn pr_list_filters_pagination_fork_and_same_name_branch() {
    let alice = register("list-a").await;
    let bob = register("list-b").await;
    let name = run_id("list-repo");
    let repo = create_repo(&alice, &name, false).await;
    let (_tmp, dir) = temp_dir();
    clone_repo(&alice, &alice.name, &name, &dir);
    // Alice's branch and the fork's branch share the same name.
    commit_on_branch(
        &dir,
        "feature",
        "a.txt",
        "alice\n",
        "alice feature",
        &alice.pat,
    );
    for index in 0..4 {
        let branch = format!("extra-{index}");
        git(&dir, &["checkout", "-q", "main"], &alice.pat);
        commit_on_branch(
            &dir,
            &branch,
            &format!("e{index}.txt"),
            &format!("extra {index}\n"),
            "extra",
            &alice.pat,
        );
    }
    for label in ["bug", "ui"] {
        api(
            &alice,
            Method::POST,
            &format!("repos/{repo}/labels"),
            Some(json!({"name": label, "color": "00ff00"})),
        )
        .await;
    }
    let pr1 = create_pr(&alice, &repo, "feature", "main", "Alice feature").await;
    let label_add = api(
        &alice,
        Method::POST,
        &format!("repos/{repo}/pulls/{pr1}/labels"),
        Some(json!({"labels": ["bug", "ui"]})),
    )
    .await;
    assert_eq!(label_add["labels"], json!(["bug", "ui"]));
    let assign = api(
        &alice,
        Method::POST,
        &format!("repos/{repo}/pulls/{pr1}/assignees"),
        Some(json!({"assignees": [alice.name]})),
    )
    .await;
    assert_eq!(assign["assignees"], json!([alice.name]));

    // Bob forks and pushes a branch with the same name `feature`.
    let fork = api(&bob, Method::POST, &format!("repos/{repo}/fork"), None).await;
    assert_eq!(fork["name"], name, "fork: {fork}");
    let (_tmp_fork, fork_dir) = temp_dir();
    clone_repo(&bob, &bob.name, &name, &fork_dir);
    // The fork copied Alice's `feature`; replace it with Bob's own branch of
    // the same name to test cross-repository same-name branch handling.
    git(
        &fork_dir,
        &["push", "-q", "origin", "--delete", "feature"],
        &bob.pat,
    );
    commit_on_branch(
        &fork_dir,
        "feature",
        "fork.txt",
        "bob fork\n",
        "bob feature",
        &bob.pat,
    );
    let pr2 = bob.json(&[
        "-R",
        &repo,
        "pr",
        "create",
        "--head",
        &format!("{}:feature", bob.name),
        "--base",
        "main",
        "-t",
        "Bob fork feature",
        "--label",
        "bug",
        "--assignee",
        &bob.name,
        "--json",
    ])["number"]
        .as_i64()
        .unwrap();
    // Two more same-repo PRs for pagination.
    for index in 0..4 {
        let branch = format!("extra-{index}");
        let _ = create_pr(&alice, &repo, &branch, "main", &format!("Extra {index}")).await;
    }

    // Same-name branch selector picks the same-repo PR, not the fork PR.
    let viewed = alice.json(&["-R", &repo, "pr", "view", "feature", "--json"]);
    assert_eq!(viewed["number"], pr1);
    let fork_view = alice.json(&["-R", &repo, "pr", "view", &pr2.to_string(), "--json"]);
    assert_eq!(fork_view["head_repo_owner"], bob.name);
    assert_eq!(fork_view["head_repo_name"], name);

    // Fork provenance in commits and timeline.
    let commits = alice.json(&["-R", &repo, "pr", "commits", &pr2.to_string(), "--json"]);
    assert_eq!(commits.as_array().unwrap().len(), 1);
    let human_commits = alice.ok(&["-R", &repo, "pr", "commits", &pr2.to_string()]);
    assert!(
        human_commits.contains(&format!("fork {}/{}", bob.name, name)),
        "{human_commits}"
    );
    let timeline = alice.json(&["-R", &repo, "pr", "timeline", &pr2.to_string(), "--json"]);
    let opened = timeline
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "pull_request_opened")
        .unwrap();
    assert_eq!(opened["metadata"]["is_fork"], true);
    assert_eq!(opened["metadata"]["head_repo_owner"], bob.name);
    assert_eq!(opened["metadata"]["head_repo_name"], name);
    let limited = alice.json(&[
        "-R",
        &repo,
        "pr",
        "timeline",
        &pr2.to_string(),
        "--limit",
        "1",
        "--json",
    ]);
    assert_eq!(limited.as_array().unwrap().len(), 1);

    // Server-side filters before pagination: page 1 and page 2 split the
    // filtered set and keep the filtered total.
    let page1 = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls?state=open&label=bug&per_page=1&page=1"),
        None,
    )
    .await;
    let page2 = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls?state=open&label=bug&per_page=1&page=2"),
        None,
    )
    .await;
    assert_eq!(page1["pagination"]["total"], 2);
    assert_eq!(page2["pagination"]["total"], 2);
    assert_ne!(
        page1["data"][0]["number"].as_i64().unwrap(),
        page2["data"][0]["number"].as_i64().unwrap()
    );
    for page in [&page1, &page2] {
        assert!(page["applied_filters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|key| key == "label"));
    }
    // Combined filters: assignee + label + search + base/head + draft.
    let filtered = alice.json(&[
        "-R",
        &repo,
        "pr",
        "list",
        "--author",
        &bob.name,
        "--base",
        "main",
        "--head",
        "feature",
        "--label",
        "bug",
        "--search",
        "FORK",
        "--assignee",
        &bob.name,
        "--json",
    ]);
    let numbers: Vec<i64> = filtered
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["number"].as_i64().unwrap())
        .collect();
    assert_eq!(numbers, vec![pr2]);
    // CLI limit applied after filtering: asking for 1 still finds the match
    // on a later page of the unfiltered listing.
    let limited = alice.json(&[
        "-R",
        &repo,
        "pr",
        "list",
        "--label",
        "bug",
        "--assignee",
        &bob.name,
        "--limit",
        "1",
        "--json",
    ]);
    assert_eq!(limited.as_array().unwrap().len(), 1);
    assert_eq!(limited[0]["number"], pr2);
    // Draft filter with no draft PR returns nothing.
    let drafts = alice.json(&["-R", &repo, "pr", "list", "--draft", "--json"]);
    assert_eq!(drafts.as_array().unwrap().len(), 0);
}

// ── 3. stale head, bound auto-merge/queue, merge conflicts, permissions ──

#[tokio::test]
#[ignore = "needs a live IronForge with P1 A server changes"]
async fn pr_bound_auto_merge_queue_stale_head_conflict_and_permissions() {
    let alice = register("bind-a").await;
    let bob = register("bind-b").await;
    let name = run_id("bind-repo");
    let repo = create_repo(&alice, &name, false).await;
    let (_tmp, dir) = temp_dir();
    clone_repo(&alice, &alice.name, &name, &dir);
    commit_on_branch(&dir, "feature", "a.txt", "one\n", "add a", &alice.pat);
    let pr = create_pr(&alice, &repo, "feature", "main", "Bound PR").await;
    let head_a = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{pr}"),
        None,
    )
    .await["head_sha"]
        .as_str()
        .unwrap()
        .to_string();
    // Push a new commit, then try to merge the stale reviewed head.
    commit_on_branch(
        &dir,
        "feature",
        "b.txt",
        "two\n",
        "second commit",
        &alice.pat,
    );
    let main_before = git(
        &dir,
        &["ls-remote", "origin", "refs/heads/main"],
        &alice.pat,
    );
    let stale = alice.run(&[
        "-R",
        &repo,
        "pr",
        "merge",
        &pr.to_string(),
        "--merge",
        "--expected-head",
        &head_a,
    ]);
    assert_ne!(stale.0, 0, "stale head must be refused: {}", stale.1);
    assert!(
        stale.2.contains("moved") || stale.2.contains("expected"),
        "{}",
        stale.2
    );
    assert_eq!(
        git(
            &dir,
            &["ls-remote", "origin", "refs/heads/main"],
            &alice.pat
        ),
        main_before,
        "stale merge must not move main"
    );
    // Direct merge with the current head succeeds.
    let current_head = git(&dir, &["rev-parse", "feature"], &alice.pat);
    let merged = api_status(
        &alice,
        Method::POST,
        &format!("repos/{repo}/pulls/{pr}/merge"),
        Some(json!({"strategy": "merge", "expected_head_sha": current_head})),
    )
    .await;
    assert_eq!(merged, 200, "direct merge with current head");

    // New PR for bound auto-merge: protection keeps it pending.
    git(&dir, &["checkout", "-q", "main"], &alice.pat);
    git(
        &dir,
        &["pull", "-q", "--ff-only", "origin", "main"],
        &alice.pat,
    );
    commit_on_branch(&dir, "auto", "auto.txt", "auto\n", "auto", &alice.pat);
    let auto_pr = create_pr(&alice, &repo, "auto", "main", "Auto PR").await;
    let auto_head = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{auto_pr}"),
        None,
    )
    .await["head_sha"]
        .as_str()
        .unwrap()
        .to_string();
    let protected = api(
        &alice,
        Method::POST,
        &format!("repos/{repo}/branches/protection"),
        Some(json!({
            "branch_name": "main",
            "require_pr": true,
            "require_approval": true,
            "required_approvals": 1
        })),
    )
    .await;
    assert!(protected["id"].as_i64().is_some(), "protect: {protected}");
    let requested = api(
        &alice,
        Method::POST,
        &format!("repos/{repo}/pulls/{auto_pr}/reviewers"),
        Some(json!({"username": bob.name})),
    )
    .await;
    assert_eq!(requested["username"], bob.name);
    // Wrong bound head is refused with REF_ADVANCED.
    let stale = alice.run(&[
        "-R",
        &repo,
        "pr",
        "merge",
        &auto_pr.to_string(),
        "--auto",
        "--expected-head",
        &"0".repeat(40),
    ]);
    assert_eq!(stale.0, 1, "stale expected head: {}", stale.2);
    assert!(
        stale.2.contains("moved") || stale.2.contains("expected"),
        "{}",
        stale.2
    );
    // Bind auto-merge to the current head; protection keeps it pending.
    let enabled = alice.json(&[
        "-R",
        &repo,
        "pr",
        "merge",
        &auto_pr.to_string(),
        "--auto",
        "--squash",
        "--expected-head",
        &auto_head,
        "--json",
    ]);
    assert_eq!(enabled["expected_head_sha"], auto_head);
    assert_ne!(enabled["status"], "merged");
    let row = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{auto_pr}"),
        None,
    )
    .await;
    assert_eq!(row["auto_merge_enabled"], true);
    assert_eq!(row["auto_merge_expected_head_sha"], auto_head);
    // Push a new commit after binding, then approve: the approval triggers
    // auto-merge evaluation, which cancels instead of merging the new head.
    git(&dir, &["checkout", "-q", "auto"], &alice.pat);
    commit_on_branch(&dir, "auto", "auto2.txt", "two\n", "auto 2", &alice.pat);
    let main_before = git(
        &dir,
        &["ls-remote", "origin", "refs/heads/main"],
        &alice.pat,
    );
    let approve = api(
        &bob,
        Method::POST,
        &format!("repos/{repo}/pulls/{auto_pr}/reviews"),
        Some(json!({"action": "approve", "body": "approved"})),
    )
    .await;
    assert_eq!(approve["action"], "approve", "approve: {approve}");
    let row = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{auto_pr}"),
        None,
    )
    .await;
    assert_eq!(row["state"], "open");
    assert_eq!(row["auto_merge_enabled"], false);
    assert!(row["auto_merge_expected_head_sha"].is_null());
    let main_after = git(
        &dir,
        &["ls-remote", "origin", "refs/heads/main"],
        &alice.pat,
    );
    assert_eq!(
        main_before, main_after,
        "main must not move on bound cancel"
    );
    let timeline = alice.json(&[
        "-R",
        &repo,
        "pr",
        "timeline",
        &auto_pr.to_string(),
        "--json",
    ]);
    assert!(timeline
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["kind"] == "auto_merge_canceled"));

    // Bound merge queue: enqueue while protection waits, push, then process
    // via approval; the entry fails with a reason and main stays put.
    git(&dir, &["checkout", "-q", "main"], &alice.pat);
    git(
        &dir,
        &["pull", "-q", "--ff-only", "origin", "main"],
        &alice.pat,
    );
    commit_on_branch(&dir, "queue", "queue.txt", "queue\n", "queue", &alice.pat);
    let queue_pr = create_pr(&alice, &repo, "queue", "main", "Queue PR").await;
    let queue_head = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{queue_pr}"),
        None,
    )
    .await["head_sha"]
        .as_str()
        .unwrap()
        .to_string();
    let queued = alice.json(&[
        "-R",
        &repo,
        "pr",
        "queue",
        "add",
        &queue_pr.to_string(),
        "--merge",
        "--expected-head",
        &queue_head,
        "--json",
    ]);
    assert_eq!(queued["entry"]["expected_head_sha"], queue_head);
    git(&dir, &["checkout", "-q", "queue"], &alice.pat);
    commit_on_branch(
        &dir,
        "queue",
        "queue2.txt",
        "queue2\n",
        "queue 2",
        &alice.pat,
    );
    let main_before = git(
        &dir,
        &["ls-remote", "origin", "refs/heads/main"],
        &alice.pat,
    );
    // Request bob as reviewer and approve, triggering queue processing.
    let _ = api(
        &alice,
        Method::POST,
        &format!("repos/{repo}/pulls/{queue_pr}/reviewers"),
        Some(json!({"username": bob.name})),
    )
    .await;
    let approve = api(
        &bob,
        Method::POST,
        &format!("repos/{repo}/pulls/{queue_pr}/reviews"),
        Some(json!({"action": "approve", "body": "approved"})),
    )
    .await;
    assert_eq!(approve["action"], "approve");
    let queue = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/merge-queue"),
        None,
    )
    .await;
    assert_eq!(
        queue.as_array().unwrap().len(),
        0,
        "failed entry leaves queue: {queue}"
    );
    let timeline = alice.json(&[
        "-R",
        &repo,
        "pr",
        "timeline",
        &queue_pr.to_string(),
        "--json",
    ]);
    let failed = timeline
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "merge_queue_failed")
        .expect("merge_queue_failed event");
    let body = failed["body"].as_str().unwrap_or("");
    assert!(
        body.contains(&queue_head) && body.contains("now") && body.contains("nothing was merged"),
        "failure reason: {body}"
    );
    let main_after = git(
        &dir,
        &["ls-remote", "origin", "refs/heads/main"],
        &alice.pat,
    );
    assert_eq!(
        main_before, main_after,
        "main must not move when bound queue entry fails"
    );

    // Merge conflict on a direct merge: remove the protection rule first so
    // the merge reaches the conflict check.
    let protection_id = protected["id"].as_i64().unwrap();
    let removed_rule = api_status(
        &alice,
        Method::DELETE,
        &format!("repos/{repo}/branches/protection/{protection_id}"),
        None,
    )
    .await;
    assert!(
        removed_rule == 200 || removed_rule == 204,
        "remove protection: {removed_rule}"
    );
    git(&dir, &["checkout", "-q", "main"], &alice.pat);
    git(
        &dir,
        &["pull", "-q", "--ff-only", "origin", "main"],
        &alice.pat,
    );
    commit_on_branch(
        &dir,
        "conflict",
        "c.txt",
        "branch\n",
        "branch conflict",
        &alice.pat,
    );
    let conflict_pr = create_pr(&alice, &repo, "conflict", "main", "Conflict PR").await;
    commit_on_branch(&dir, "main", "c.txt", "main\n", "main conflict", &alice.pat);
    let head = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{conflict_pr}"),
        None,
    )
    .await["head_sha"]
        .as_str()
        .unwrap()
        .to_string();
    let conflict = alice.run(&[
        "-R",
        &repo,
        "pr",
        "merge",
        &conflict_pr.to_string(),
        "--merge",
        "--expected-head",
        &head,
    ]);
    assert_ne!(conflict.0, 0, "conflict must fail: {}", conflict.1);
    let row = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{conflict_pr}"),
        None,
    )
    .await;
    assert_eq!(row["state"], "open");

    // Permission revocation: add Bob as writer, he can edit labels; remove
    // him, the same call is forbidden.
    let _ = api(
        &alice,
        Method::POST,
        &format!("repos/{repo}/labels"),
        Some(json!({"name": "bug", "color": "ff0000"})),
    )
    .await;
    let added = api(
        &alice,
        Method::POST,
        &format!("repos/{repo}/collaborators"),
        Some(json!({"username": bob.name, "permission": "write"})),
    )
    .await;
    assert!(added["id"].as_i64().is_some(), "add collaborator: {added}");
    let bob_id = added["user_id"]
        .as_i64()
        .or_else(|| added["id"].as_i64())
        .unwrap();
    let allowed = api_status(
        &bob,
        Method::POST,
        &format!("repos/{repo}/pulls/{conflict_pr}/labels"),
        Some(json!({"labels": ["bug"]})),
    )
    .await;
    assert_eq!(allowed, 200, "writer collaborator may edit labels");
    let removed = api_status(
        &alice,
        Method::DELETE,
        &format!("repos/{repo}/collaborators/{bob_id}"),
        None,
    )
    .await;
    assert!(
        removed == 200 || removed == 204,
        "remove collaborator: {removed}"
    );
    let revoked = api_status(
        &bob,
        Method::POST,
        &format!("repos/{repo}/pulls/{conflict_pr}/labels"),
        Some(json!({"labels": ["bug"]})),
    )
    .await;
    assert_eq!(revoked, 403, "permission revocation must take effect");

    // Archived repository refuses metadata writes.
    let archived = api_status(&alice, Method::POST, &format!("repos/{repo}/archive"), None).await;
    assert!(archived == 200, "archive: {archived}");
    let denied = api_status(
        &alice,
        Method::POST,
        &format!("repos/{repo}/pulls/{conflict_pr}/labels"),
        Some(json!({"labels": ["bug"]})),
    )
    .await;
    assert_eq!(denied, 403, "archived repository must refuse writes");
}

// ── 4. revert: merge vs squash vs rebase and conflicts ──────────────────

#[tokio::test]
#[ignore = "needs a live IronForge with P1 A server changes"]
async fn pr_revert_merge_squash_rebase_and_conflict() {
    let alice = register("rev-a").await;
    let name = run_id("rev-repo");
    let repo = create_repo(&alice, &name, false).await;
    let (_tmp, dir) = temp_dir();
    clone_repo(&alice, &alice.name, &name, &dir);

    // Normal merge PR: requires --mainline and reverts on a new branch.
    commit_on_branch(
        &dir,
        "merge-pr",
        "m.txt",
        "merge change\n",
        "merge change",
        &alice.pat,
    );
    let merge_pr = create_pr(&alice, &repo, "merge-pr", "main", "Merge PR").await;
    let merged = api(
        &alice,
        Method::POST,
        &format!("repos/{repo}/pulls/{merge_pr}/merge"),
        Some(json!({"strategy": "merge"})),
    )
    .await;
    assert_eq!(merged["strategy"], "merge", "merge: {merged}");
    let main_after_merge = git(
        &dir,
        &["ls-remote", "origin", "refs/heads/main"],
        &alice.pat,
    );
    let (code, _, stderr) = alice.run(&["-R", &repo, "pr", "revert", &merge_pr.to_string()]);
    assert_eq!(code, 2, "merge revert needs mainline: {stderr}");
    assert!(stderr.contains("--mainline"), "{stderr}");
    let reverted = alice.json(&[
        "-R",
        &repo,
        "pr",
        "revert",
        &merge_pr.to_string(),
        "--mainline",
        "1",
        "--json",
    ]);
    assert_eq!(reverted["ok"], true);
    let revert_branch = reverted["branch"].as_str().unwrap().to_string();
    assert!(revert_branch.starts_with("revert-pr-"), "{revert_branch}");
    assert_eq!(reverted["reverted"].as_array().unwrap().len(), 1);
    assert_eq!(reverted["pull_request"]["head_branch"], revert_branch);
    assert_eq!(reverted["pull_request"]["base_branch"], "main");
    // Base branch did not move: the revert lives only on the new branch/PR.
    assert_eq!(
        git(
            &dir,
            &["ls-remote", "origin", "refs/heads/main"],
            &alice.pat
        ),
        main_after_merge
    );
    let refs = git(
        &dir,
        &[
            "ls-remote",
            "origin",
            &format!("refs/heads/{revert_branch}"),
        ],
        &alice.pat,
    );
    assert!(!refs.is_empty(), "revert branch must exist on the remote");
    // Clone the revert branch and verify the file is back to its previous state.
    let check_dir = alice.home.path().join("check-merge");
    clone_repo(&alice, &alice.name, &name, &check_dir);
    git(
        &check_dir,
        &["fetch", "-q", "origin", &revert_branch],
        &alice.pat,
    );
    git(
        &check_dir,
        &["checkout", "-q", &format!("origin/{revert_branch}")],
        &alice.pat,
    );
    assert!(
        !check_dir.join("m.txt").exists(),
        "revert must undo the file addition"
    );

    // Squash merge PR: reverts without --mainline.
    git(&dir, &["checkout", "-q", "main"], &alice.pat);
    git(
        &dir,
        &["pull", "-q", "--ff-only", "origin", "main"],
        &alice.pat,
    );
    commit_on_branch(
        &dir,
        "squash-pr",
        "s.txt",
        "squash change\n",
        "squash change",
        &alice.pat,
    );
    let squash_pr = create_pr(&alice, &repo, "squash-pr", "main", "Squash PR").await;
    let merged = api(
        &alice,
        Method::POST,
        &format!("repos/{repo}/pulls/{squash_pr}/merge"),
        Some(json!({"strategy": "squash"})),
    )
    .await;
    assert_eq!(merged["strategy"], "squash");
    let squash_revert = alice.json(&[
        "-R",
        &repo,
        "pr",
        "revert",
        &squash_pr.to_string(),
        "--json",
    ]);
    assert_eq!(squash_revert["ok"], true);
    let squash_branch = squash_revert["branch"].as_str().unwrap().to_string();
    assert_ne!(squash_branch, revert_branch);

    // Rebase merge with two commits: ambiguous range is refused, explicit
    // --commit values are reverted in order.
    git(&dir, &["checkout", "-q", "main"], &alice.pat);
    git(
        &dir,
        &["pull", "-q", "--ff-only", "origin", "main"],
        &alice.pat,
    );
    commit_on_branch(
        &dir,
        "rebase-pr",
        "r1.txt",
        "one\n",
        "rebase one",
        &alice.pat,
    );
    commit_on_branch(
        &dir,
        "rebase-pr",
        "r2.txt",
        "two\n",
        "rebase two",
        &alice.pat,
    );
    let rebase_pr = create_pr(&alice, &repo, "rebase-pr", "main", "Rebase PR").await;
    let merged = api(
        &alice,
        Method::POST,
        &format!("repos/{repo}/pulls/{rebase_pr}/merge"),
        Some(json!({"strategy": "rebase"})),
    )
    .await;
    assert_eq!(merged["strategy"], "rebase", "rebase merge: {merged}");
    let (code, _, stderr) = alice.run(&["-R", &repo, "pr", "revert", &rebase_pr.to_string()]);
    assert_eq!(code, 2, "rebase multi-commit needs --commit: {stderr}");
    assert!(
        stderr.contains("--commit") && stderr.contains("2 commits"),
        "{stderr}"
    );
    let rebase_commits = alice.json(&[
        "-R",
        &repo,
        "pr",
        "commits",
        &rebase_pr.to_string(),
        "--json",
    ]);
    let shas: Vec<String> = rebase_commits
        .as_array()
        .unwrap()
        .iter()
        .map(|commit| commit["sha"].as_str().unwrap().to_string())
        .collect();
    // Revert newest first.
    let mut args = vec![
        "-R".to_string(),
        repo.clone(),
        "pr".to_string(),
        "revert".to_string(),
        rebase_pr.to_string(),
        "--json".to_string(),
    ];
    for sha in shas.iter().rev() {
        args.push("--commit".to_string());
        args.push(sha.clone());
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let rebase_revert = alice.json(&arg_refs);
    assert_eq!(rebase_revert["ok"], true);
    assert_eq!(rebase_revert["reverted"].as_array().unwrap().len(), 2);

    // Revert conflict: a later main commit touches the same file, so the
    // preview refuses, removes the temporary branch and creates no PR.
    git(&dir, &["checkout", "-q", "main"], &alice.pat);
    git(
        &dir,
        &["pull", "-q", "--ff-only", "origin", "main"],
        &alice.pat,
    );
    commit_on_branch(
        &dir,
        "conflict-src",
        "c.txt",
        "base\n",
        "base c",
        &alice.pat,
    );
    let conflict_pr = create_pr(&alice, &repo, "conflict-src", "main", "Conflict revert PR").await;
    api(
        &alice,
        Method::POST,
        &format!("repos/{repo}/pulls/{conflict_pr}/merge"),
        Some(json!({"strategy": "squash"})),
    )
    .await;
    git(&dir, &["checkout", "-q", "main"], &alice.pat);
    git(
        &dir,
        &["pull", "-q", "--ff-only", "origin", "main"],
        &alice.pat,
    );
    commit_on_branch(
        &dir,
        "main",
        "c.txt",
        "later\n",
        "later main change",
        &alice.pat,
    );
    let before_prs = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls?state=all&per_page=100"),
        None,
    )
    .await["pagination"]["total"]
        .as_u64()
        .unwrap();
    let (code, _, stderr) = alice.run(&["-R", &repo, "pr", "revert", &conflict_pr.to_string()]);
    assert_ne!(code, 0, "revert conflict must fail: {stderr}");
    assert!(
        stderr.contains("conflict")
            || stderr.contains("CONFLICT")
            || stderr.contains("MERGE_CONFLICT"),
        "{stderr}"
    );
    let refs = git(
        &dir,
        &[
            "ls-remote",
            "origin",
            &format!("refs/heads/revert-pr-{conflict_pr}"),
        ],
        &alice.pat,
    );
    assert!(
        refs.is_empty(),
        "failed preview must remove the revert branch"
    );
    let after_prs = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls?state=all&per_page=100"),
        None,
    )
    .await["pagination"]["total"]
        .as_u64()
        .unwrap();
    assert_eq!(
        before_prs, after_prs,
        "no revert PR may be created on conflict"
    );

    // Dry run previews and leaves no branch or PR behind.
    let dry = alice.json(&[
        "-R",
        &repo,
        "pr",
        "revert",
        &squash_pr.to_string(),
        "--branch",
        "dry-run-revert",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(dry["dry_run"], true);
    let dry_refs = git(
        &dir,
        &["ls-remote", "origin", "refs/heads/dry-run-revert"],
        &alice.pat,
    );
    assert!(dry_refs.is_empty(), "dry run must leave no branch");
}

// ── 5. restricted PAT, agent identity, cross-repo ids ───────────────────

#[tokio::test]
#[ignore = "needs a live IronForge with P1 A server changes"]
async fn pr_restricted_pat_agent_identity_and_cross_repo_ids() {
    let alice = register("pat-a").await;
    let name = run_id("pat-repo");
    let repo = create_repo(&alice, &name, false).await;
    let other = create_repo(&alice, &format!("{name}-other"), false).await;
    let (_tmp, dir) = temp_dir();
    clone_repo(&alice, &alice.name, &name, &dir);
    commit_on_branch(&dir, "feature", "a.txt", "one\n", "add a", &alice.pat);
    let pr = create_pr(&alice, &repo, "feature", "main", "PAT PR").await;
    let general = alice.json(&[
        "-R",
        &repo,
        "pr",
        "comment",
        &pr.to_string(),
        "-b",
        "alice general",
        "--json",
    ]);
    let review_id = general["id"].as_i64().unwrap();

    // Cross-repository comment id: the same review id addressed through the
    // other repository is not found.
    let cross_comment = api_status(
        &alice,
        Method::PATCH,
        &format!("repos/{other}/pulls/{pr}/reviews/{review_id}"),
        Some(json!({"body": "wrong repo"})),
    )
    .await;
    assert_eq!(
        cross_comment, 404,
        "comment id must be scoped to its repository"
    );

    // Repository-limited PAT: allowed on its repo, refused elsewhere.
    let limited: Value = serde_json::from_slice(
        &alice
            .client
            .raw(
                Method::POST,
                "users/tokens",
                Some(&json!({
                    "name": format!("{}-limited", run_id("pat")),
                    "scopes": "repo",
                    "repos": [repo]
                })),
            )
            .await
            .expect("create limited PAT"),
    )
    .unwrap();
    let limited_pat = limited["token"].as_str().unwrap();
    let limited_client = pat_client(limited_pat);
    let allowed = limited_client
        .raw(Method::GET, &format!("repos/{repo}/pulls/{pr}"), None)
        .await;
    assert!(allowed.is_ok(), "limited PAT reads its repo");
    let refused = limited_client
        .raw(Method::GET, &format!("repos/{other}/pulls"), None)
        .await;
    assert_eq!(
        refused.err().and_then(|error| error.status()),
        Some(403),
        "limited PAT must not read other repositories"
    );

    // Agent identity: an agent can comment on a public repo, but cannot edit
    // or delete someone else's comment.
    let agent = api(
        &alice,
        Method::POST,
        "agents",
        Some(json!({"name": format!("bot{}", &name[..8.min(name.len())])})),
    )
    .await;
    let agent_username = agent["username"]
        .as_str()
        .expect("agent username")
        .to_string();
    let agent_token: Value = serde_json::from_slice(
        &alice
            .client
            .raw(
                Method::POST,
                &format!("agents/{agent_username}/tokens"),
                Some(&json!({"name": "agent-pat", "scopes": "repo"})),
            )
            .await
            .expect("agent token"),
    )
    .unwrap();
    let agent_pat = agent_token["token"]
        .as_str()
        .expect("agent pat")
        .to_string();
    let agent_user = User {
        name: agent_username.clone(),
        pat: agent_pat,
        home: TempDir::new().unwrap(),
        client: pat_client(agent_token["token"].as_str().unwrap()),
    };
    let agent_comment = agent_user.json(&[
        "-R",
        &repo,
        "pr",
        "comment",
        &pr.to_string(),
        "-b",
        "agent comment",
        "--json",
    ]);
    assert_eq!(agent_comment["body"], "agent comment");
    let hijack = api_status(
        &agent_user,
        Method::PATCH,
        &format!("repos/{repo}/pulls/{pr}/reviews/{review_id}"),
        Some(json!({"body": "agent edit"})),
    )
    .await;
    assert_eq!(hijack, 403, "agent cannot edit another author's comment");
    let author_ref = api(
        &alice,
        Method::GET,
        &format!("repos/{repo}/pulls/{pr}"),
        None,
    )
    .await;
    assert!(author_ref["author_ref"].is_object() || author_ref["author_ref"].is_null());
}
