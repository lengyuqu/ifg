//! Owner-scoped searches using an isolated IronForge and the worktree CLI.

use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Actor {
    username: String,
    id: i64,
    url: String,
    pat: String,
    api: Client,
    work: TempDir,
}

impl Actor {
    async fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        assert!(std::env::var_os("IFG_E2E_PAT").is_none());
        let url = std::env::var("IFG_E2E_URL").expect("disposable loopback IronForge");
        assert!(url.starts_with("http://127.0.0.1:"));
        let username = format!(
            "p215-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let client = Client::builder(&url).build().unwrap();
        let registered: Value = client
            .send(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username": username,
                    "email": format!("{username}@ifg.invalid"),
                    "password": "Zq7!Pass-p215-e2e",
                })),
            )
            .await
            .expect("register fixture actor");
        let session = Client::builder(&url)
            .token(Secret::new(registered["token"].as_str().unwrap()))
            .build()
            .unwrap();
        let actor: Value = session.send(Method::GET, "users/me", None).await.unwrap();
        let pat: Value = session
            .send(
                Method::POST,
                "users/tokens",
                Some(&json!({"name":"owner-search-fixture","scopes":"repo,user"})),
            )
            .await
            .expect("create fixture PAT");
        let pat = pat["token"].as_str().unwrap().to_owned();
        let api = Client::builder(&url)
            .token(Secret::new(pat.clone()))
            .build()
            .unwrap();
        Self {
            username,
            id: actor["id"].as_i64().unwrap(),
            url,
            pat,
            api,
            work: TempDir::new().unwrap(),
        }
    }

    async fn request(&self, method: Method, route: &str, body: Option<Value>) -> Value {
        let data = self
            .api
            .raw(method, route, body.as_ref())
            .await
            .unwrap_or_else(|error| panic!("request {route}: {error}"));
        if data.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&data).unwrap()
        }
    }

    async fn repo(&self, org: Option<&str>, name: &str, private: bool) -> String {
        let created = self
            .request(
                Method::POST,
                "repos",
                Some(json!({"name":name, "org":org,"is_private":private, "auto_init":false})),
            )
            .await;
        assert_eq!(created["name"], name);
        format!("{}/{name}", org.unwrap_or(&self.username))
    }

    fn run(&self, args: &[&str]) -> assert_cmd::assert::Assert {
        let binary = std::env::var_os("CARGO_BIN_EXE_ifg").expect("worktree ifg binary");
        assert!(Path::new(&binary).is_absolute());
        assert_cmd::Command::new(binary)
            .current_dir(self.work.path())
            .env("XDG_CONFIG_HOME", self.work.path())
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &self.pat)
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .timeout(Duration::from_secs(70))
            .args(args)
            .assert()
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.run(args).success();
        serde_json::from_slice(&output.get_output().stdout).unwrap()
    }

    fn git(&self, dir: &Path, args: &[&str], epoch: u64, input: Option<&str>) {
        let date = format!("{epoch} +0000");
        let mut command = Command::new("git");
        command
            .current_dir(dir)
            .envs([
                ("GIT_AUTHOR_NAME", "ifg-owner-search"),
                ("GIT_AUTHOR_EMAIL", "owner-search@ifg.invalid"),
                ("GIT_COMMITTER_NAME", "ifg-owner-search"),
                ("GIT_COMMITTER_EMAIL", "owner-search@ifg.invalid"),
                ("GIT_AUTHOR_DATE", &date),
                ("GIT_COMMITTER_DATE", &date),
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_TERMINAL_PROMPT", "0"),
            ])
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", self.url),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.pat),
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .args(args);
        if input.is_some() {
            command.stdin(Stdio::piped());
        }
        let mut child = command.spawn().unwrap();
        if let Some(input) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr),
        );
    }

    fn seed(&self, repo: &str, branch: &str, epoch: u64, history: bool) {
        let local = TempDir::new().unwrap();
        let dir = local.path();
        let url = format!("{}/git/{repo}.git", self.url);
        self.git(
            dir,
            &["init", "-q", "--initial-branch", branch],
            epoch,
            None,
        );
        if history {
            let mut commits = String::new();
            for index in 1..=2001 {
                let date = epoch + index;
                commits.push_str(&format!(
                    "commit refs/heads/{branch}\nmark :{index}\ncommitter ifg-owner-search <owner-search@ifg.invalid> {date} +0000\ndata 12\nfixture hit\n"
                ));
                if index > 1 {
                    commits.push_str(&format!("from :{}\n", index - 1));
                }
                commits.push('\n');
            }
            commits.push_str("done\n");
            self.git(dir, &["fast-import", "--quiet"], epoch, Some(&commits));
        } else {
            std::fs::write(dir.join("same.rs"), "// owner search fixture hit\n").unwrap();
            self.git(dir, &["add", "same.rs"], epoch, None);
            self.git(
                dir,
                &["commit", "-qm", "owner search fixture hit"],
                epoch,
                None,
            );
        }
        self.git(dir, &["push", "-q", &url, branch], epoch, None);
    }
}

