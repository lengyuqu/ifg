//! Real Git and CLI checks against a disposable, clean IronForge build.

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

struct Harness {
    url: String,
    cli: PathBuf,
    workspace: TempDir,
}

struct Account {
    name: String,
    pat: String,
}

impl Harness {
    fn new() -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("isolated IFG_E2E_URL");
        assert!(url.starts_with("http://127.0.0.1:"));
        assert!(std::env::var("IFG_E2E_PAT").unwrap_or_default().is_empty());
        let cli = PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("worktree binary"));
        assert!(cli.is_absolute() && cli.is_file());
        Self {
            url,
            cli,
            workspace: TempDir::new().unwrap(),
        }
    }

    async fn account(&self, role: &str) -> Account {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 1_000_000_000;
        let name = format!("rt-{role}-{suffix}");
        let register = self.api(None, Method::POST, "users/register", Some(&json!({
            "username":name, "email":format!("{name}@example.invalid"), "password":"Zq7!TemporaryRepoTools"
        }))).await;
        let jwt = register["token"].as_str().unwrap();
        if role == "owner" {
            let caps = self
                .api(Some(jwt), Method::GET, "collaboration/capabilities", None)
                .await;
            let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("exact isolated build");
            assert_eq!(caps["build_commit"], expected);
            assert_eq!(caps["build_dirty"], false);
            eprintln!("build_commit={expected} build_dirty=false");
        }
        let token = self
            .api(
                Some(jwt),
                Method::POST,
                "users/tokens",
                Some(&json!({"name":"repo-tools", "scopes":"repo,user"})),
            )
            .await;
        Account {
            name,
            pat: token["token"].as_str().unwrap().to_owned(),
        }
    }

    async fn api(
        &self,
        token: Option<&str>,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Value {
        let mut client = Client::builder(&self.url).timeout(Duration::from_secs(20));
        if let Some(token) = token {
            client = client.token(Secret::new(token.to_owned()));
        }
        let bytes = client
            .build()
            .unwrap()
            .raw(method, path, body)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn ifg(&self, actor: &Account, path: &Path) -> Command {
        let mut cmd = Command::new(&self.cli);
        cmd.current_dir(path)
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &actor.pat)
            .env("XDG_CONFIG_HOME", self.workspace.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .arg("--no-input");
        cmd
    }

    fn cli(&self, actor: &Account, path: &Path, args: &[&str]) -> String {
        checked(self.ifg(actor, path).args(args).output().unwrap(), args)
    }

    fn json(&self, actor: &Account, args: &[&str]) -> Value {
        serde_json::from_str(&self.cli(actor, self.workspace.path(), args)).unwrap()
    }

    fn git(&self, actor: &Account, path: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(path)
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
                format!("Authorization: Bearer {}", actor.pat),
            )
            .env("GIT_AUTHOR_NAME", "Repo Tools E2E")
            .env("GIT_AUTHOR_EMAIL", "repo-tools@example.invalid")
            .env("GIT_COMMITTER_NAME", "Repo Tools E2E")
            .env("GIT_COMMITTER_EMAIL", "repo-tools@example.invalid")
            .args(args)
            .output()
            .unwrap();
        checked(output, args)
    }
}

fn checked(output: Output, args: &[&str]) -> String {
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn refused(output: Output, expected: &str) {
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains(expected), "expected {expected:?} in {error}");
}

