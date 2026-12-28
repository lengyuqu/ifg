//! Exercise the Issue and PR compatibility entry points with an exact CLI
//! build and a disposable IronForge server.

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

struct Forge {
    base: String,
    binary: PathBuf,
    work: TempDir,
}

struct Account {
    name: String,
    session: String,
    pat: String,
}

impl Forge {
    fn new() -> Self {
        let base = std::env::var("IFG_E2E_URL").expect("isolated IFG_E2E_URL");
        assert!(base.starts_with("http://127.0.0.1:"));
        assert!(std::env::var("IFG_E2E_PAT").unwrap_or_default().is_empty());
        let binary = PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("worktree CLI"));
        assert!(binary.is_absolute() && binary.is_file());
        Self {
            base,
            binary,
            work: TempDir::new().unwrap(),
        }
    }

    async fn api(
        &self,
        token: Option<&str>,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Value {
        let mut builder = Client::builder(&self.base).timeout(Duration::from_secs(20));
        if let Some(token) = token {
            builder = builder.token(Secret::new(token));
        }
        let payload = builder
            .build()
            .unwrap()
            .raw(method, path, body.as_ref())
            .await
            .unwrap_or_else(|error| panic!("{path}: {error}"));
        if payload.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&payload).unwrap()
        }
    }

    async fn account(&self, role: &str) -> Account {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 1_000_000_000;
        let name = format!("compat-{role}-{nonce}");
        let registered = self
            .api(
                None,
                Method::POST,
                "users/register",
                Some(json!({
                    "username": name, "email": format!("{name}@example.invalid"),
                    "password": format!("Temporary-Ifg!{nonce}")
                })),
            )
            .await;
        let session = registered["token"].as_str().unwrap().to_owned();
        let pat = self
            .api(
                Some(&session),
                Method::POST,
                "users/tokens",
                Some(json!({
                    "name":"issue-pr-compat", "scopes":"repo,user"
                })),
            )
            .await;
        Account {
            name,
            session,
            pat: pat["token"].as_str().unwrap().to_owned(),
        }
    }

    fn cli(&self, actor: &Account) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .current_dir(self.work.path())
            .env("IRONFORGE_URL", &self.base)
            .env("IRONFORGE_PAT", &actor.pat)
            .env("IRONFORGE_CONFIG_DIR", self.work.path())
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .arg("--no-input");
        command
    }

    fn json(&self, actor: &Account, args: &[&str]) -> Value {
        let result = self.cli(actor).args(args).arg("--json").output().unwrap();
        serde_json::from_str(&success(result, args)).unwrap()
    }

    fn git(&self, actor: &Account, path: &Path, args: &[&str]) -> String {
        let result = Command::new("git")
            .current_dir(path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", self.base),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", actor.pat),
            )
            .env("GIT_AUTHOR_NAME", "ifg Issue PR E2E")
            .env("GIT_AUTHOR_EMAIL", "compat@example.invalid")
            .env("GIT_COMMITTER_NAME", "ifg Issue PR E2E")
            .env("GIT_COMMITTER_EMAIL", "compat@example.invalid")
            .args(args)
            .output()
            .unwrap();
        success(result, args).trim().to_owned()
    }

    #[cfg(unix)]
    fn web(&self, actor: &Account, args: &[&str], expected: &str) -> String {
        // No opener on PATH. Verify the fallback URL, then fetch the real SPA.
        let output = self
            .cli(actor)
            .env("PATH", self.work.path())
            .args(args)
            .arg("--web")
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&output.stderr).contains("could not open a browser"));
        let url = success(output, args);
        assert_eq!(url, format!("{}{expected}\n", self.base));
        let html = success(
            Command::new("curl")
                .args(["-fsS", url.trim()])
                .output()
                .unwrap(),
            args,
        );
        assert!(html.contains("data-sveltekit-preload-data"));
        url.trim().to_owned()
    }
}

fn success(output: Output, args: &[&str]) -> String {
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn reject(output: Output, code: i32, message: &str) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(message), "{error}");
}

fn ids(values: &Value) -> Vec<i64> {
    let mut numbers: Vec<_> = values
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["number"].as_i64().unwrap())
        .collect();
    numbers.sort_unstable();
    numbers
}

