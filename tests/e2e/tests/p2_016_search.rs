//! Run the worktree CLI and real Git against a disposable IronForge.

use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Actor {
    url: String,
    name: String,
    pat: String,
    api: Client,
    home: TempDir,
}

async fn register(url: &str, name: &str) -> Client {
    let client = Client::builder(url).build().unwrap();
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let session: Value = client
        .send(
            Method::POST,
            "users/register",
            Some(&json!({
                "username":name,
                "email":format!("{name}@ifg.invalid"),
                "password":format!("Fixture!7-{unique}"),
            })),
        )
        .await
        .expect("register fixture user");
    Client::builder(url)
        .token(Secret::new(session["token"].as_str().unwrap()))
        .build()
        .unwrap()
}

impl Actor {
    async fn new(url: &str, name: String) -> Self {
        let session = register(url, &name).await;
        let reply: Value = session
            .send(
                Method::POST,
                "users/tokens",
                Some(&json!({"name":"search-fixture","scopes":"repo,user"})),
            )
            .await
            .expect("create fixture PAT");
        let pat = reply["token"].as_str().unwrap().to_owned();
        Self {
            url: url.to_owned(),
            name,
            api: Client::builder(url)
                .token(Secret::new(pat.clone()))
                .build()
                .unwrap(),
            pat,
            home: TempDir::new().unwrap(),
        }
    }