#[tokio::test]
#[ignore = "requires a disposable IronForge and the exact worktree CLI"]
async fn repository_homepage_branch_and_workflow_reads() {
    let h = Harness::new();
    let owner = h.account("owner").await;
    let ws = h.workspace.path();
    let repo = format!("{}/source", owner.name);
    let detail = format!("repos/{repo}");
    let url = format!("{}/git/{repo}.git", h.url);
    let site = "https://example.invalid/project";
    h.cli(
        &owner,
        ws,
        &[
            "repo",
            "create",
            "source",
            "--default-branch",
            "trunk",
            "--homepage",
            site,
        ],
    );
    let current = h.api(Some(&owner.pat), Method::GET, &detail, None).await;
    assert_eq!(current["site"], site);
    let version = current["settings_version"].as_str().unwrap();
    h.cli(&owner, ws, &["repo", "edit", &repo, "--homepage", ""]);
    let cleared = h.api(Some(&owner.pat), Method::GET, &detail, None).await;
    assert!(cleared["site"].is_null());
    assert_ne!(cleared["settings_version"], version);
    refused(
        h.ifg(&owner, ws)
            .args([
                "repo",
                "edit",
                &repo,
                "--homepage",
                site,
                "--expected-version",
                version,
            ])
            .output()
            .unwrap(),
        "settings changed",
    );

    let source = ws.join("source-work");
    std::fs::create_dir(&source).unwrap();
    h.git(&owner, &source, &["init", "-b", "trunk"]);
    std::fs::write(source.join("README.md"), "trunk README\n").unwrap();
    std::fs::write(source.join("entry.rs"), "pub fn example() {}\n").unwrap();
    let workflow_dir = source.join(".gitea/workflows");
    std::fs::create_dir_all(&workflow_dir).unwrap();
    for name in ["alpha", "beta"] {
        std::fs::write(workflow_dir.join(format!("{name}.yml")), format!(
            "name: {name}\non: workflow_dispatch\njobs:\n  job:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ok\n"
        )).unwrap();
    }
    h.git(&owner, &source, &["add", "."]);
    h.git(&owner, &source, &["commit", "-m", "trunk contents"]);
    h.git(&owner, &source, &["remote", "add", "origin", &url]);
    h.git(&owner, &source, &["push", "origin", "trunk"]);
    h.git(&owner, &source, &["switch", "-c", "topic/demo"]);
    std::fs::write(source.join("README.md"), "topic README\n").unwrap();
    h.git(&owner, &source, &["commit", "-am", "topic README"]);
    h.git(
        &owner,
        &source,
        &["push", "origin", "refs/heads/topic/demo"],
    );
    for (branch, readme) in [
        ("trunk", "trunk README\n"),
        ("topic/demo", "topic README\n"),
    ] {
        let info = h.json(
            &owner,
            &["repo", "view", &repo, "--branch", branch, "--json"],
        );
        assert_eq!(info["default_branch"], "trunk");
        assert_eq!(info["readme"], readme);
        assert_eq!(info["branch"], branch);
        let web = info["url"].as_str().unwrap();
        assert_eq!(
            web,
            format!(
                "{}/{repo}?ref=refs%2Fheads%2F{}",
                h.url,
                branch.replace('/', "%2F")
            )
        );
    }
    h.cli(
        &owner,
        ws,
        &["-R", &repo, "workflow", "disable", "alpha", "--yes"],
    );
    let all = h.json(
        &owner,
        &[
            "-R", &repo, "workflow", "list", "--all", "--limit", "1", "--json",
        ],
    );
    assert_eq!(all["workflows"][0]["name"], "alpha");
    assert_eq!(all["workflows"][0]["enabled"], false);
    let active = h.json(
        &owner,
        &[
            "-R",
            &repo,
            "workflow",
            "list",
            "--enabled",
            "true",
            "--limit",
            "1",
            "--json",
        ],
    );
    assert_eq!(active["workflows"].as_array().unwrap().len(), 1);
    assert_eq!(active["workflows"][0]["name"], "beta");
    #[cfg(unix)]
    {
        let bin = fake_browser(ws);
        let branch = h
            .ifg(&owner, ws)
            .env("PATH", &bin)
            .args(["repo", "view", &repo, "--branch", "topic/demo", "--web"])
            .output()
            .unwrap();
        assert_eq!(
            checked(branch, &["repo", "view", "--web"]).trim(),
            format!("{}/{repo}?ref=refs%2Fheads%2Ftopic%2Fdemo", h.url)
        );
        let commit = h.git(&owner, &source, &["rev-parse", "trunk"]);
        let workflow = h
            .ifg(&owner, ws)
            .env("PATH", bin)
            .args(["-R", &repo, "workflow", "view", "beta", "--web"])
            .output()
            .unwrap();
        assert_eq!(
            checked(workflow, &["workflow", "view", "--web"]).trim(),
            format!(
                "{}/{repo}/blob/.gitea/workflows/beta.yml?ref={}",
                h.url,
                commit.trim()
            )
        );
    }
    h.api(
        Some(&owner.pat),
        Method::POST,
        &format!("ai/repos/{repo}/index"),
        Some(&json!({})),
    )
    .await;
    let language = h.json(
        &owner,
        &[
            "repo",
            "list",
            &owner.name,
            "--language",
            "rUsT",
            "--no-archived",
            "--json",
        ],
    );
    assert_eq!(language.as_array().unwrap().len(), 1);
    assert_eq!(language[0]["name"], "source");
}

