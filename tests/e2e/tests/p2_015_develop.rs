//! Development branches through the exact CLI and real Git transport.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Account {
    name: String,
    id: i64,
    session: Client,
    client: Client,
    pat: String,
}

fn client(url: &str, token: Option<&str>) -> Client {
    let mut builder = Client::builder(url).timeout(Duration::from_secs(15));
    if let Some(token) = token {
        builder = builder.token(Secret::new(token));
    }
    builder.build().unwrap()
}

impl Account {
    async fn register(url: &str, tag: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 1_000_000_000;
        let name = format!("dev-{tag}-{nonce}");
        let registered: Value = client(url, None)
            .send(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username": name,
                    "email": format!("{name}@e2e.invalid"),
                    "password": format!("Disposable-Dev!{nonce}")
                })),
            )
            .await
            .unwrap();
        let session = client(url, registered["token"].as_str());
        let id = session.users().me().await.unwrap().id;
        let pat = token(&session, json!({"name":"develop-e2e","scopes":"repo,user"})).await;
        Self {
            name,
            id,
            session,
            client: client(url, Some(&pat)),
            pat,
        }
    }

    async fn repo(&self, name: &str, base: &str) -> String {
        api(
            &self.client,
            Method::POST,
            "repos",
            Some(json!({
                "name":name,"auto_init":true,"default_branch":base,"is_private":true
            })),
        )
        .await;
        format!("{}/{name}", self.name)
    }

    async fn grant(&self, repo: &str, member: &Account, permission: &str) {
        api(
            &self.client,
            Method::POST,
            &format!("repos/{repo}/collaborators"),
            Some(json!({"username":member.name,"permission":permission})),
        )
        .await;
    }

    async fn heads(&self, repo: &str) -> Value {
        api(
            &self.client,
            Method::GET,
            &format!("repos/{repo}/branches"),
            None,
        )
        .await
    }
}

async fn token(session: &Client, options: Value) -> String {
    let reply = api(session, Method::POST, "users/tokens", Some(options)).await;
    reply["token"].as_str().unwrap().to_owned()
}

async fn api(client: &Client, method: Method, path: &str, body: Option<Value>) -> Value {
    let reply = client
        .raw(method, path, body.as_ref())
        .await
        .unwrap_or_else(|error| panic!("{path}: {error}"));
    if reply.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&reply).unwrap()
    }
}

struct Harness {
    url: String,
    workspace: TempDir,
    bin: PathBuf,
}

impl Harness {
    fn run(&self, pat: &str, dir: &Path, args: &[&str]) -> Output {
        Command::new(&self.bin)
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", pat)
            .env("IRONFORGE_CONFIG_DIR", self.workspace.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .current_dir(dir)
            .arg("--no-input")
            .args(args)
            .output()
            .unwrap()
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn success(output: Output) -> Output {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn fail(output: Output, expected: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(expected), "{stderr}");
}

#[tokio::test]
#[ignore = "requires a disposable IronForge build and real Git transport"]
async fn cross_repository_develop_checkout_and_revoke() {
    assert!(std::env::var_os("IFG_E2E_PAT").is_none());
    let url = std::env::var("IFG_E2E_URL").expect("isolated server URL");
    assert!(url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|port| port.parse::<u16>().ok())
        .is_some_and(|port| port > 0));
    let bin = PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("built ifg"));
    assert!(bin.is_absolute());
    let h = Harness {
        url,
        workspace: tempfile::tempdir().unwrap(),
        bin,
    };
    let ws = h.workspace.path();
    let author = Account::register(&h.url, "author").await;
    let maintainer = Account::register(&h.url, "maintainer").await;
    let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("clean build commit");
    let build = api(
        &author.session,
        Method::GET,
        "collaboration/capabilities",
        None,
    )
    .await;
    assert_eq!(build["build_commit"], expected);
    assert_eq!(build["build_dirty"], false);
    eprintln!("isolated IronForge build_commit={expected} build_dirty=false");

    let source = author.repo("source", "main").await;
    let target = maintainer.repo("target", "trunk").await;
    maintainer.grant(&target, &author, "write").await;
    author.grant(&source, &maintainer, "read").await;
    let issue = api(
        &author.client,
        Method::POST,
        &format!("repos/{source}/issues"),
        Some(json!({"title":"Cross-repository development"})),
    )
    .await;
    let issue_number = issue["number"].as_i64().unwrap().to_string();
    let develop = |pat: &str, dir: &Path, flags: &[&str]| {
        let mut args = vec!["--json", "-R", &source, "issue", "develop", &issue_number];
        args.extend_from_slice(flags);
        h.run(pat, dir, &args)
    };
    let ok = |pat: &str, dir: &Path, flags: &[&str]| -> Value {
        serde_json::from_slice(&success(develop(pat, dir, flags)).stdout).unwrap()
    };
    fail(
        develop(&maintainer.pat, ws, &["--branch-repo", &target]),
        "write",
    );
    let source_only = token(
        &author.session,
        json!({"name":"source-only","scopes":"repo:write","repos":[source]}),
    )
    .await;
    fail(
        develop(
            &source_only,
            ws,
            &["--branch-repo", &target, "--name", "outside-token"],
        ),
        "scope",
    );
    fail(
        develop(
            &author.pat,
            ws,
            &["--branch-repo", &target, "--base", "main"],
        ),
        "not found",
    );

    api(
        &maintainer.client,
        Method::POST,
        &format!("repos/{target}/branches/protection"),
        Some(json!({"branch_name":"protected/*","require_pr":true})),
    )
    .await;
    fail(
        develop(
            &author.pat,
            ws,
            &["--branch-repo", &target, "--name", "protected/topic"],
        ),
        "protected",
    );
    success(h.run(
        &author.pat,
        ws,
        &["repo", "clone", &source, "checkout", "--no-upstream"],
    ));
    let checkout = ws.join("checkout");
    let source_sha = git(&checkout, &["rev-parse", "HEAD"]);
    let restricted = token(
        &author.session,
        json!({
            "name":"dual-repo","scopes":"repo:write","repos":[source,target],"refs":["topic/*"]
        }),
    )
    .await;
    fail(
        develop(
            &restricted,
            ws,
            &["--branch-repo", &target, "--name", "off-limits"],
        ),
        "may not write",
    );
    let flags = [
        "--branch-repo",
        &target,
        "--name",
        "topic/cross",
        "--checkout",
        "--idempotency-key",
        "develop-cross-checkout",
    ];
    let created = ok(&restricted, &checkout, &flags);
    assert_eq!(created["branch_repo"], target);
    assert_eq!(created["name"], "topic/cross");
    assert_eq!(created["base"], "trunk");
    let checkout_sha = git(&checkout, &["rev-parse", "HEAD"]);
    assert_eq!(created["sha"], checkout_sha);
    assert_ne!(source_sha, checkout_sha);
    assert_eq!(git(&checkout, &["branch", "--show-current"]), "topic/cross");
    assert_eq!(
        git(&checkout, &["remote", "get-url", "origin"]),
        format!("{}/git/{source}.git", h.url)
    );
    assert_eq!(created, ok(&restricted, &checkout, &flags));

    let occupied = ws.join("occupied");
    git(
        &checkout,
        &[
            "worktree",
            "add",
            "-b",
            "occupied",
            occupied.to_str().unwrap(),
        ],
    );
    let recover = [
        "--branch-repo",
        &target,
        "--name",
        "topic/cross",
        "--worktree",
        occupied.to_str().unwrap(),
        "--idempotency-key",
        "develop-cross-checkout",
    ];
    let failed = develop(&restricted, &checkout, &recover);
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        stderr.contains(&format!("{}/git/{target}.git", h.url)),
        "{stderr}"
    );
    assert!(
        !stderr.contains(&format!("{}/git/{source}.git", h.url)),
        "{stderr}"
    );
    fail(failed, "local checkout failed");
    assert_eq!(git(&occupied, &["branch", "--show-current"]), "occupied");

