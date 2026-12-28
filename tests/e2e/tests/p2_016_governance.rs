//! Governance tests using the worktree ifg and an isolated IronForge.

use std::{
    path::Path,
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::OnceCell;

struct Actor {
    name: String,
    id: i64,
    url: String,
    token: String,
    api: Client,
    session: Client,
    directory: TempDir,
}

async fn register(url: &str, label: &str) -> (String, Client) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 100_000_000;
    let name = format!(
        "p216d-{label}-{suffix}-{}",
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let unauthenticated = Client::builder(url)
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap();
    let registration: Value = unauthenticated
        .send(
            Method::POST,
            "users/register",
            Some(&json!({
                "username":name, "email":format!("{name}@example.invalid"),
                "password":format!("Qz9!{}-{}-fixture", std::process::id(), suffix),
            })),
        )
        .await
        .unwrap();
    let session = Client::builder(url)
        .token(Secret::new(registration["token"].as_str().unwrap()))
        .build()
        .unwrap();
    (name, session)
}

async fn verified_url() -> &'static str {
    static URL: OnceCell<String> = OnceCell::const_new();
    URL.get_or_init(|| async {
        assert!(std::env::var_os("IFG_E2E_PAT").is_none());
        let url = std::env::var("IFG_E2E_URL").expect("isolated server URL");
        assert!(url.starts_with("http://127.0.0.1:"));
        let (_, admin) = register(&url, "admin").await;
        let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("exact build");
        let caps: Value = admin
            .send(Method::GET, "collaboration/capabilities", None)
            .await
            .unwrap();
        assert_eq!(caps["build_commit"], expected);
        assert_eq!(caps["build_dirty"], false);
        eprintln!("build_commit={expected} build_dirty=false");
        url
    })
    .await
}

impl Actor {
    async fn new(label: &str) -> Self {
        let url = verified_url().await;
        let (name, session) = register(url, label).await;
        let me: Value = session.send(Method::GET, "users/me", None).await.unwrap();
        let pat: Value = session
            .send(
                Method::POST,
                "users/tokens",
                Some(&json!({
                    "name":"governance-fixture","scopes":"repo,user",
                })),
            )
            .await
            .unwrap();
        let token = pat["token"].as_str().unwrap().to_owned();
        let api = Client::builder(url)
            .token(Secret::new(token.clone()))
            .build()
            .unwrap();
        Self {
            name,
            id: me["id"].as_i64().unwrap(),
            url: url.to_owned(),
            token,
            api,
            session,
            directory: TempDir::new().unwrap(),
        }
    }

    async fn request(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        self.api
            .send(method, path, body.as_ref())
            .await
            .unwrap_or_else(|err| panic!("{path}: {err}"))
    }

    async fn repository(&self, name: &str, org: Option<&str>) -> String {
        let result = self
            .request(
                Method::POST,
                "repos",
                Some(json!({
                    "name":name, "org":org, "auto_init":true, "default_branch":"main",
                })),
            )
            .await;
        assert_eq!(result["name"], name);
        format!("{}/{name}", org.unwrap_or(&self.name))
    }

    fn cli(&self, args: &[&str]) -> assert_cmd::assert::Assert {
        self.cli_as(&self.token, args)
    }

    fn cli_as(&self, token: &str, args: &[&str]) -> assert_cmd::assert::Assert {
        let bin = std::env::var_os("CARGO_BIN_EXE_ifg").expect("worktree CLI binary");
        assert!(Path::new(&bin).is_absolute());
        assert_cmd::Command::new(bin)
            .current_dir(self.directory.path())
            .env("XDG_CONFIG_HOME", self.directory.path())
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", token)
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .timeout(Duration::from_secs(45))
            .args(["--no-input", "--json"])
            .args(args)
            .assert()
    }

    fn cli_json(&self, args: &[&str]) -> Value {
        let output = self.cli(args).success();
        let bytes = &output.get_output().stdout;
        if bytes.is_empty() {
            return Value::Null;
        }
        serde_json::from_slice(bytes).unwrap_or_else(|err| panic!("{args:?}: {err}"))
    }

