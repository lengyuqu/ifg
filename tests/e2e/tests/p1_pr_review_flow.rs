//! Real Git and REST round trips against an isolated IronForge build.

use assert_cmd::Command;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

fn url() -> String {
    std::env::var("IFG_E2E_URL").expect("isolated IFG_E2E_URL")
}

fn client(token: Option<&str>) -> Client {
    let mut builder = Client::builder(url()).timeout(Duration::from_secs(25));
    if let Some(token) = token {
        builder = builder.token(Secret::new(token.to_string()));
    }
    builder.build().unwrap()
}

async fn api(client: &Client, method: Method, route: &str, body: Option<Value>) -> Value {
    let bytes = client
        .raw(method, route, body.as_ref())
        .await
        .unwrap_or_else(|err| panic!("{route}: {err}"));
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

struct User {
    name: String,
    session: Client,
    pat: String,
    config: TempDir,
}

impl User {
    async fn register(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 100_000_000_000;
        let name = format!("review-{label}-{nonce}");
        let registered = api(
            &client(None),
            Method::POST,
            "users/register",
            Some(json!({
                "username": name,
                "email": format!("{name}@ifg.invalid"),
                "password": "Zq7!ReviewFlow-E2E",
            })),
        )
        .await;
        let session = client(Some(registered["token"].as_str().unwrap()));
        let pat = api(
            &session,
            Method::POST,
            "users/tokens",
            Some(json!({
                "name":"review-flow", "scopes":"repo,user"
            })),
        )
        .await;
        let capabilities = api(&session, Method::GET, "collaboration/capabilities", None).await;
        let commit = std::env::var("IFG_E2E_BUILD_COMMIT").expect("exact build commit required");
        assert_eq!(capabilities["build_commit"], commit);
        assert_eq!(capabilities["build_dirty"], false);
        eprintln!("IronForge build_commit={commit} build_dirty=false");
        Self {
            name,
            session,
            pat: pat["token"].as_str().unwrap().to_string(),
            config: TempDir::new().unwrap(),
        }
    }

    fn cmd(&self, work: &Path, repo: &str) -> Command {
        let mut cmd =
            Command::new(std::env::var_os("CARGO_BIN_EXE_ifg").expect("compiled ifg binary"));
        cmd.current_dir(work)
            .env("IRONFORGE_URL", url())
            .env("IRONFORGE_PAT", &self.pat)
            .env("IRONFORGE_CONFIG_DIR", self.config.path())
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.config.path().join("gitconfig"))
            .timeout(Duration::from_secs(60))
            .args(["--no-input", "-R", repo, "pr"]);
        cmd
    }

    async fn repo(&self, name: &str) -> String {
        api(
            &self.session,
            Method::POST,
            "repos",
            Some(json!({
                "name":name, "is_private":false, "auto_init":true,
            })),
        )
        .await;
        format!("{}/{name}", self.name)
    }

    fn git(&self, work: &Path, args: &[&str]) -> String {
        let result = std::process::Command::new("git")
            .current_dir(work)
            .args(args)
            .envs([
                ("GIT_AUTHOR_NAME", "Review Flow"),
                ("GIT_AUTHOR_EMAIL", "review@ifg.invalid"),
                ("GIT_COMMITTER_NAME", "Review Flow"),
                ("GIT_COMMITTER_EMAIL", "review@ifg.invalid"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_CONFIG_COUNT", "1"),
            ])
            .env("GIT_CONFIG_GLOBAL", self.config.path().join("gitconfig"))
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", url()),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.pat),
            )
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout)
            .unwrap()
            .trim_end_matches('\n')
            .to_string()
    }

    fn clone_repo(&self, repo: &str) -> TempDir {
        let work = TempDir::new().unwrap();
        self.git(
            work.path(),
            &["clone", "-q", &format!("{}/git/{repo}.git", url()), "."],
        );
        work
    }

    fn write(&self, work: &Path, file: &str, content: &str, message: &str) {
        std::fs::write(work.join(file), content).unwrap();
        self.git(work, &["add", "--", file]);
        self.git(work, &["commit", "-m", message]);
    }

    fn tip(&self, dir: &Path, branch: &str) -> String {
        self.git(dir, &["fetch", "origin", branch]);
        self.git(dir, &["rev-parse", "FETCH_HEAD"])
    }
}