    fn cli(&self, args: &[&str]) -> Output {
        let binary = std::env::var_os("CARGO_BIN_EXE_ifg").expect("worktree CLI binary");
        assert!(Path::new(&binary).is_absolute());
        assert_cmd::Command::new(binary)
            .current_dir(self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path())
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &self.pat)
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .timeout(Duration::from_secs(70))
            .args(["--json", "--no-input"])
            .args(args)
            .output()
            .expect("run worktree CLI")
    }

    fn json(&self, args: &[&str]) -> Value {
        let result = self.cli(args);
        assert!(
            result.status.success(),
            "ifg {args:?} exited with {}: {}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&result.stdout).unwrap()
    }

    async fn create_repo(&self, name: &str, private: bool) -> String {
        let repo: Value = self
            .api
            .send(
                Method::POST,
                "repos",
                Some(&json!({"name":name,"is_private":private,"auto_init":false})),
            )
            .await
            .expect("create fixture repository");
        assert_eq!(repo["name"], name);
        assert_eq!(repo["default_branch"], "main");
        format!("{}/{name}", self.name)
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let result = Command::new("git")
            .current_dir(dir)
            .args(args)
            .envs([
                ("GIT_AUTHOR_NAME", "Casey Writer"),
                ("GIT_AUTHOR_EMAIL", "writer@ifg.invalid"),
                ("GIT_COMMITTER_NAME", "Build Maintainer"),
                ("GIT_COMMITTER_EMAIL", "build+bot@ifg.invalid"),
                ("GIT_AUTHOR_DATE", "1700000000 +0000"),
                ("GIT_COMMITTER_DATE", "1700000001 +0000"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_CONFIG_COUNT", "1"),
            ])
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", self.url),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.pat),
            )
            .output()
            .expect("run git");
        assert!(
            result.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    }

    async fn seed(&self, repo: &str, main_file: &str) -> (String, String) {
        let git_dir = TempDir::new().unwrap();
        let dir = git_dir.path();
        self.git(dir, &["init", "-q", "--initial-branch", "main"]);
        self.git(
            dir,
            &[
                "remote",
                "add",
                "origin",
                &format!("{}/git/{repo}.git", self.url),
            ],
        );
        std::fs::write(dir.join(main_file), "fixture first line\n").unwrap();
        std::fs::write(dir.join("fallback.unknown-extension"), "fixture fallback\n").unwrap();
        self.git(dir, &["add", "."]);
        self.git(dir, &["commit", "-qm", "first fixture commit"]);
        let hash = self.git(dir, &["rev-parse", "HEAD"]);
        let tree = self.git(dir, &["rev-parse", "HEAD^{tree}"]);
        std::fs::write(dir.join(main_file), "fixture second line\n").unwrap();
        self.git(dir, &["commit", "-qam", "second fixture commit"]);
        self.git(dir, &["checkout", "-qb", "topic"]);
        std::fs::write(dir.join("topic.txt"), "fixture feature\n").unwrap();
        self.git(dir, &["add", "topic.txt"]);
        self.git(dir, &["commit", "-qm", "topic fixture commit"]);
        self.git(dir, &["push", "-q", "origin", "main", "topic"]);
        let index: Value = self
            .api
            .send(
                Method::POST,
                &format!("ai/repos/{repo}/index"),
                Some(&json!({})),
            )
            .await
            .expect("index the fixture default branch");
        assert_eq!(index["indexed_files"], 2);
        let pr = self.json(&[
            "-R",
            repo,
            "pr",
            "create",
            "--head",
            "topic",
            "--base",
            "main",
            "--title",
            "Facetmatrix pull request",
        ]);
        assert!(pr["number"].is_i64());
        (hash, tree)
    }

    fn create_issue(&self, repo: &str) {
        let issue = self.json(&[
            "-R",
            repo,
            "issue",
            "create",
            "--title",
            "Facetmatrix issue",
        ]);
        assert!(issue["number"].is_i64());
    }
}

fn assert_results(page: &Value, total: u64, expected_type: &str) {
    assert_eq!(page["total"], total, "{page}");
    let results = page["results"].as_array().expect("results array");
    assert_eq!(results.len() as u64, total, "{page}");
    assert!(
        results
            .iter()
            .all(|row| row["result_type"] == expected_type),
        "{page}"
    );
}

#[tokio::test]
#[ignore = "requires a disposable IronForge with repository and exact commit filters"]
async fn repository_facets_and_exact_commits_use_real_git_and_permissions() {
    assert!(std::env::var_os("IFG_E2E_PAT").is_none());
    let url = std::env::var("IFG_E2E_URL").expect("disposable IronForge URL");
    assert!(url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|port| port.parse::<u16>().ok())
        .is_some_and(|port| port > 0));
    let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("exact IronForge build");
    assert_eq!(expected.len(), 40);
    assert!(expected.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 100_000_000;
    let admin = register(&url, &format!("search-admin-{suffix}")).await;
    let capabilities = admin
        .capabilities()
        .await
        .expect("administrator build check");
    assert_eq!(capabilities["build_commit"], expected);
    assert_eq!(capabilities["build_dirty"], false);
    println!("IronForge build_commit={expected}, build_dirty=false");

    let owner = Actor::new(&url, format!("search-owner-{suffix}")).await;
    let reader = Actor::new(&url, format!("search-reader-{suffix}")).await;
    let public = owner.create_repo("public-rust", false).await;
    let private = owner.create_repo("private-rust", true).await;
    let go = reader.create_repo("public-go", false).await;
    let unindexed = reader.create_repo("unindexed", false).await;
    let (hash, tree) = owner.seed(&public, "main.rs").await;
    assert_eq!(
        owner.seed(&private, "main.rs").await,
        (hash.clone(), tree.clone())
    );
    reader.seed(&go, "main.go").await;
    for repo in [&public, &private] {
        owner.create_issue(repo);
    }
    for repo in [&go, &unindexed] {
        reader.create_issue(repo);
    }

    let rust = reader.json(&[
        "search",
        "issues",
        "Facetmatrix",
        "--visibility",
        "PUBLIC",
        "--language",
        "rUsT",
        "--owner",
        &owner.name,
        "--owner",
        &reader.name,
        "--state",
        "open",
    ]);
    assert_results(&rust, 1, "issue");
    assert_eq!(rust["results"][0]["repo_name"], "public-rust");
    let applied = rust["applied_filters"].as_array().unwrap();
    for key in ["visibility", "repo_language", "owner"] {
        assert!(applied.iter().any(|value| value == key), "{key}: {rust}");
    }
    assert_results(
        &reader.json(&[
            "-R",
            &public,
            "search",
            "prs",
            "language:Rust visibility:public",
        ]),
        1,
        "pull",
    );
    for language in ["ru", "Rúst", "Unknown"] {
        assert_results(
            &reader.json(&["search", "issues", "Facetmatrix", "--language", language]),
            0,
            "issue",
        );
    }
    assert_results(
        &reader.json(&["search", "issues", "Facetmatrix", "--language", "Text"]),
        2,
        "issue",
    );
    assert_results(
        &reader.json(&[
            "search",
            "issues",
            "Facetmatrix",
            "--visibility",
            "private",
            "--language",
            "Rust",
            "--owner",
            &owner.name,
        ]),
        0,
        "issue",
    );

    let mixed = owner.json(&[
        "-R",
        &private,
        "search",
        "issues",
        "Facetmatrix",
        "--include-prs",
        "--language",
        "Rust",
        "--visibility",
        "private",
        "--save-filter",
        "private-rust",
    ]);
    assert_eq!(mixed["total"], 2);
    let rows = mixed["results"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for kind in ["issue", "pull"] {
        assert!(rows.iter().any(|row| row["result_type"] == kind));
    }
    assert_eq!(
        mixed,
        owner.json(&["search", "issues", "--use-filter", "private-rust"])
    );

    let single = owner.json(&[
        "-R",
        &public,
        "search",
        "commits",
        "fixture",
        "--hash",
        &hash.to_ascii_uppercase(),
        "--tree",
        &tree.to_ascii_uppercase(),
        "--author-name",
        "casey writer",
        "--author-email",
        "WRITER@ifg.invalid",
        "--author",
        "casey",
        "--committer-name",
        "BUILD MAINTAINER",
        "--committer-email",
        "BUILD+BOT@ifg.invalid",
    ]);
    assert_eq!(single["total"], 1, "{single}");
    assert_eq!(single["commits"][0]["sha"], hash);
    assert_eq!(single["commits"][0]["author"], "Casey Writer");
    assert_eq!(
        single["commits"][0]["committer_email"],
        "build+bot@ifg.invalid"
    );
    let empty = owner.json(&[
        "-R",
        &public,
        "search",
        "commits",
        "--hash",
        &hash,
        "--author-name",
        "Casey",
    ]);
    assert_eq!(empty["total"], 0, "{empty}");
    assert_eq!(empty["commits"], json!([]));

    let scopes = owner.json(&[
        "search",
        "commits",
        "--scope-repo",
        &public,
        "--scope-repo",
        &go,
        "--tree",
        &tree,
        "--committer-email",
        "build+bot@ifg.invalid",
    ]);
    assert_eq!(scopes["total"], 1, "{scopes}");
    assert_eq!(scopes["results"][0]["repository"], public);
    assert_eq!(scopes["results"][0]["sha"], hash);
    let explicit_denied = reader.cli(&[
        "search",
        "commits",
        "--scope-repo",
        &public,
        "--scope-repo",
        &private,
        "--hash",
        &hash,
    ]);
    assert!(!explicit_denied.status.success());
    assert!(explicit_denied.stdout.is_empty());

    let q = format!("hash:{hash} author-name:\"Casey Writer\"");
    let owner_page = owner.json(&[
        "search",
        "commits",
        &q,
        "--owner",
        &owner.name,
        "--page",
        "2",
        "--limit",
        "1",
    ]);
    assert_eq!(owner_page["total"], 2, "{owner_page}");
    assert_eq!(owner_page["page"], 2);
    assert_eq!(owner_page["results"][0]["repository"], public);
    let reader_page = reader.json(&["search", "commits", &q, "--owner", &owner.name]);
    assert_eq!(reader_page["total"], 1, "{reader_page}");
    assert_eq!(reader_page["results"][0]["repository"], public);
}