#[tokio::test]
#[ignore = "requires the isolated IronForge image and exact ifg worktree binary"]
async fn issue_and_pr_compatibility() {
    let forge = Forge::new();
    let admin = forge.account("admin").await;
    let caps = forge
        .api(
            Some(&admin.session),
            Method::GET,
            "collaboration/capabilities",
            None,
        )
        .await;
    let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("expected IronForge commit");
    assert_eq!(caps["build_commit"], expected);
    assert_eq!(caps["build_dirty"], false);
    eprintln!("build_commit={expected} build_dirty=false");

    let owner = forge.account("owner").await;
    let reader = forge.account("reader").await;
    let repo = format!("{}/compat", owner.name);
    let alternate = format!("{}/other", owner.name);
    for name in ["compat", "other"] {
        forge.json(
            &owner,
            &["repo", "create", name, "--init", "--default-branch", "main"],
        );
    }
    forge
        .api(
            Some(&owner.pat),
            Method::POST,
            &format!("repos/{repo}/collaborators"),
            Some(json!({"username":reader.name,"permission":"read"})),
        )
        .await;
    assert_eq!(
        forge
            .json(&owner, &["repo", "list", &owner.name, "-L", "1"])
            .as_array()
            .unwrap()
            .len(),
        1
    );

    issues(&forge, &owner, &reader, &repo, &alternate).await;
    pulls(&forge, &owner, &repo);
}