#[tokio::test]
#[ignore = "requires a disposable IronForge and real Git transport"]
async fn fork_scope_upstream_conflicts_and_local_recovery() {
    let h = Harness::new();
    let owner = h.account("owner").await;
    let forker = h.account("forker").await;
    let ws = h.workspace.path();
    let source_repo = format!("{}/source", owner.name);
    let source_url = format!("{}/git/{source_repo}.git", h.url);
    h.cli(
        &owner,
        ws,
        &[
            "repo",
            "create",
            "source",
            "--init",
            "--default-branch",
            "trunk",
        ],
    );
    h.cli(
        &owner,
        ws,
        &["repo", "create", "secret", "--private", "--init"],
    );
    let private = format!("{}/secret", owner.name);
    refused(
        h.ifg(&forker, ws)
            .args(["repo", "fork", &private, "--fork-name", "forbidden"])
            .output()
            .unwrap(),
        "denied",
    );
    let source = ws.join("checkout");
    h.cli(
        &owner,
        ws,
        &["repo", "clone", &source_repo, "checkout", "--no-upstream"],
    );
    h.git(&owner, &source, &["switch", "-c", "topic"]);
    std::fs::write(source.join("topic.txt"), "topic only").unwrap();
    h.git(&owner, &source, &["add", "."]);
    h.git(&owner, &source, &["commit", "-m", "topic only"]);
    h.git(
        &owner,
        &source,
        &["tag", "-a", "topic-tag", "-m", "topic tag"],
    );
    h.git(&owner, &source, &["push", "origin", "topic", "topic-tag"]);
    let topic = h
        .git(&owner, &source, &["rev-parse", "HEAD"])
        .trim()
        .to_owned();

    let full = format!("{}/source", forker.name);
    h.cli(&forker, ws, &["repo", "fork", &source_repo]);
    let full_url = format!("{}/git/{full}.git", h.url);
    let advertised = h.git(&forker, ws, &["ls-remote", &full_url]);
    assert!(advertised.contains("refs/heads/topic"));
    assert!(advertised.contains("refs/tags/topic-tag"));
    refused(
        h.ifg(&forker, ws)
            .args(["repo", "fork", &source_repo])
            .output()
            .unwrap(),
        "already exists",
    );

    let limited = format!("{}/limited", forker.name);
    let limited_url = format!("{}/git/{limited}.git", h.url);
    h.cli(
        &forker,
        ws,
        &[
            "repo",
            "fork",
            &source_repo,
            "--fork-name",
            "limited",
            "--default-branch-only",
            "--clone",
            "--remote-name",
            "mine",
        ],
    );
    let clone = ws.join("limited");
    assert_eq!(
        h.git(&forker, &clone, &["remote", "get-url", "mine"])
            .trim(),
        limited_url
    );
    assert_eq!(
        h.git(&forker, &clone, &["remote", "get-url", "upstream"])
            .trim(),
        source_url
    );
    assert_eq!(
        h.git(&forker, &clone, &["branch", "--show-current"]).trim(),
        "trunk"
    );
    let refs = h.git(&forker, ws, &["ls-remote", &limited_url]);
    assert!(refs.contains("refs/heads/trunk"));
    assert!(!refs.contains("topic"));
    assert!(!Command::new("git")
        .current_dir(&clone)
        .args(["cat-file", "-e", &topic])
        .output()
        .unwrap()
        .status
        .success());

    h.cli(
        &forker,
        ws,
        &["repo", "clone", &limited, "plain", "--no-upstream"],
    );
    assert_eq!(
        h.git(&forker, &ws.join("plain"), &["remote"]).trim(),
        "origin"
    );
    h.cli(
        &forker,
        ws,
        &[
            "repo",
            "clone",
            &limited,
            "custom",
            "--upstream-remote-name",
            "@owner",
        ],
    );
    assert_eq!(
        h.git(
            &forker,
            &ws.join("custom"),
            &["remote", "get-url", &owner.name]
        )
        .trim(),
        source_url
    );
    refused(
        h.ifg(&forker, ws)
            .args([
                "repo",
                "clone",
                &limited,
                "bad",
                "--upstream-remote-name",
                "origin",
            ])
            .output()
            .unwrap(),
        "both resolve",
    );
    refused(
        h.ifg(&forker, &source)
            .args([
                "repo",
                "fork",
                &source_repo,
                "--fork-name",
                "remote-conflict",
                "--remote-name",
                "origin",
            ])
            .output()
            .unwrap(),
        "already exists",
    );
    assert_eq!(
        h.json(&forker, &["repo", "list", &forker.name, "--json"])
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let recovery_url = format!("{}/git/{}/recover.git", h.url, forker.name);
    refused(
        h.ifg(&forker, ws)
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                "url.file:///nonexistent-ifg-e2e.insteadOf",
            )
            .env("GIT_CONFIG_VALUE_0", &recovery_url)
            .args([
                "repo",
                "fork",
                &source_repo,
                "--fork-name",
                "recover",
                "--clone",
            ])
            .output()
            .unwrap(),
        "was created, but cloning failed",
    );
    let recovered_repo = format!("{}/recover", forker.name);
    let before = h.json(&forker, &["repo", "view", &recovered_repo, "--json"]);
    h.cli(
        &forker,
        ws,
        &["repo", "clone", &recovered_repo, "recovered"],
    );
    assert_eq!(
        h.git(
            &forker,
            &ws.join("recovered"),
            &["remote", "get-url", "upstream"]
        )
        .trim(),
        source_url
    );
    assert_eq!(
        h.json(&forker, &["repo", "view", &recovered_repo, "--json"])["id"],
        before["id"]
    );

    #[cfg(unix)]
    verify_remote_write_recovery(&h, &owner, &forker, &source, &source_repo);

    // A fork is still readable after the upstream goes private. Its upstream
    // name is omitted for a forker who lacks a grant on the source.
    h.cli(
        &owner,
        ws,
        &["repo", "edit", &source_repo, "--visibility", "private"],
    );
    let blocked = h
        .api(
            Some(&forker.pat),
            Method::GET,
            &format!("repos/{limited}?include_upstream=true"),
            None,
        )
        .await;
    assert_eq!(blocked.get("upstream"), Some(&Value::Null));
    refused(
        h.ifg(&forker, ws)
            .args([
                "repo",
                "clone",
                &limited,
                "no-access",
                "--upstream-remote-name",
                "parent",
            ])
            .output()
            .unwrap(),
        "cannot read this fork's upstream",
    );
    h.cli(
        &owner,
        ws,
        &[
            "repo",
            "clone",
            &source_repo,
            "private-checkout",
            "--no-upstream",
        ],
    );
    assert!(ws.join("private-checkout").join("README.md").is_file());
}

