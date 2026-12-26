//! Query filters against a fresh, isolated IronForge service.

use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Account {
    url: String,
    name: String,
    id: i64,
    pat: String,
    client: Client,
    config: TempDir,
}

impl Account {
    async fn register(tag: &str) -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("isolated IFG_E2E_URL");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("filters-{tag}-{}", nanos % 1_000_000_000);
        let anonymous = Client::builder(&url)
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap();
        let registered: Value = anonymous
            .send(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username":name,
                    "email":format!("{name}@example.invalid"),
                    "password":"Disposable-G7!x8",
                })),
            )
            .await
            .unwrap();
        let session = Client::builder(&url)
            .token(Secret::new(
                registered["token"].as_str().unwrap().to_string(),
            ))
            .build()
            .unwrap();
        let id = session.users().me().await.unwrap().id;
        let token: Value = session
            .send(
                Method::POST,
                "users/tokens",
                Some(&json!({"name":"filters-test","scopes":"repo,user"})),
            )
            .await
            .unwrap();
        let pat = token["token"].as_str().unwrap().to_owned();
        let client = Client::builder(&url)
            .token(Secret::new(pat.clone()))
            .build()
            .unwrap();
        let config = tempfile::tempdir().unwrap();
        Self {
            url,
            name,
            id,
            pat,
            client,
            config,
        }
    }

    async fn api(&self, method: Method, path: &str, data: Value) -> Value {
        let response = self
            .client
            .raw(method, path, (!data.is_null()).then_some(&data))
            .await
            .unwrap_or_else(|error| panic!("{path}: {error}"));
        if response.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&response).unwrap()
        }
    }

    async fn verify_server(&self, repo: &str) {
        let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("full IronForge build SHA");
        assert_eq!(expected.len(), 40);
        // A freshly built client never reuses a connection from before
        // the optional server restart.
        let probe = Client::builder(&self.url)
            .token(Secret::new(self.pat.clone()))
            .build()
            .unwrap();
        let build: Value = probe
            .send(
                Method::GET,
                &format!("repos/{repo}/collaboration/capabilities"),
                None,
            )
            .await
            .expect("build provenance from the isolated server");
        assert_eq!(build["build_commit"], expected);
        assert_eq!(build["build_dirty"], false);
        eprintln!("build_commit={expected} build_dirty=false");
    }

    fn run_at(&self, config: &Path, args: &[&str]) -> Output {
        Command::new(
            std::env::var_os("CARGO_BIN_EXE_ifg").expect("local, freshly built ifg binary"),
        )
        .env("IRONFORGE_URL", &self.url)
        .env("IRONFORGE_PAT", &self.pat)
        .env("IRONFORGE_CONFIG_DIR", config)
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .env_remove("IFG_NO_INPUT")
        .args(args)
        .output()
        .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.run_at(self.config.path(), args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    async fn repo(&self, name: &str) -> String {
        self.api(
            Method::POST,
            "repos",
            json!({
                "name":name, "is_private":true, "auto_init":true, "default_branch":"main",
            }),
        )
        .await;
        format!("{}/{name}", self.name)
    }

    async fn issue(&self, repo: &str, title: &str) -> Value {
        self.api(
            Method::POST,
            &format!("repos/{repo}/issues"),
            json!({"title":title, "assignees":[self.name]}),
        )
        .await
    }
}

fn git(account: &Account, location: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(location)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!(
                "http.{}/git/.extraHeader",
                account.url.trim_end_matches('/')
            ),
        )
        .env(
            "GIT_CONFIG_VALUE_0",
            format!("Authorization: Bearer {}", account.pat),
        )
        .env("GIT_AUTHOR_NAME", "Original Author")
        .env("GIT_AUTHOR_EMAIL", "author@example.invalid")
        .env("GIT_AUTHOR_DATE", "2026-12-24T01:30:00+02:00")
        .env("GIT_COMMITTER_NAME", "Different Committer")
        .env("GIT_COMMITTER_EMAIL", "committer@example.invalid")
        .env("GIT_COMMITTER_DATE", "2026-12-25T01:30:00-02:00")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

#[tokio::test]
#[ignore = "requires an isolated IronForge service with clean build provenance"]
async fn project_filters_remain_stable_across_transfer_and_dashboard_exclusion() {
    let owner = Account::register("owner").await;
    let viewer = Account::register("viewer").await;
    let source = owner.repo("source").await;
    owner.verify_server(&source).await;
    let target = owner.repo("target").await;
    for repo in [&source, &target] {
        owner
            .api(
                Method::POST,
                &format!("repos/{repo}/collaborators"),
                json!({"user_id":viewer.id,"permission":"write"}),
            )
            .await;
    }
    let personal = owner.json(&["projects", "create", "Planning", "--json"]);
    let personal_id = personal["id"].to_string();
    let org = format!("org-{}", owner.id);
    owner
        .api(
            Method::POST,
            "orgs",
            json!({"name":org,"display_name":"Filters test"}),
        )
        .await;
    let organization = owner.json(&["projects", "--org", &org, "create", "Planning", "--json"]);
    let org_id = organization["id"].to_string();

    let linked = owner.issue(&source, "source linked").await;
    owner.issue(&target, "target linked").await;
    owner
        .api(
            Method::POST,
            &format!("repos/{source}/issues/1/comments"),
            json!({"body":"reviewed 含有原文 and 100%"}),
        )
        .await;
    owner.json(&[
        "projects",
        "item",
        "add",
        &personal_id,
        &source,
        "--type",
        "issue",
        "--number",
        "1",
        "--json",
    ]);
    owner.json(&[
        "projects", "--org", &org, "item", "add", &org_id, &target, "--type", "issue", "--number",
        "1", "--json",
    ]);
    let mine = owner.json(&[
        "search",
        "issues",
        "100%",
        "--project",
        "name:Planning",
        "--commenter",
        "@me",
        "--comments",
        "1",
        "--match",
        "comments",
        "--save-filter",
        "planning",
        "--json",
    ]);
    assert_eq!(mine["results"][0]["id"], linked["id"]);
    let other_namespace = owner.json(&[
        "search",
        "issues",
        "--project",
        "name:Planning",
        "--project-org",
        &org,
        "--json",
    ]);
    assert_eq!(other_namespace["total"], 1);
    assert_eq!(other_namespace["results"][0]["repo_name"], "target");
    let duplicate = owner.run_at(
        owner.config.path(),
        &[
            "search",
            "issues",
            "--state",
            "closed",
            "--save-filter",
            "planning",
            "--json",
        ],
    );
    assert!(!duplicate.status.success());
    assert!(duplicate.stdout.is_empty());
    let other_account = viewer.run_at(
        owner.config.path(),
        &["search", "issues", "--use-filter", "planning", "--json"],
    );
    assert_eq!(other_account.status.code(), Some(8));
    assert!(other_account.stdout.is_empty());

    let dashboard = owner.json(&[
        "status",
        "--exclude",
        &source,
        "--save-filter",
        "other-work",
        "--json",
    ]);
    assert_eq!(dashboard["sections"]["assigned_issues"]["total"], 1);
    assert_eq!(dashboard["repositories"][0]["repository"], target);
    assert_eq!(
        owner.json(&["status", "--use-filter", "other-work", "--json"]),
        dashboard
    );
    let hidden = viewer.json(&[
        "search",
        "issues",
        "--owner",
        &owner.name,
        "--no-project",
        "--json",
    ]);
    assert_eq!(hidden["total"], 2);

    owner.json(&[
        "issue", "transfer", "1", &target, "-R", &source, "--yes", "--json",
    ]);
    let moved = owner.json(&["search", "issues", "--use-filter", "planning", "--json"]);
    assert_eq!(moved["total"], 1);
    assert_eq!(moved["results"][0]["id"], linked["id"]);
    assert_eq!(moved["results"][0]["repo_name"], "target");
    owner
        .api(
            Method::DELETE,
            &format!("repos/{target}/collaborators/{}", viewer.id),
            Value::Null,
        )
        .await;
    assert_eq!(
        viewer.json(&[
            "search",
            "issues",
            "--owner",
            &owner.name,
            "--no-project",
            "--json"
        ])["total"],
        0
    );
}

#[tokio::test]
#[ignore = "requires an isolated IronForge service with clean build provenance and Git"]
async fn bounded_code_and_commit_filters_use_real_git_objects() {
    let account = Account::register("git").await;
    let first = account.repo("first").await;
    account.verify_server(&first).await;
    let second = account.repo("second").await;
    let work = tempfile::tempdir().unwrap();
    for (index, repo) in [&first, &second].into_iter().enumerate() {
        let dir = format!("work-{index}");
        let url = format!("{}/git/{repo}.git", account.url);
        git(&account, work.path(), &["clone", "-q", &url, &dir]);
        let checkout = work.path().join(dir);
        let parent = git(&account, &checkout, &["rev-parse", "HEAD"]);
        std::fs::write(checkout.join("pattern.rs"), "一行\npattern\n").unwrap();
        std::fs::write(checkout.join("pattern.py"), "pattern\n").unwrap();
        git(&account, &checkout, &["add", "."]);
        git(
            &account,
            &checkout,
            &["commit", "-qm", "query-filter signature"],
        );
        git(&account, &checkout, &["push", "-q", "origin", "main"]);

        let single = account.json(&[
            "search",
            "commits",
            "query-filter",
            "-R",
            repo,
            "--author-email",
            "AUTHOR@example.invalid",
            "--committer",
            "Different",
            "--author-date",
            "2026-12-23",
            "--committer-date",
            "2026-12-25",
            "--parent",
            &parent,
            "--merge",
            "false",
            "--json",
        ]);
        assert_eq!(single["total"], 1);
        assert_eq!(
            single["commits"][0]["committer_email"],
            "committer@example.invalid"
        );
        let path = account.json(&[
            "search",
            "code",
            "pattern",
            "-R",
            repo,
            "--match",
            "path",
            "--extension",
            ".rs",
            "--size",
            ">10",
            "--json",
        ]);
        assert_eq!(path.as_array().unwrap().len(), 1);
        assert_eq!(path[0]["match_location"], "path");
        assert!(path[0]["line"].is_null());
    }

    let code = account.json(&[
        "search",
        "code",
        "pattern",
        "--scope-repo",
        &first,
        "--scope-repo",
        &second,
        "--extension",
        "rs",
        "--match",
        "both",
        "--json",
    ]);
    assert_eq!(code["total"], 2);
    for row in code["results"].as_array().unwrap() {
        assert_eq!(row["line"], 2);
        assert_eq!(row["match_location"], "both");
    }
    let commits = account.json(&[
        "search",
        "commits",
        "query-filter",
        "--scope-repo",
        &first,
        "--scope-repo",
        &second,
        "--author-date",
        "2026-12-23",
        "--committer-date",
        "2026-12-25",
        "--json",
    ]);
    assert_eq!(commits["total"], 2);

    let checkout = work.path().join("work-0");
    git(&account, &checkout, &["checkout", "-qb", "extra"]);
    std::fs::write(checkout.join("extra.txt"), "merge test").unwrap();
    git(&account, &checkout, &["add", "extra.txt"]);
    git(&account, &checkout, &["commit", "-qm", "extra change"]);
    git(&account, &checkout, &["checkout", "-q", "main"]);
    git(
        &account,
        &checkout,
        &["merge", "--no-ff", "-qm", "query-filter merge", "extra"],
    );
    git(&account, &checkout, &["push", "-q", "origin", "main"]);
    let merges = account.json(&[
        "search",
        "commits",
        "query-filter merge",
        "-R",
        &first,
        "--merge",
        "--json",
    ]);
    assert_eq!(merges["total"], 1);
    assert_eq!(merges["commits"][0]["parents"].as_array().unwrap().len(), 2);
}

async fn await_size(account: &Account, repo: &str, bytes: u64) {
    let raw = bytes.to_string();
    for _ in 0..60 {
        let output = account.run_at(
            account.config.path(),
            &["search", "repos", "-R", repo, "--size", &raw, "--json"],
        );
        if output.status.success() {
            let page: Value = serde_json::from_slice(&output.stdout).unwrap();
            if page["total"] == 1 {
                assert!(page["applied_filters"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("size")));
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("repository default-branch size did not become available");
}

fn tree_bytes(account: &Account, checkout: &Path) -> u64 {
    git(
        account,
        checkout,
        &[
            "ls-tree",
            "-r",
            "--format=%(objectmode) %(objectsize)",
            "HEAD",
        ],
    )
    .lines()
    .filter_map(|line| {
        let (mode, bytes) = line.split_once(' ')?;
        matches!(mode, "100644" | "100755").then(|| bytes.parse::<u64>().unwrap())
    })
    .sum()
}

#[tokio::test]
#[ignore = "requires an isolated IronForge service with clean build provenance and Git"]
async fn default_branch_size_is_sampled_rechecked_and_preserved_across_restart() {
    let account = Account::register("size").await;
    let repo = account.repo("observed").await;
    account.verify_server(&repo).await;
    account
        .api(
            Method::POST,
            "repos",
            json!({"name":"uninitialized","auto_init":false}),
        )
        .await;
    let empty = format!("{}/uninitialized", account.name);
    assert_eq!(
        account.json(&["search", "repos", "-R", &empty, "--size", "0", "--json"])["total"],
        0
    );

    let root = tempfile::tempdir().unwrap();
    let url = format!("{}/git/{repo}.git", account.url);
    git(&account, root.path(), &["clone", "-q", &url, "work"]);
    let checkout = root.path().join("work");
    let initial = tree_bytes(&account, &checkout);
    await_size(&account, &repo, initial).await;

    // Add the same blob at two paths. The Git tree accounts for both.
    std::fs::write(checkout.join("first"), b"abcde").unwrap();
    std::fs::write(checkout.join("second"), b"abcde").unwrap();
    git(&account, &checkout, &["add", "first", "second"]);
    git(
        &account,
        &checkout,
        &["commit", "-qm", "new default-branch size"],
    );
    git(&account, &checkout, &["push", "-q", "origin", "main"]);
    let updated = tree_bytes(&account, &checkout);
    assert_eq!(updated, initial + 10);
    await_size(&account, &repo, updated).await;
    assert_eq!(
        account.json(&[
            "search",
            "repos",
            "-R",
            &repo,
            "--size",
            &initial.to_string(),
            "--json"
        ])["total"],
        0
    );

    if let Ok(container) = std::env::var("IFG_QUERY_FILTERS_RESTART_CONTAINER") {
        let label = Command::new("docker")
            .args([
                "inspect",
                "--format",
                "{{index .Config.Labels \"com.openai.ifg.query-filters-test\"}}",
                &container,
            ])
            .output()
            .unwrap();
        assert!(label.status.success());
        assert_eq!(String::from_utf8_lossy(&label.stdout).trim(), "true");
        assert!(Command::new("docker")
            .args(["restart", &container])
            .status()
            .unwrap()
            .success());
        await_size(&account, &repo, updated).await;
        account.verify_server(&repo).await;
    }
}