fn assert_empty(value: Value) {
    assert_eq!(value["total"], 0, "{value}");
    assert_eq!(value["results"], json!([]), "{value}");
    assert_eq!(value["truncated"], false, "{value}");
}

#[tokio::test]
#[ignore = "requires a disposable IronForge built with guarded empty-repository search"]
async fn owner_search_covers_user_org_private_access_ordering_and_refs() {
    let owner = Actor::new("owner").await;
    let reader = Actor::new("reader").await;
    let org = format!("{}-org", owner.username);
    owner
        .request(
            Method::POST,
            "orgs",
            Some(json!({"name":org,"visibility":"private"})),
        )
        .await;
    let alice_private = owner.repo(None, "personal-private", true).await;
    owner.seed(&alice_private, "main", 1_700_000_002, false);
    let capabilities = owner
        .request(
            Method::GET,
            &format!("repos/{alice_private}/collaboration/capabilities"),
            None,
        )
        .await;
    let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("exact server build");
    assert_eq!(capabilities["build_commit"], expected);
    assert_eq!(capabilities["build_dirty"], false);
    println!("owner search build_commit={expected}, build_dirty=false");

    for kind in ["code", "commits"] {
        assert_empty(reader.json(&[
            "search",
            kind,
            "fixture hit",
            "--owner",
            &owner.username,
            "--json",
        ]));
    }
    owner
        .request(
            Method::POST,
            &format!("repos/{alice_private}/collaborators"),
            Some(json!({"username":reader.username,"permission":"read"})),
        )
        .await;
    for kind in ["code", "commits"] {
        let hits = reader.json(&[
            "search",
            kind,
            "fixture hit",
            "--owner",
            &owner.username,
            "--json",
        ]);
        assert_eq!(hits["total"], 1, "{hits}");
        assert_eq!(hits["results"][0]["repository"], alice_private);
    }
    owner
        .request(
            Method::DELETE,
            &format!("repos/{alice_private}/collaborators/{}", reader.id),
            None,
        )
        .await;
    for kind in ["code", "commits"] {
        assert_empty(reader.json(&[
            "search",
            kind,
            "fixture hit",
            "--owner",
            &owner.username,
            "--json",
        ]));
    }

    let a = owner.repo(Some(&org), "alpha", true).await;
    let z = owner.repo(Some(&org), "zeta", true).await;
    owner.seed(&a, "main", 1_700_000_003, false);
    owner.seed(&z, "main", 1_700_000_001, false);
    for index in 0..7 {
        owner
            .repo(Some(&org), &format!("unborn-{index}"), true)
            .await;
    }
    let code = owner.json(&[
        "search",
        "code",
        "fixture hit",
        "--owner",
        &org,
        "--extension",
        "rs",
        "--json",
    ]);
    assert_eq!(code["total"], 2, "{code}");
    assert_eq!(code["results"][0]["repository"], a);
    assert_eq!(code["results"][1]["repository"], z);
    assert_eq!(code["results"][0]["file_path"], "same.rs");
    assert_eq!(code["results"][1]["file_path"], "same.rs");
    assert_eq!(code["truncated"], false);
    let commits = owner.json(&[
        "search",
        "commits",
        "fixture hit order:asc",
        "--owner",
        &org,
        "--limit",
        "1",
        "--author-email",
        "owner-search@ifg.invalid",
        "--json",
    ]);
    assert_eq!(commits["total"], 2, "{commits}");
    assert_eq!(commits["results"][0]["repository"], z);
    let page = owner.json(&[
        "search",
        "commits",
        "fixture hit",
        "--owner",
        &org,
        "--order",
        "asc",
        "--limit",
        "1",
        "--page",
        "2",
        "--items",
        "--json",
    ]);
    assert_eq!(page[0]["repository"], a);

    for kind in ["code", "commits"] {
        assert_empty(reader.json(&["search", kind, "fixture hit", "--owner", &org, "--json"]));
        owner
            .run(&[
                "search",
                kind,
                "fixture hit",
                "--owner",
                &org,
                "--ref",
                "absent",
                "--json",
            ])
            .code(8)
            .stdout("");
    }
    let alternate = owner.repo(Some(&org), "unborn-default", true).await;
    owner.seed(&alternate, "alternate", 1_700_000_004, false);
    for kind in ["code", "commits"] {
        owner
            .run(&["search", kind, "fixture hit", "--owner", &org, "--json"])
            .code(8)
            .stdout("");
    }
}

#[tokio::test]
#[ignore = "requires a disposable IronForge and a real history exceeding its scan limit"]
async fn owner_commit_search_rejects_truncated_git_history() {
    let owner = Actor::new("history").await;
    let repo = owner.repo(None, "history", true).await;
    owner.seed(&repo, "main", 1_700_000_000, true);
    let output = owner
        .run(&[
            "search",
            "commits",
            "fixture hit",
            "--owner",
            &owner.username,
            "--json",
        ])
        .failure()
        .stdout("");
    assert!(String::from_utf8_lossy(&output.get_output().stderr).contains("history scan budget"));
}