    let target_heads = maintainer.heads(&target).await;
    let heads = target_heads.as_array().unwrap();
    assert_eq!(heads.len(), 2);
    assert!(heads.contains(&json!("topic/cross")));
    assert!(heads.contains(&json!("trunk")));
    assert_eq!(author.heads(&source).await, json!(["main"]));
    fail(
        develop(&author.pat, ws, &["--name", "topic/cross"]),
        "already linked",
    );
    assert_eq!(author.heads(&source).await, json!(["main"]));
    let same = ok(&author.pat, ws, &["--name", "source-side"]);
    assert_eq!(same["sha"], source_sha);
    let visible = ok(&author.pat, ws, &["--list"]);
    assert!(visible["branches"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| { entry["name"] == "topic/cross" && entry["branch_repo"] == target }));
    let limited = ok(&source_only, ws, &["--list"]);
    assert_eq!(limited["branches"].as_array().unwrap().len(), 1);
    assert_eq!(limited["branches"][0]["name"], "source-side");

    api(
        &maintainer.client,
        Method::DELETE,
        &format!("repos/{target}/collaborators/{}", author.id),
        None,
    )
    .await;
    let visible = ok(&author.pat, ws, &["--list"]);
    assert_eq!(visible["branches"].as_array().unwrap().len(), 1);
    assert_eq!(visible["branches"][0]["name"], "source-side");
    fail(develop(&restricted, &checkout, &flags), "denied");
    success(h.run(
        &maintainer.pat,
        ws,
        &["-R", &target, "repo", "rename", "renamed-target", "--yes"],
    ));
    let new_target = format!("{}/renamed-target", maintainer.name);
    maintainer.grant(&new_target, &author, "read").await;
    let reused = maintainer.repo("target", "main").await;
    assert_eq!(reused, target);
    maintainer.grant(&reused, &author, "write").await;
    fail(develop(&restricted, &checkout, &flags), "already used");
    let listed = ok(&author.pat, ws, &["--list"]);
    let links = listed["branches"].as_array().unwrap();
    assert_eq!(links.len(), 2);
    assert!(links
        .iter()
        .any(|entry| { entry["name"] == "topic/cross" && entry["branch_repo"] == new_target }));

    // Modify the target, including after its old repository name was reused.
    let branch = |args: &[&str]| {
        let mut flags = vec!["-R", &new_target, "branch"];
        flags.extend_from_slice(args);
        success(h.run(&maintainer.pat, ws, &flags))
    };
    branch(&["rename", "topic/cross", "topic/renamed", "--dry-run"]);
    assert_eq!(ok(&author.pat, ws, &["--list"]), listed);
    branch(&["rename", "topic/cross", "topic/renamed", "--yes"]);
    let renamed = ok(&author.pat, ws, &["--list"]);
    assert!(renamed["branches"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["branch_repo"] == new_target && row["name"] == "topic/renamed"));
    branch(&["delete", "topic/renamed", "--dry-run"]);
    assert_eq!(ok(&author.pat, ws, &["--list"]), renamed);
    branch(&["delete", "topic/renamed", "--yes"]);
    assert_eq!(ok(&author.pat, ws, &["--list"]), limited);
}