async fn issues(forge: &Forge, owner: &Account, reader: &Account, repo: &str, alternate: &str) {
    let label = forge
        .api(
            Some(&owner.pat),
            Method::POST,
            &format!("repos/{repo}/labels"),
            Some(json!({"name":"needs attention","color":"ff1111"})),
        )
        .await;
    let milestone = forge
        .api(
            Some(&owner.pat),
            Method::POST,
            &format!("repos/{repo}/milestones"),
            Some(json!({"title":"Sprint & demo"})),
        )
        .await;
    assert!(label["id"].as_i64().is_some_and(|id| id > 0));
    assert!(milestone["id"].as_i64().is_some_and(|id| id > 0));
    for (index, title) in [
        "Needle & target",
        "Needle & decoy",
        "Child",
        "Blocker",
        "Blocked",
        "Second blocked",
    ]
    .into_iter()
    .enumerate()
    {
        let mut args = vec!["-R", repo, "issue", "create", "--title", title];
        if index == 0 {
            args.extend([
                "--label",
                "needs attention",
                "--milestone",
                "Sprint & demo",
                "--assignee",
                "@me",
                "--type",
                "bug",
            ]);
        }
        assert_eq!(forge.json(owner, &args)["number"], index + 1);
    }
    assert_eq!(
        forge.json(
            owner,
            &[
                "-R",
                alternate,
                "issue",
                "create",
                "--title",
                "Other repository"
            ]
        )["number"],
        1
    );

    let first = format!("{}/{repo}/issues/1/#discussion", forge.base);
    let second = format!("{}/{repo}/issues/2", forge.base);
    let other = format!("{}/{alternate}/issues/1", forge.base);
    assert_eq!(
        forge.json(reader, &["issue", "view", &first])["title"],
        "Needle & target"
    );
    reject(
        forge
            .cli(reader)
            .args(["issue", "edit", &first, "--title", "Forbidden"])
            .output()
            .unwrap(),
        4,
        "write access required",
    );
    reject(
        forge
            .cli(owner)
            .args(["issue", "edit", "1", &first, &other, "--title", "Rejected"])
            .output()
            .unwrap(),
        2,
        "target repository",
    );
    reject(
        forge
            .cli(owner)
            .args([
                "-R", alternate, "issue", "edit", &first, "--title", "Rejected",
            ])
            .output()
            .unwrap(),
        2,
        "target repository",
    );
    reject(
        forge
            .cli(owner)
            .args(["issue", "edit", "1", &second, "--add-blocking", &other])
            .output()
            .unwrap(),
        2,
        "target repository",
    );
    assert_eq!(
        forge.json(owner, &["issue", "view", &first])["title"],
        "Needle & target"
    );
    assert_eq!(
        forge.json(owner, &["issue", "view", &other])["title"],
        "Other repository"
    );

    forge.json(
        owner,
        &[
            "issue",
            "edit",
            "1",
            &second,
            "--body",
            "Same repository batch",
        ],
    );
    assert_eq!(
        forge.json(owner, &["issue", "view", &first])["body"],
        "Same repository batch"
    );
    assert_eq!(
        forge.json(owner, &["issue", "view", &second])["body"],
        "Same repository batch"
    );
    forge.json(
        owner,
        &["issue", "comment", &first, "--body", "Comment by URL"],
    );
    let with_comments = forge.json(owner, &["issue", "view", &first, "--comments"]);
    assert_eq!(with_comments["comments"][0]["body"], "Comment by URL");

    let links = |number| forge.json(owner, &["-R", repo, "issue", "relation", number]);
    let third = format!("{}/{repo}/issues/3", forge.base);
    let children = format!("2, {third}");
    forge.json(
        owner,
        &[
            "issue",
            "edit",
            &first,
            "--add-sub-issue",
            &children,
            "--add-blocking",
            "5",
            "--add-blocks",
            "6",
            "--add-blocked-by",
            "4",
        ],
    );
    assert_eq!(ids(&links("1")["children"]), [2, 3]);
    assert_eq!(ids(&links("1")["blocks"]), [5, 6]);
    assert_eq!(ids(&links("1")["blocked_by"]), [4]);
    assert_eq!(links("3")["parent"]["number"], 1);
    assert_eq!(ids(&links("5")["blocked_by"]), [1]);
    assert_eq!(ids(&links("4")["blocks"]), [1]);

    forge.json(
        owner,
        &[
            "issue",
            "edit",
            &first,
            "--remove-sub-issue",
            &children,
            "--remove-blocking",
            "5,6",
            "--remove-blocked-by",
            "4",
            "--remove-type",
        ],
    );
    let removed = links("1");
    for direction in ["children", "blocks", "blocked_by"] {
        assert!(ids(&removed[direction]).is_empty());
    }
    assert!(links("3")["parent"].is_null());
    assert!(ids(&links("5")["blocked_by"]).is_empty());
    assert!(forge.json(owner, &["issue", "view", &first])["issue_type"].is_null());

    forge.json(
        owner,
        &[
            "-R",
            repo,
            "issue",
            "create",
            "--title",
            "New blocker",
            "--blocking",
            "5,6",
            "--blocking",
            "4",
            "--blocked-by",
            &third,
        ],
    );
    assert_eq!(ids(&links("7")["blocks"]), [4, 5, 6]);
    assert_eq!(ids(&links("7")["blocked_by"]), [3]);

    assert_eq!(
        forge.json(
            owner,
            &["issue", "close", &first, "--comment", "Closed by URL"]
        )["state"],
        "closed"
    );
    let filtered = forge.json(
        owner,
        &[
            "-R", repo, "issue", "list", "--state", "closed", "-S", "Needle &", "-L", "1",
        ],
    );
    assert_eq!(ids(&filtered), [1]);
    #[cfg(unix)]
    {
        let route = format!(
            "/{repo}/issues?state=closed&q=Needle+%26&label_id={}&assignee={}&milestone={}",
            label["id"], owner.name, milestone["id"]
        );
        let url = forge.web(
            owner,
            &[
                "-R",
                repo,
                "issue",
                "list",
                "--state",
                "closed",
                "-S",
                "Needle &",
                "--label",
                "needs attention",
                "--assignee",
                "@me",
                "--milestone",
                "Sprint & demo",
            ],
            &route,
        );
        verify_rendered_page(
            forge,
            &url,
            "Needle &amp; target",
            Some("Needle &amp; decoy"),
        );
    }

    assert_eq!(
        forge.json(
            owner,
            &["issue", "reopen", &first, "--comment", "Reopened by URL"]
        )["state"],
        "open"
    );
    assert_eq!(
        forge
            .json(owner, &["-R", repo, "issue", "list", "-L", "1"])
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

fn pulls(forge: &Forge, owner: &Account, repo: &str) {
    let clone = forge.work.path().join("worktree");
    let remote = format!("{}/git/{repo}.git", forge.base);
    let git = |args: &[&str]| forge.git(owner, &clone, args);
    forge.git(owner, forge.work.path(), &["clone", &remote, "worktree"]);
    let base_head = git(&["rev-parse", "HEAD"]);
    let branch = "feature/compat";
    git(&["switch", "-c", branch]);
    let file = clone.join("change-for-compat.txt");
    std::fs::write(&file, "line one\n").unwrap();
    git(&["add", "change-for-compat.txt"]);
    git(&["commit", "-m", "compatibility first commit"]);
    git(&["push", "origin", branch]);
    let reviewed_head = git(&["rev-parse", "HEAD"]);
    let first = forge.json(
        owner,
        &[
            "-R",
            repo,
            "pr",
            "create",
            "--head",
            branch,
            "--base",
            "main",
            "--title",
            "Compatibility pull request",
        ],
    );
    let number = first["number"].as_i64().unwrap().to_string();
    let url = format!("{}/{repo}/pulls/{number}", forge.base);
    let listed = forge.json(owner, &["-R", repo, "pr", "list", "-L", "1"]);
    assert_eq!(ids(&listed), [number.parse::<i64>().unwrap()]);
    assert_eq!(
        forge.json(owner, &["pr", "view", &url])["head_sha"],
        reviewed_head
    );

    #[cfg(unix)]
    {
        let route = format!("/{repo}/pulls/{number}?tab=changes");
        let page = forge.web(owner, &["pr", "diff", &url], &route);
        forge.web(owner, &["-R", repo, "pr", "diff", branch], &route);
        verify_rendered_page(forge, &page, "change-for-compat.txt", None);
    }

    std::fs::write(file, "line one\nline two\n").unwrap();
    git(&["commit", "-am", "advance reviewed branch"]);
    git(&["push", "origin", branch]);
    let new_head = git(&["rev-parse", "HEAD"]);
    assert_ne!(new_head, reviewed_head);
    reject(
        forge
            .cli(owner)
            .args([
                "pr",
                "merge",
                &url,
                "--merge",
                "--match-head-commit",
                &reviewed_head,
                "--json",
            ])
            .output()
            .unwrap(),
        1,
        "REF_ADVANCED",
    );
    assert_eq!(
        git(&["ls-remote", "origin", "refs/heads/main"]),
        format!("{base_head}\trefs/heads/main")
    );
    assert_eq!(forge.json(owner, &["pr", "view", &url])["state"], "open");
    assert_eq!(
        git(&["ls-remote", "origin", &format!("refs/heads/{branch}")]),
        format!("{new_head}\trefs/heads/{branch}")
    );

    forge.json(
        owner,
        &[
            "pr",
            "merge",
            &url,
            "--merge",
            "--match-head-commit",
            &new_head,
        ],
    );
    let merged = forge.json(owner, &["pr", "view", &url]);
    assert_eq!(merged["state"], "merged");
    assert_eq!(merged["head_sha"], new_head);
    git(&["fetch", "origin", "main"]);
    assert_eq!(
        git(&["rev-parse", "FETCH_HEAD"]),
        merged["merge_commit_sha"].as_str().unwrap()
    );
    git(&["merge-base", "--is-ancestor", &new_head, "FETCH_HEAD"]);

    #[cfg(unix)]
    {
        let page = forge.web(
            owner,
            &["-R", repo, "pr", "list", "--state", "merged"],
            &format!("/{repo}/pulls?state=merged"),
        );
        verify_rendered_page(forge, &page, "Compatibility pull request", None);
    }
}

#[cfg(unix)]
fn verify_rendered_page(forge: &Forge, url: &str, expected: &str, excluded: Option<&str>) {
    let Some(chrome) = std::env::var_os("IFG_TEST_CHROME") else {
        return;
    };
    let profile = tempfile::tempdir_in(forge.work.path()).unwrap();
    let output = Command::new(chrome)
        .args([
            "--headless",
            "--no-first-run",
            "--disable-background-networking",
            "--disable-gpu",
            "--virtual-time-budget=8000",
            "--dump-dom",
        ])
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .arg(url)
        .output()
        .unwrap();
    let html = success(output, &["chrome", url]);
    assert!(html.contains(expected), "rendered {url} lacks {expected:?}");
    if let Some(excluded) = excluded {
        assert!(
            !html.contains(excluded),
            "rendered {url} contains {excluded:?}"
        );
    }
    eprintln!("rendered {url}");
}
