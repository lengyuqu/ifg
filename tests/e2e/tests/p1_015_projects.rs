//! Real CLI coverage for project identity, presentation, and item queries.

use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Fixture {
    url: String,
    bin: PathBuf,
    directory: TempDir,
    nonce: String,
}

struct Account {
    id: i64,
    username: String,
    client: Client,
    token: String,
}

impl Fixture {
    fn from_env() -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("set the isolated server URL");
        assert!(url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|port| { port.parse::<u16>().ok() })
            .is_some_and(|port| port > 0));
        assert!(std::env::var_os("IFG_E2E_PAT").is_none());
        let bin =
            PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("set the built ifg path"));
        assert!(bin.is_absolute() && bin.is_file());
        Self {
            url,
            bin,
            directory: TempDir::new().unwrap(),
            nonce: format!(
                "{:x}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ),
        }
    }

    fn client(&self, token: &str) -> Client {
        Client::builder(&self.url)
            .token(Secret::new(token))
            .build()
            .unwrap()
    }

    async fn account(&self, label: &str) -> Account {
        let username = format!("pa-{}-{label}", self.nonce);
        let entropy = RandomState::new();
        let password = format!(
            "Ifg!{:016x}B9#{:016x}",
            entropy.hash_one(0),
            entropy.hash_one(1)
        );
        let registration: Value = Client::builder(&self.url)
            .build()
            .unwrap()
            .send(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username":username,
                    "email":format!("{username}@example.invalid"),
                    "password":password,
                })),
            )
            .await
            .unwrap();
        let session = self.client(registration["token"].as_str().unwrap());
        let account: Value = session.send(Method::GET, "users/me", None).await.unwrap();
        let caps: Value = session
            .send(Method::GET, "collaboration/capabilities", None)
            .await
            .unwrap();
        let expected_commit =
            std::env::var("IFG_E2E_BUILD_COMMIT").expect("set the service build SHA");
        assert_eq!(expected_commit.len(), 40);
        assert_eq!(caps["build_commit"], expected_commit);
        assert_eq!(caps["build_dirty"], false);
        let pat: Value = session
            .send(
                Method::POST,
                "users/tokens",
                Some(&json!({"name":"project-fixture","scopes":"repo,user"})),
            )
            .await
            .unwrap();
        let token = pat["token"].as_str().unwrap().to_owned();
        Account {
            id: account["id"].as_i64().unwrap(),
            username,
            client: self.client(&token),
            token,
        }
    }

    fn run(&self, account: &Account, args: &[&str], code: i32, json_output: bool) -> Output {
        let mut command = Command::new(&self.bin);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env(
                "SystemRoot",
                std::env::var_os("SystemRoot").unwrap_or_default(),
            )
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &account.token)
            .env("IRONFORGE_CONFIG_DIR", self.directory.path())
            .env("XDG_CONFIG_HOME", self.directory.path())
            .current_dir(self.directory.path())
            .arg("--no-input");
        if json_output {
            command.arg("--json");
        }
        let output = command.args(args).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        if code != 0 {
            assert!(output.stdout.is_empty());
        }
        output
    }

    fn json(&self, account: &Account, args: &[&str]) -> Value {
        serde_json::from_slice(&self.run(account, args, 0, true).stdout).unwrap()
    }
}

impl Account {
    async fn create(&self, path: &str, payload: Value) -> Value {
        self.client
            .send(Method::POST, path, Some(&payload))
            .await
            .unwrap()
    }
}

