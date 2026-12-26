//! A-group projects contract against an isolated, commit-pinned IronForge.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Instance {
    url: String,
    binary: PathBuf,
    build_commit: String,
    prefix: String,
}

struct Account {
    id: i64,
    username: String,
    client: Client,
    pat: String,
    config: TempDir,
}

impl Instance {
    fn from_environment() -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("set the temporary loopback IFG_E2E_URL");
        let port = url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|port| port.parse::<u16>().ok());
        assert!(
            port.is_some_and(|port| port > 0),
            "use a loopback HTTP port"
        );
        assert!(
            std::env::var_os("IFG_E2E_PAT").is_none(),
            "remove IFG_E2E_PAT"
        );
        let binary = PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("set ifg path"));
        assert!(binary.is_absolute() && binary.is_file());
        let build_commit = std::env::var("IFG_E2E_BUILD_COMMIT").expect("set IronForge commit");
        assert_eq!(build_commit.len(), 40);
        assert!(build_commit.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Self {
            url,
            binary,
            build_commit,
            prefix: format!("p2a-{stamp:x}"),
        }
    }

    fn client(&self, token: Option<&str>) -> Client {
        let mut builder = Client::builder(&self.url)
            .user_agent("ifg-p2-org-projects-test")
            .timeout(Duration::from_secs(20));
        if let Some(token) = token {
            builder = builder.token(Secret::new(token));
        }
        builder.build().unwrap()
    }

    async fn account(&self, suffix: &str) -> Account {
        let username = format!("{}-{suffix}", self.prefix);
        let registration = request(
            &self.client(None),
            Method::POST,
            "users/register",
            Some(json!({
                "username": username,
                "email": format!("{username}@ifg.invalid"),
                "password": format!("Temporary-A9-{username}!")
            })),
            201,
        )
        .await;
        let session = self.client(Some(registration["token"].as_str().unwrap()));
        let caps = request(
            &session,
            Method::GET,
            "collaboration/capabilities",
            None,
            200,
        )
        .await;
        assert_eq!(caps["build_commit"], self.build_commit);
        assert_eq!(caps["build_dirty"], false);
        let token = request(
            &session,
            Method::POST,
            "users/tokens",
            Some(json!({"name": "org-projects-e2e", "scopes": "repo,user"})),
            201,
        )
        .await;
        let pat = token["token"].as_str().unwrap().to_owned();
        let client = self.client(Some(&pat));
        let me = request(&client, Method::GET, "users/me", None, 200).await;
        Account {
            id: id(&me),
            username,
            client,
            pat,
            config: TempDir::new().unwrap(),
        }
    }

    fn cli(&self, account: &Account, args: &[&str], code: i32) -> Value {
        let output = Command::new(&self.binary)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env(
                "SystemRoot",
                std::env::var_os("SystemRoot").unwrap_or_default(),
            )
            .env("IRONFORGE_CONFIG_DIR", account.config.path())
            .env("XDG_CONFIG_HOME", account.config.path())
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &account.pat)
            .current_dir(account.config.path())
            .args(["--no-input", "--json"])
            .args(args)
            .output()
            .expect("run the A-group ifg");
        assert_eq!(
            output.status.code(),
            Some(code),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        if code == 0 {
            serde_json::from_slice(&output.stdout).expect("structured result")
        } else {
            assert!(output.stdout.is_empty(), "failed command returned results");
            serde_json::from_str(
                String::from_utf8_lossy(&output.stderr)
                    .lines()
                    .last()
                    .expect("structured error"),
            )
            .expect("error JSON")
        }
    }
}

async fn request(
    client: &Client,
    method: Method,
    path: &str,
    body: Option<Value>,
    expected: u16,
) -> Value {
    match client
        .raw_response(method.clone(), path, body.as_ref())
        .await
    {
        Ok(response) => {
            assert_eq!(response.status().as_u16(), expected, "{method} {path}");
            let bytes = response.bytes().await.unwrap();
            if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap()
            }
        }
        Err(error) => {
            assert_eq!(error.status(), Some(expected), "{method} {path}: {error}");
            Value::Null
        }
    }
}

fn id(value: &Value) -> i64 {
    value["id"].as_i64().expect("stable ID")
}

async fn org(client: &Client, slug: &str) -> Value {
    request(
        client,
        Method::POST,
        "orgs",
        Some(json!({"name": slug, "visibility": "private"})),
        201,
    )
    .await
}

async fn add_member(owner: &Account, slug: &str, account: &Account, role: &str) {
    request(
        &owner.client,
        Method::POST,
        &format!("orgs/{slug}/members"),
        Some(json!({"user_id": account.id, "role": role})),
        201,
    )
    .await;
}