fn result(cmd: &mut Command) -> Value {
    let output = cmd.assert().success();
    serde_json::from_slice(&output.get_output().stdout).unwrap()
}

fn number(pr: &Value) -> String {
    pr["number"].as_i64().expect("PR number").to_string()
}

#[tokio::test]
#[ignore = "requires the isolated P1 review-flow IronForge image"]
async fn reviewers_fill_diff_and_custom_commit_messages() {
    let owner = User::register("alice").await;
    let reviewer = User::register("bob").await;
    let repo = owner.repo("reviews").await;
    let clone = owner.clone_repo(&repo);
    let work = clone.path();
    owner.write(
        work,
        "old name 中.txt",
        "unchanged rename\n",
        "rename template",
    );
    owner.write(work, "deleted 中.txt", "delete only\n", "delete template");
    owner.git(work, &["push", "origin", "main"]);
    let base = owner.git(work, &["rev-parse", "HEAD"]);

    owner.git(work, &["switch", "-c", "feature"]);
    owner.git(work, &["mv", "old name 中.txt", "new name 中.txt"]);
    owner.git(work, &["rm", "deleted 中.txt"]);
    owner.git(
        work,
        &[
            "commit",
            "-m",
            "First change",
            "-m",
            "First paragraph\n\nSecond paragraph",
        ],
    );
    std::fs::write(work.join("artifact.bin"), [0u8, 255, 0]).unwrap();
    owner.git(work, &["add", "artifact.bin"]);
    owner.git(work, &["commit", "-m", "Add binary"]);
    owner.git(work, &["push", "origin", "feature"]);
    let head = owner.git(work, &["rev-parse", "HEAD"]);
    let pr = result(owner.cmd(work, &repo).args([
        "create",
        "--base",
        "main",
        "--head",
        "feature",
        "--fill-first",
        "--title",
        "Explicit title",
        "--draft",
        "--json",
    ]));
    let id = number(&pr);
    assert_eq!(pr["title"], "Explicit title");
    assert_eq!(pr["body"], "First paragraph\n\nSecond paragraph");

    // Recovery-aware attachment handling must preserve the review and
    // ready-state updates in the same pr edit result.
    let evidence = owner.config.path().join("change.txt");
    std::fs::write(&evidence, b"review context").unwrap();
    let edited = result(owner.cmd(work, &repo).args([
        "edit",
        &id,
        "--add-reviewer",
        &reviewer.name,
        "--add-reviewer",
        &reviewer.name,
        "--ready",
        "--attach",
        evidence.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(edited["requested_reviewers"].as_array().unwrap().len(), 1);
    assert_eq!(edited["is_draft"], false);
    assert_eq!(edited["attachments"].as_array().unwrap().len(), 1);
    let assets = api(
        &owner.session,
        Method::GET,
        &format!("repos/{repo}/pulls/{id}/assets"),
        None,
    )
    .await;
    assert_eq!(assets[0]["id"], edited["attachments"][0]["id"]);
    let edited = result(owner.cmd(work, &repo).args([
        "edit",
        &id,
        "--remove-reviewer",
        &reviewer.name,
        "--json",
    ]));
    assert_eq!(edited["requested_reviewers"], json!([]));

    let diff = owner
        .cmd(work, &repo)
        .args([
            "diff",
            &id,
            "--name-only",
            "--exclude",
            "old name *",
            "--exclude",
            "*.bin",
        ])
        .assert()
        .success();
    assert_eq!(diff.get_output().stdout, "deleted 中.txt\n".as_bytes());
    let diff = owner
        .cmd(work, &repo)
        .args(["diff", &id, "--patch", "--exclude", "*.bin"])
        .assert()
        .success();
    let patch = clone.path().join("partial.diff");
    std::fs::write(&patch, &diff.get_output().stdout).unwrap();
    owner.git(work, &["switch", "main"]);
    owner.git(work, &["apply", "--check", patch.to_str().unwrap()]);
    owner
        .cmd(work, &repo)
        .args(["diff", &id, "--patch"])
        .assert()
        .failure();

    let merged = result(
        owner
            .cmd(work, &repo)
            .args([
                "merge",
                &id,
                "--expected-head",
                &head,
                "--subject",
                "Merge subject",
                "--body-file",
                "-",
                "--json",
            ])
            .write_stdin("First line\n\nLast line\n"),
    );
    let sha = owner.tip(work, "main");
    assert_eq!(merged["merge_commit_sha"], sha);
    assert_eq!(
        owner.git(work, &["show", "-s", "--format=%B", &sha]),
        "Merge subject\n\nFirst line\n\nLast line"
    );
    assert_eq!(
        owner.git(work, &["show", "-s", "--format=%P", &sha]),
        format!("{base} {head}")
    );
    assert_eq!(owner.tip(work, "feature"), head);

    owner.git(work, &["switch", "-c", "squash-example", &sha]);
    owner.write(work, "squashed.txt", "some text\n", "Squash this");
    owner.git(work, &["push", "origin", "squash-example"]);
    let next = result(owner.cmd(work, &repo).args([
        "create",
        "--base",
        "main",
        "--head",
        "squash-example",
        "--fill-verbose",
        "--json",
    ]));
    let next = number(&next);
    result(owner.cmd(work, &repo).args([
        "merge",
        &next,
        "--squash",
        "--subject",
        "Squash subject",
        "--body",
        "Squash body",
        "--json",
    ]));
    let squash = owner.tip(work, "main");
    assert_eq!(
        owner.git(work, &["show", "-s", "--format=%B", &squash]),
        "Squash subject\n\nSquash body"
    );
    assert_eq!(
        owner.git(work, &["show", "-s", "--format=%P", &squash]),
        sha
    );
}

#[tokio::test]
#[ignore = "requires the isolated P1 review-flow IronForge image"]
async fn rebase_fork_updates_only_the_authorized_source() {
    let owner = User::register("base").await;
    let fork = User::register("fork").await;
    let repo = owner.repo("source").await;
    api(
        &fork.session,
        Method::POST,
        &format!("repos/{repo}/fork"),
        None,
    )
    .await;
    let source = format!("{}/source", fork.name);
    let local = owner.clone_repo(&repo);
    let fork_local = fork.clone_repo(&source);
    let work = local.path();
    let fork_work = fork_local.path();
    fork.git(fork_work, &["switch", "-c", "feature"]);
    fork.write(fork_work, "fork.txt", "from fork\n", "Fork message");
    fork.git(fork_work, &["push", "origin", "feature"]);
    let before = fork.tip(fork_work, "feature");
    owner.write(work, "base.txt", "from base\n", "Advance main");
    owner.git(work, &["push", "origin", "main"]);
    let base = owner.tip(work, "main");
    owner.git(
        work,
        &[
            "remote",
            "add",
            "fork",
            &format!("{}/git/{source}.git", url()),
        ],
    );
    // The fork's checkout is already verified against the live source tip.
    // Seed the matching tracking ref locally for the fill test.
    owner.git(
        work,
        &[
            "fetch",
            fork_work.to_str().unwrap(),
            "refs/heads/feature:refs/remotes/fork/feature",
        ],
    );
    let pr = result(owner.cmd(work, &repo).args([
        "create",
        "--head",
        &format!("{}:feature", fork.name),
        "--base",
        "main",
        "--fill-first",
        "--json",
    ]));
    assert_eq!(pr["title"], "Fork message");
    let id = number(&pr);
    let rebase = [
        "update-branch",
        &id,
        "--rebase",
        "--expected-head",
        &before,
        "--json",
    ];
    owner.cmd(work, &repo).args(rebase).assert().code(4);
    assert_eq!(fork.tip(fork_work, "feature"), before);

    api(
        &fork.session,
        Method::POST,
        &format!("repos/{source}/collaborators"),
        Some(json!({"username":owner.name,"permission":"write"})),
    )
    .await;
    let limited = api(
        &owner.session,
        Method::POST,
        "users/tokens",
        Some(json!({
            "name":"base-only", "scopes":"repo", "repos":[repo]
        })),
    )
    .await;
    owner
        .cmd(work, &repo)
        .env("IRONFORGE_PAT", limited["token"].as_str().unwrap())
        .args(rebase)
        .assert()
        .code(4);

    let protection = api(
        &fork.session,
        Method::POST,
        &format!("repos/{source}/branches/protection"),
        Some(json!({"branch_name":"feature","allow_force_push":false})),
    )
    .await;
    owner.cmd(work, &repo).args(rebase).assert().code(4);
    assert_eq!(fork.tip(fork_work, "feature"), before);
    let protection_id = protection["id"].as_i64().unwrap();
    api(
        &fork.session,
        Method::DELETE,
        &format!("repos/{source}/branches/protection/{protection_id}"),
        None,
    )
    .await;
    let fake = "0000000000000000000000000000000000000001";
    let stale = owner
        .session
        .raw(
            Method::POST,
            &format!("repos/{repo}/pulls/{id}/update-branch"),
            Some(&json!({
                "strategy":"rebase", "expected_head_sha":before, "expected_base_sha":fake
            })),
        )
        .await
        .unwrap_err();
    assert_eq!(stale.reason(), Some("BASE_REF_ADVANCED"));
    let preview = result(owner.cmd(work, &repo).args(rebase).arg("--dry-run"));
    assert_eq!(preview["outcome"], "would_update");
    assert_eq!(preview["would_create_commits"], 1);
    assert_eq!(fork.tip(fork_work, "feature"), before);
    let rebased = result(owner.cmd(work, &repo).args(rebase));
    let after = fork.tip(fork_work, "feature");
    assert_eq!(after, rebased["head_sha_after"]);
    assert_ne!(after, before);
    assert_eq!(
        fork.git(fork_work, &["show", "-s", "--format=%P", &after]),
        base
    );
    assert_eq!(
        fork.git(fork_work, &["show", "-s", "--format=%B", &after]),
        "Fork message"
    );
    assert_eq!(owner.tip(work, "main"), base);
    owner.cmd(work, &repo).args(rebase).assert().failure();
    assert_eq!(fork.tip(fork_work, "feature"), after);
}

#[tokio::test]
#[ignore = "requires the isolated P1 review-flow IronForge image"]
async fn source_update_refuses_conflicts_and_preserves_default_merge() {
    let owner = User::register("update").await;
    let repo = owner.repo("update").await;
    let local = owner.clone_repo(&repo);
    let work = local.path();
    let ancestor = owner.tip(work, "main");
    owner.git(work, &["switch", "-c", "conflict"]);
    owner.write(work, "conflict.txt", "feature\n", "Add on feature");
    owner.git(work, &["push", "origin", "conflict"]);
    let conflict = owner.tip(work, "conflict");
    owner.git(work, &["switch", "main"]);
    owner.write(work, "conflict.txt", "base\n", "Add on main");
    owner.git(work, &["push", "origin", "main"]);
    let base = owner.tip(work, "main");

    let conflict_id = number(&result(owner.cmd(work, &repo).args([
        "create", "--head", "conflict", "--base", "main", "--title", "Conflict", "--json",
    ])));
    let response = owner
        .cmd(work, &repo)
        .args([
            "update-branch",
            &conflict_id,
            "--rebase",
            "--expected-head",
            &conflict,
            "--json",
        ])
        .assert()
        .failure();
    let diagnostic = String::from_utf8_lossy(&response.get_output().stderr);
    assert!(diagnostic.contains("MERGE_CONFLICTS"), "{diagnostic}");
    assert_eq!(owner.tip(work, "main"), base);
    assert_eq!(owner.tip(work, "conflict"), conflict);

    owner.git(work, &["switch", "-c", "merge-update", &ancestor]);
    owner.write(work, "different.txt", "source\n", "Nonconflicting commit");
    owner.git(work, &["push", "origin", "merge-update"]);
    let before = owner.tip(work, "merge-update");
    let merge_id = number(&result(owner.cmd(work, &repo).args([
        "create",
        "--head",
        "merge-update",
        "--base",
        "main",
        "--title",
        "Merge update",
        "--json",
    ])));
    let updated = result(owner.cmd(work, &repo).args([
        "update-branch",
        &merge_id,
        "--expected-head",
        &before,
        "--json",
    ]));
    let merged = owner.tip(work, "merge-update");
    assert_eq!(updated["merge_commit_sha"], merged);
    assert_eq!(
        owner.git(work, &["show", "-s", "--format=%P", &merged]),
        format!("{before} {base}")
    );
    assert_eq!(owner.tip(work, "main"), base);
}