    fn git_output(&self, path: &Path, args: &[&str]) -> Output {
        Command::new("git")
            .current_dir(path)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", self.url),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.token),
            )
            .env("GIT_AUTHOR_NAME", "Governance E2E")
            .env("GIT_AUTHOR_EMAIL", "e2e@example.invalid")
            .env("GIT_COMMITTER_NAME", "Governance E2E")
            .env("GIT_COMMITTER_EMAIL", "e2e@example.invalid")
            .output()
            .unwrap()
    }

    fn git(&self, path: &Path, args: &[&str]) -> String {
        let output = self.git_output(path, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn clone_repo(&self, repo: &str) -> TempDir {
        let local = TempDir::new().unwrap();
        self.git(
            local.path(),
            &[
                "clone",
                "--quiet",
                &format!("{}/git/{repo}.git", self.url),
                ".",
            ],
        );
        local
    }

    fn commit(&self, local: &Path, file: &str) -> String {
        std::fs::write(local.join(file), format!("Change {file}\n")).unwrap();
        self.git(local, &["add", file]);
        self.git(local, &["commit", "-qm", file]);
        self.git(local, &["rev-parse", "HEAD"])
    }
}

#[tokio::test]
#[ignore = "requires a fresh isolated IronForge and the worktree CLI"]
async fn inherited_rules_control_real_git_writes_and_pr_readiness() {
    let owner = Actor::new("rules").await;
    let outsider = Actor::new("visitor").await;
    let org = format!("{}-org", owner.name);
    owner
        .request(Method::POST, "orgs", Some(json!({"name":org})))
        .await;
    let repo = owner.repository("rules", Some(&org)).await;
    let local = owner.clone_repo(&repo);
    owner.git(local.path(), &["switch", "-c", "topic"]);
    owner.commit(local.path(), "topic.txt");
    owner.git(local.path(), &["push", "origin", "topic"]);
    let owner_id = owner.id.to_string();
    let outsider_id = outsider.id.to_string();
    outsider
        .cli(&[
            "ruleset",
            "create",
            "--org",
            &org,
            "--pattern",
            "main",
            "--require-pr",
        ])
        .failure();
    let policy = owner.cli_json(&[
        "ruleset",
        "create",
        "--org",
        &org,
        "--pattern",
        "ma*",
        "--require-pr",
        "--require-status-check",
        "--required-status-check",
        "lint",
        "--required-status-check",
        "linux",
        "--require-approval",
        "--required-approvals",
        "3",
        "--allowed-push-user",
        &outsider_id,
    ]);
    let inherited_id = policy["id"].to_string();
    owner.cli_json(&[
        "-R",
        &repo,
        "ruleset",
        "create",
        "--kind",
        "branch",
        "--pattern",
        "main",
        "--require-pr",
        "--require-approval",
        "--required-approvals",
        "2",
        "--require-status-check",
        "--required-status-check",
        "linux",
        "--required-status-check",
        "unit",
        "--allowed-push-user",
        &owner_id,
    ]);
    assert_eq!(
        owner
            .cli_json(&["-R", &repo, "ruleset", "list"])
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let listing = owner.cli_json(&["-R", &repo, "ruleset", "list", "--parents"]);
    assert_eq!(listing.as_array().unwrap().len(), 2);
    assert_eq!(listing[1]["organization"], org);
    let view = owner.cli_json(&["-R", &repo, "ruleset", "view", &inherited_id, "--parent"]);
    assert_eq!(view["source"], "organization");
    let effective = owner.cli_json(&["-R", &repo, "ruleset", "effective", "main"]);
    assert_eq!(effective["effective"]["required_approvals"], 3);
    assert_eq!(
        effective["effective"]["required_status_checks"],
        json!(["lint", "linux", "unit"])
    );
    assert_eq!(effective["effective"]["allowed_push_user_ids"], json!([]));
    let preflight = owner.cli_json(&["-R", &repo, "ruleset", "check", "main"]);
    assert_eq!(preflight["decision"], "denied");
    assert!(!owner
        .git_output(local.path(), &["push", "origin", "topic:main"])
        .status
        .success());

    let pr = owner.cli_json(&[
        "-R", &repo, "pr", "create", "--head", "topic", "--base", "main", "-t", "Topic",
    ]);
    let number = pr["number"].to_string();
    let readiness = owner.cli_json(&["-R", &repo, "pr", "readiness", &number]);
    assert_eq!(readiness["ready"], false);
    assert_eq!(
        readiness["branch_protection"]["organization_rules"][0]["id"],
        policy["id"]
    );
    owner.cli(&["-R", &repo, "pr", "merge", &number]).failure();
    let auto = owner.cli_json(&["-R", &repo, "pr", "merge", &number, "--auto"]);
    assert_eq!(auto["status"], "pending");
    assert!(
        auto["reason"].as_str().unwrap().contains("3 approval"),
        "{auto}"
    );
    owner.cli_json(&["-R", &repo, "pr", "merge", &number, "--disable-auto"]);
    let queued = owner.cli_json(&["-R", &repo, "pr", "queue", "add", &number]);
    assert!(
        queued["process"]["waiting_reason"]
            .as_str()
            .unwrap()
            .contains("3 approval"),
        "{queued}"
    );
    owner.cli_json(&["-R", &repo, "pr", "queue", "remove", &number]);
    let updated = owner.cli_json(&[
        "ruleset",
        "edit",
        "--org",
        &org,
        &inherited_id,
        "--required-approvals",
        "4",
        "--yes",
    ]);
    assert_eq!(updated["required_approvals"], 4);
    owner.cli_json(&["ruleset", "delete", "--org", &org, &inherited_id, "--yes"]);
    assert!(owner
        .cli_json(&["ruleset", "list", "--org", &org])
        .as_array()
        .unwrap()
        .is_empty());
}

#[tokio::test]
#[ignore = "requires a fresh isolated IronForge and the worktree CLI"]
async fn disabled_features_hide_and_restore_existing_material() {
    let owner = Actor::new("features").await;
    let outsider = Actor::new("noaccess").await;
    let repo = owner.repository("features", None).await;
    let old = owner.cli_json(&["-R", &repo, "repo", "view"]);
    assert_eq!(old["issues_enabled"], true);
    assert_eq!(old["wiki_enabled"], true);
    let issue_title = "governancefeatureissue";
    let wiki_title = "governancefeaturewiki";
    let page = owner.directory.path().join("page.md");
    std::fs::write(&page, "Initial Wiki content").unwrap();
    let issue = owner.cli_json(&["-R", &repo, "issue", "create", "-t", issue_title]);
    let number = issue["number"].to_string();
    owner.cli_json(&[
        "-R",
        &repo,
        "wiki",
        "create",
        wiki_title,
        "--file",
        page.to_str().unwrap(),
    ]);
    for (kind, term) in [("issues", issue_title), ("wiki", wiki_title)] {
        let result = owner
            .request(Method::GET, &format!("search?type={kind}&q={term}"), None)
            .await;
        assert!(result.to_string().contains(term), "{result}");
    }
    outsider
        .cli(&["-R", &repo, "repo", "edit", "--enable-issues=false"])
        .failure();
    let disabled = owner.cli_json(&[
        "-R",
        &repo,
        "repo",
        "edit",
        "--enable-issues=false",
        "--enable-wiki=false",
    ]);
    assert_eq!(disabled["issues_enabled"], false);
    assert_eq!(disabled["wiki_enabled"], false);
    owner
        .cli(&["-R", &repo, "issue", "view", &number])
        .failure();
    owner
        .cli(&["-R", &repo, "issue", "create", "-t", "blocked"])
        .failure();
    owner
        .cli(&["-R", &repo, "wiki", "view", wiki_title])
        .failure();
    owner
        .cli(&[
            "-R",
            &repo,
            "wiki",
            "create",
            "blocked",
            "--file",
            page.to_str().unwrap(),
        ])
        .failure();
    for (kind, term) in [("issues", issue_title), ("wiki", wiki_title)] {
        let result = owner
            .request(Method::GET, &format!("search?type={kind}&q={term}"), None)
            .await;
        assert!(!result.to_string().contains(term), "{result}");
    }
    let restored = owner.cli_json(&[
        "-R",
        &repo,
        "repo",
        "edit",
        "--enable-issues",
        "--enable-wiki",
    ]);
    assert_eq!(restored["issues_enabled"], true);
    assert_eq!(restored["wiki_enabled"], true);
    assert_eq!(
        owner.cli_json(&["-R", &repo, "issue", "view", &number])["id"],
        issue["id"]
    );
    assert_eq!(
        owner.cli_json(&["-R", &repo, "wiki", "view", wiki_title])["content"],
        "Initial Wiki content"
    );
}

#[tokio::test]
#[ignore = "requires a fresh isolated IronForge and the worktree CLI"]
async fn fork_opt_in_is_per_pr_revocable_and_limited_to_a_pinned_branch_update() {
    let upstream = Actor::new("upstream").await;
    let contributor = Actor::new("contributor").await;
    let base = upstream.repository("component", None).await;
    contributor
        .request(Method::POST, &format!("repos/{base}/fork"), Some(json!({})))
        .await;
    let fork = format!("{}/component", contributor.name);
    let source_local = contributor.clone_repo(&fork);
    contributor.git(source_local.path(), &["switch", "-c", "feature"]);
    let original = contributor.commit(source_local.path(), "feature.txt");
    contributor.git(source_local.path(), &["push", "origin", "feature"]);
    let base_local = upstream.clone_repo(&base);
    let pinned_base = upstream.commit(base_local.path(), "base.txt");
    upstream.git(base_local.path(), &["push", "origin", "main"]);
    let source = format!("{}:feature", contributor.name);
    let pr = contributor.cli_json(&[
        "-R",
        &base,
        "pr",
        "create",
        "--head",
        &source,
        "--base",
        "main",
        "-t",
        "Fork contribution",
    ]);
    let number = pr["number"].to_string();
    let args = [
        "-R",
        &base,
        "pr",
        "update-branch",
        &number,
        "--rebase",
        "--maintainer-edit",
        "--expected-head",
        &original,
    ];
    upstream.cli(&args).failure();
    upstream
        .cli(&[
            "-R",
            &base,
            "pr",
            "edit",
            &number,
            "--allow-maintainer-edit",
        ])
        .failure();
    let grant = contributor.cli_json(&[
        "-R",
        &base,
        "pr",
        "edit",
        &number,
        "--allow-maintainer-edit",
    ]);
    assert_eq!(grant["maintainer_can_modify"], true);
    let limited: Value = upstream
        .session
        .send(
            Method::POST,
            "users/tokens",
            Some(&json!({
                "name":"base-only","scopes":"repo:write","repos":[base],
            })),
        )
        .await
        .unwrap();
    upstream
        .cli_as(limited["token"].as_str().unwrap(), &args)
        .failure();
    let wrong_branch: Value = upstream
        .session
        .send(
            Method::POST,
            "users/tokens",
            Some(&json!({
                "name":"wrong-branch","scopes":"repo:write","repos":[base, fork],"refs":["main"],
            })),
        )
        .await
        .unwrap();
    upstream
        .cli_as(wrong_branch["token"].as_str().unwrap(), &args)
        .failure();
    let fork_url = format!("{}/git/{fork}.git", upstream.url);
    assert!(!upstream
        .git_output(base_local.path(), &["push", &fork_url, "main:feature"])
        .status
        .success());

    let mut preview_args = args.to_vec();
    preview_args.push("--dry-run");
    let preview = upstream.cli_json(&preview_args);
    assert_eq!(preview["outcome"], "would_update");
    assert_eq!(preview["base_sha"], pinned_base);
    upstream
        .cli(&[
            "-R",
            &base,
            "pr",
            "update-branch",
            &number,
            "--rebase",
            "--maintainer-edit",
            "--expected-head",
            "1111111111111111111111111111111111111111",
        ])
        .failure();
    let protection = contributor.cli_json(&[
        "-R",
        &fork,
        "ruleset",
        "create",
        "--kind",
        "branch",
        "--pattern",
        "feature",
        "--require-pr",
    ]);
    upstream.cli(&args).failure();
    contributor.cli_json(&[
        "-R",
        &fork,
        "ruleset",
        "delete",
        "--kind",
        "branch",
        &protection["id"].to_string(),
        "--yes",
    ]);
    let result = upstream.cli_json(&args);
    assert_eq!(result["outcome"], "updated");
    assert_eq!(result["maintainer_edit"], true);
    assert_eq!(result["head_sha_before"], original);
    assert_eq!(result["base_sha"], pinned_base);
    let new_tip = result["head_sha_after"].as_str().unwrap();
    let actual = contributor.git(
        source_local.path(),
        &["ls-remote", "origin", "refs/heads/feature"],
    );
    assert_eq!(actual.split_whitespace().next(), Some(new_tip));
    let revoked = contributor.cli_json(&[
        "-R",
        &base,
        "pr",
        "edit",
        &number,
        "--allow-maintainer-edit=false",
    ]);
    assert_eq!(revoked["maintainer_can_modify"], false);
    upstream
        .cli(&[
            "-R",
            &base,
            "pr",
            "update-branch",
            &number,
            "--rebase",
            "--maintainer-edit",
            "--expected-head",
            new_tip,
        ])
        .failure();
}