async fn repo(owner: &Account, name: &str) -> String {
    request(
        &owner.client,
        Method::POST,
        "repos",
        Some(json!({"name": name, "is_private": true, "auto_init": true})),
        201,
    )
    .await;
    format!("{}/{name}", owner.username)
}

async fn grant_repo(owner: &Account, repo: &str, account: &Account, permission: &str) {
    request(
        &owner.client,
        Method::POST,
        &format!("repos/{repo}/collaborators"),
        Some(json!({"user_id": account.id, "permission": permission})),
        201,
    )
    .await;
}

fn git(instance: &Instance, owner: &Account, dir: &Path, args: &[&str]) {
    let result = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env(
            "SystemRoot",
            std::env::var_os("SystemRoot").unwrap_or_default(),
        )
        .env(
            "GIT_CONFIG_GLOBAL",
            owner.config.path().join("empty-git-config"),
        )
        .envs([
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_AUTHOR_NAME", "ifg-e2e"),
            ("GIT_AUTHOR_EMAIL", "ifg-e2e@example.invalid"),
            ("GIT_COMMITTER_NAME", "ifg-e2e"),
            ("GIT_COMMITTER_EMAIL", "ifg-e2e@example.invalid"),
            ("GIT_CONFIG_COUNT", "1"),
        ])
        .env(
            "GIT_CONFIG_KEY_0",
            format!("http.{}/git/.extraHeader", instance.url),
        )
        .env(
            "GIT_CONFIG_VALUE_0",
            format!("Authorization: Bearer {}", owner.pat),
        )
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run isolated git operation");
    assert!(
        result.status.success(),
        "git operation failed: {:?}",
        args[0]
    );
}

async fn pull_request(instance: &Instance, owner: &Account, repo: &str) -> Value {
    let root = TempDir::new().unwrap();
    let url = format!("{}/git/{repo}.git", instance.url);
    git(instance, owner, root.path(), &["clone", &url, "repo"]);
    let work = root.path().join("repo");
    git(instance, owner, &work, &["switch", "-c", "test-change"]);
    std::fs::write(work.join("change.txt"), "test change\n").unwrap();
    git(instance, owner, &work, &["add", "change.txt"]);
    git(
        instance,
        owner,
        &work,
        &["commit", "-m", "Test project link"],
    );
    git(instance, owner, &work, &["push", "origin", "test-change"]);
    request(
        &owner.client,
        Method::POST,
        &format!("repos/{repo}/pulls"),
        Some(json!({"title":"Same-number PR", "head":"test-change", "base":"main"})),
        201,
    )
    .await
}