#[tokio::test]
#[ignore = "requires a clean commit-pinned IronForge and built ifg"]
async fn legacy_board_targets_and_organization_query_work_through_the_cli() {
    let fixture = Fixture::from_env();
    let owner = fixture.account("owner").await;
    let member = fixture.account("member").await;
    let org = format!("projects-{}", fixture.nonce);
    owner
        .create("orgs", json!({"name":org,"visibility":"private"}))
        .await;
    owner
        .create(
            &format!("orgs/{org}/members"),
            json!({"user_id":member.id,"role":"member"}),
        )
        .await;
    for (name, private) in [("public", false), ("private", true)] {
        owner
            .create(
                "repos",
                json!({"name":name,"is_private":private,"auto_init":true}),
            )
            .await;
    }
    let public = format!("{}/public", owner.username);
    let private = format!("{}/private", owner.username);

    let board = fixture.json(&owner, &["board", "create", "Release", "-R", &public]);
    let personal = fixture.json(&owner, &["projects", "create", "Release"]);
    let organization = fixture.json(&owner, &["projects", "create", "Release", "--org", &org]);
    let board_id = board["id"].to_string();
    let selector = format!("id:{}", organization["id"]);
    let alias = fixture.run(
        &owner,
        &[
            "project",
            "edit",
            &board_id,
            "-R",
            &public,
            "--board-by",
            "id",
            "--description",
            "legacy board",
        ],
        0,
        true,
    );
    let alias_response: Value = serde_json::from_slice(&alias.stdout).unwrap();
    assert_eq!(alias_response["id"], board["id"]);
    assert_eq!(alias_response["description"], "legacy board");
    let warning = String::from_utf8(alias.stderr).unwrap();
    assert!(warning.contains(&format!(
        "repository board 'Release' (#{board_id}) in {public}"
    )));
    fixture.run(
        &owner,
        &[
            "projects",
            "edit",
            "name:Release",
            "-R",
            &public,
            "--description",
            "wrong namespace",
        ],
        2,
        true,
    );
    assert_eq!(
        fixture.json(&owner, &["projects", "view", "name:Release"])["id"],
        personal["id"]
    );
    assert!(fixture.json(&owner, &["projects", "view", "name:Release"])["description"].is_null());
    fixture.run(
        &owner,
        &[
            "project",
            "edit",
            &board_id,
            "--org",
            &org,
            "--description",
            "wrong namespace",
        ],
        2,
        true,
    );

    let readme = "# Release\n\nShared instructions.";
    fixture.run(
        &member,
        &["projects", "view", &selector, "--org", &org],
        4,
        true,
    );
    let edited = fixture.json(
        &owner,
        &[
            "projects",
            "edit",
            "name:Release",
            "--org",
            &org,
            "--readme",
            readme,
            "--visibility",
            "organization",
        ],
    );
    assert_eq!(edited["id"], organization["id"]);
    let view = fixture.json(&member, &["projects", "view", &selector, "--org", &org]);
    assert_eq!(view["readme"], readme);
    assert_eq!(view["project_role"], "viewer");
    fixture.run(
        &member,
        &[
            "projects",
            "edit",
            &selector,
            "--org",
            &org,
            "--visibility",
            "private",
        ],
        4,
        true,
    );

    fixture.json(
        &owner,
        &[
            "projects",
            "field",
            "create",
            &selector,
            "priority",
            "--type",
            "text",
            "--name",
            "Release Priority",
            "--org",
            &org,
        ],
    );
    for (repo, title) in [
        (&public, "First"),
        (&public, "Second"),
        (&private, "Hidden"),
    ] {
        let issue = owner
            .create(
                &format!("repos/{repo}/issues"),
                json!({"title":title,"labels":["needs review"]}),
            )
            .await;
        let item = fixture.json(
            &owner,
            &[
                "projects",
                "item",
                "add",
                &selector,
                repo,
                "--type",
                "issue",
                "--number",
                &issue["number"].to_string(),
                "--status",
                "in_progress",
                "--org",
                &org,
            ],
        );
        fixture.json(
            &owner,
            &[
                "projects",
                "item",
                "plan",
                &selector,
                &item["id"].to_string(),
                "--field",
                &format!("priority={title}"),
                "--org",
                &org,
            ],
        );
    }
    // Both list and mixed search must honor source visibility. Organization
    // membership grants project read access, not access to the private repo.
    let linked = fixture.json(
        &member,
        &[
            "search",
            "issues",
            "--include-prs",
            "--project",
            &selector,
            "--project-org",
            &org,
        ],
    );
    assert_eq!(linked["total"], 2);
    assert!(linked["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["title"] != "Hidden"));
    let unlinked = || {
        fixture.json(
            &member,
            &["search", "issues", "-R", &public, "--no-project"],
        )
    };
    assert_eq!(unlinked()["total"], 0);
    let listed = fixture.json(
        &member,
        &["issue", "list", "-R", &public, "--query", "is:open"],
    );
    assert_eq!(listed.as_array().unwrap().len(), 2);
    let query = r#"is:issue is:open status:"In Progress" label:"needs review""#;
    let page = fixture.json(
        &member,
        &[
            "projects",
            "item",
            "list",
            &selector,
            "--query",
            query,
            "--limit",
            "1",
            "--page",
            "2",
            "--field",
            "Release Priority",
            "--org",
            &org,
        ],
    );
    assert_eq!(page["pagination"]["total"], 2);
    assert_eq!(page["item_count"], 2);
    assert_eq!(page["data"].as_array().unwrap().len(), 1);
    assert_ne!(page["data"][0]["field_values"]["priority"], "Hidden");
    let table = fixture.run(
        &member,
        &[
            "projects",
            "item",
            "list",
            &selector,
            "--query",
            query,
            "--field-id",
            "priority",
            "--org",
            &org,
        ],
        0,
        false,
    );
    let table = String::from_utf8(table.stdout).unwrap();
    assert!(
        table.contains("Release Priority") && table.contains("First") && !table.contains("Hidden")
    );
    fixture.json(
        &owner,
        &[
            "projects",
            "field",
            "create",
            &selector,
            "priority_copy",
            "--type",
            "text",
            "--name",
            "Release Priority",
            "--org",
            &org,
        ],
    );
    fixture.run(
        &member,
        &[
            "projects",
            "item",
            "list",
            &selector,
            "--field",
            "Release Priority",
            "--org",
            &org,
        ],
        2,
        true,
    );
    let all = fixture.json(
        &member,
        &[
            "projects",
            "item",
            "list",
            &selector,
            "--query",
            query,
            "--field-id",
            "priority",
            "--all",
            "--limit",
            "1",
            "--org",
            &org,
        ],
    );
    assert_eq!(all.as_array().unwrap().len(), 1);

    owner
        .client
        .send::<Value>(
            Method::DELETE,
            &format!("orgs/{org}/members/{}", member.id),
            None,
        )
        .await
        .unwrap();
    fixture.run(
        &member,
        &["projects", "view", &selector, "--org", &org],
        4,
        true,
    );
    fixture.run(
        &member,
        &[
            "projects", "item", "list", &selector, "--query", query, "--org", &org,
        ],
        4,
        true,
    );
    // The public issues remain visible, but their project links do not.
    assert_eq!(unlinked()["total"], 2);
    let cleared = fixture.json(
        &owner,
        &[
            "projects",
            "edit",
            &selector,
            "--clear-readme",
            "--visibility",
            "private",
            "--org",
            &org,
        ],
    );
    assert!(cleared["readme"].is_null());
    assert_eq!(cleared["visibility"], "private");

    let draft = fixture.json(
        &owner,
        &[
            "projects",
            "draft",
            "create",
            &selector,
            "Convert this",
            "--org",
            &org,
        ],
    );
    let converted = fixture.json(
        &owner,
        &[
            "projects",
            "draft",
            "convert",
            &selector,
            &draft["id"].to_string(),
            &public,
            "--org",
            &org,
            "--yes",
        ],
    );
    assert_eq!(converted["repo_owner"], owner.username);
    assert_eq!(converted["repo_name"], "public");
}