#[cfg(unix)]
fn fake_browser(work: &Path) -> std::ffi::OsString {
    use std::os::unix::fs::PermissionsExt;
    let bin = work.join("browser");
    std::fs::create_dir(&bin).unwrap();
    for name in ["open", "xdg-open"] {
        let launcher = bin.join(name);
        std::fs::write(&launcher, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::var_os("PATH").unwrap();
    std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap()
}

#[cfg(unix)]
fn verify_remote_write_recovery(
    h: &Harness,
    owner: &Account,
    forker: &Account,
    work: &Path,
    source: &str,
) {
    use std::os::unix::fs::PermissionsExt;
    let bin = h.workspace.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let script = bin.join("git");
    let old_path = std::env::var_os("PATH").unwrap();
    std::fs::write(&script, "#!/bin/sh\nif [ \"$1\" = -C ] && [ \"$3\" = remote ] && [ \"$4\" = add ]; then\n    touch \"$2/.git/config.lock\"\nfi\nPATH=$IFG_TEST_REAL_PATH exec git \"$@\"\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path =
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&old_path))).unwrap();
    refused(
        h.ifg(forker, work)
            .env("PATH", path)
            .env("IFG_TEST_REAL_PATH", old_path)
            .args([
                "repo",
                "fork",
                source,
                "--fork-name",
                "remote-recover",
                "--remote-name",
                "spare",
            ])
            .output()
            .unwrap(),
        "was created, but adding Git remote",
    );
    std::fs::remove_file(work.join(".git/config.lock")).unwrap();
    let target = format!("{}/remote-recover", forker.name);
    let before = h.json(forker, &["repo", "view", &target, "--json"]);
    let url = format!("{}/git/{target}.git", h.url);
    h.git(owner, work, &["remote", "add", "spare", &url]);
    assert_eq!(
        h.git(owner, work, &["remote", "get-url", "spare"]).trim(),
        url
    );
    assert_eq!(
        h.json(forker, &["repo", "view", &target, "--json"])["id"],
        before["id"]
    );
}