#[tokio::test]
#[ignore = "requires a disposable commit-pinned IronForge"]
async fn organization_scope_roles_transfer_and_visible_pagination() {
    let instance = Instance::from_environment();
    let owner = instance.account("owner").await;
    let editor = instance.account("editor").await;
    let viewer = instance.account("viewer").await;
    let outsider = instance.account("outside").await;
    let alpha = format!("{}-alpha", instance.prefix);
    let beta = format!("{}-beta", instance.prefix);
    let alpha_org = org(&owner.client, &alpha).await;
    let beta_org = org(&owner.client, &beta).await;
    add_member(&owner, &alpha, &viewer, "member").await;
    add_member(&owner, &alpha, &editor, "member").await;

    let personal = instance.cli(&owner, &["projects", "create", "42"], 0);
    let shared = instance.cli(&owner, &["projects", "create", "42", "--org", &alpha], 0);
    let other = instance.cli(&owner, &["projects", "create", "42", "--org", &beta], 0);
    assert_eq!(shared["organization_id"], id(&alpha_org));
    assert_eq!(other["organization_id"], id(&beta_org));
    let selector = format!("id:{}", id(&shared));
    let personal_selector = format!("id:{}", id(&personal));
    assert_eq!(
        instance.cli(&owner, &["projects", "view", "name:42"], 0)["id"],
        personal["id"]
    );
    assert_eq!(
        instance.cli(&owner, &["projects", "view", "name:42", "--org", &alpha], 0)["id"],
        shared["id"]
    );
    instance.cli(
        &owner,
        &["projects", "close", &personal_selector, "--org", &alpha],
        8,
    );
    instance.cli(&owner, &["projects", "close", &selector, "--org", &beta], 8);

    for (account, role) in [(&viewer, "viewer"), (&editor, "editor")] {
        instance.cli(
            &owner,
            &[
                "projects",
                "role",
                "set",
                &selector,
                &account.username,
                role,
                "--org",
                &alpha,
            ],
            0,
        );
    }
    let roles = instance.cli(
        &owner,
        &["projects", "role", "list", &selector, "--org", &alpha],
        0,
    );
    assert!(roles.as_array().unwrap().iter().any(|role| {
        role["username"] == owner.username && role["role"] == "manager" && role["inherited"] == true
    }));

    let source = repo(&owner, "source").await;
    let target = repo(&owner, "target").await;
    grant_repo(&owner, &source, &viewer, "read").await;
    grant_repo(&owner, &source, &editor, "read").await;
    let source_issue = request(
        &owner.client,
        Method::POST,
        &format!("repos/{source}/issues"),
        Some(json!({"title": "Visible issue"})),
        201,
    )
    .await;
    let pr = pull_request(&instance, &owner, &source).await;
    assert_eq!(source_issue["number"], pr["number"]);
    let linked = instance.cli(
        &editor,
        &[
            "projects",
            "item",
            "add",
            &selector,
            &source,
            "--type",
            "issue",
            "--number",
            "1",
            "--note",
            "shared-note",
            "--org",
            &alpha,
        ],
        0,
    );
    let linked_id = id(&linked).to_string();
    instance.cli(
        &owner,
        &[
            "projects", "item", "add", &selector, &source, "--type", "pr", "--number", "1",
            "--org", &alpha,
        ],
        0,
    );
    let hidden_marker = "private-target-title";
    for number in 1..=3 {
        request(
            &owner.client,
            Method::POST,
            &format!("repos/{target}/issues"),
            Some(json!({"title": format!("{hidden_marker}-{number}")})),
            201,
        )
        .await;
        instance.cli(
            &owner,
            &[
                "projects",
                "item",
                "add",
                &selector,
                &target,
                "--type",
                "issue",
                "--number",
                &number.to_string(),
                "--note",
                "private-target-note",
                "--org",
                &alpha,
            ],
            0,
        );
    }
    for page in ["1", "2"] {
        let list = instance.cli(
            &viewer,
            &[
                "projects", "item", "list", &selector, "--org", &alpha, "--limit", "1", "--page",
                page,
            ],
            0,
        );
        assert_eq!(list["pagination"]["total"], 2);
        assert_eq!(list["item_count"], 2);
        assert_eq!(list["data"].as_array().unwrap().len(), 1);
        assert!(!list.to_string().contains("private-target"));
    }
    instance.cli(
        &viewer,
        &[
            "projects", "item", "edit", &selector, &linked_id, "--status", "done", "--org", &alpha,
        ],
        4,
    );
    instance.cli(
        &outsider,
        &["projects", "view", &selector, "--org", &alpha],
        4,
    );
    instance.cli(
        &editor,
        &["projects", "close", &selector, "--org", &alpha],
        4,
    );
    let archived = instance.cli(
        &editor,
        &[
            "projects", "item", "archive", &selector, &linked_id, "--org", &alpha,
        ],
        0,
    );
    assert_eq!(archived["archived"], true);

    let moved = instance.cli(
        &owner,
        &["issue", "transfer", "1", &target, "-R", &source, "--yes"],
        0,
    );
    let moved_number = moved["number"].to_string();
    assert_eq!(moved["id"], source_issue["id"]);
    instance.cli(
        &editor,
        &[
            "projects", "item", "view", &selector, &linked_id, "--org", &alpha,
        ],
        8,
    );
    instance.cli(
        &owner,
        &[
            "issue",
            "transfer",
            &moved_number,
            &source,
            "-R",
            &target,
            "--yes",
        ],
        0,
    );
    let returned = instance.cli(
        &editor,
        &[
            "projects", "item", "view", &selector, &linked_id, "--org", &alpha,
        ],
        0,
    );
    assert_eq!(returned["object_id"], source_issue["id"]);
    assert_eq!(returned["archived"], true);
    assert_eq!(returned["note"], "shared-note");
    assert!(returned["version"].as_i64() > archived["version"].as_i64());

    instance.cli(
        &owner,
        &[
            "projects",
            "role",
            "set",
            &selector,
            &editor.username,
            "viewer",
            "--org",
            &alpha,
        ],
        0,
    );
    instance.cli(
        &editor,
        &[
            "projects", "item", "edit", &selector, &linked_id, "--status", "done", "--org", &alpha,
        ],
        4,
    );
    request(
        &owner.client,
        Method::DELETE,
        &format!("repos/{source}/collaborators/{}", editor.id),
        None,
        200,
    )
    .await;
    assert_eq!(
        instance.cli(
            &editor,
            &["projects", "view", &selector, "--org", &alpha],
            0
        )["item_count"],
        0
    );
    request(
        &owner.client,
        Method::DELETE,
        &format!("orgs/{alpha}/members/{}", viewer.id),
        None,
        200,
    )
    .await;
    instance.cli(
        &viewer,
        &["projects", "view", &selector, "--org", &alpha],
        4,
    );
    add_member(&owner, &alpha, &viewer, "member").await;
    instance.cli(
        &viewer,
        &["projects", "view", &selector, "--org", &alpha],
        4,
    );
}
