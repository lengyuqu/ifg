//! Real CLI and API coverage for exact decimals and project item queries.

use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::process::{Command, Output};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Fixture {
    url: String,
    binary: PathBuf,
    config: TempDir,
    nonce: String,
}

struct Account {
    client: Client,
    username: String,
    token: String,
    id: i64,
}

impl Fixture {
    fn isolated() -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("set an isolated loopback server URL");
        assert!(url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|port| port.parse::<u16>().ok())
            .is_some_and(|port| port > 0));
        assert!(std::env::var_os("IFG_E2E_PAT").is_none());
        let binary =
            PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("set the built ifg path"));
        assert!(binary.is_absolute() && binary.is_file());
        Self {
            url,
            binary,
            config: TempDir::new().unwrap(),
            nonce: format!("{:x}", RandomState::new().hash_one("fixture")),
        }
    }

    fn client(&self, token: Option<&str>) -> Client {
        let mut builder = Client::builder(&self.url);
        if let Some(token) = token {
            builder = builder.token(Secret::new(token));
        }
        builder.build().unwrap()
    }

    async fn register(&self, role: &str) -> (String, Client) {
        let username = format!("p2-{role}-{}", self.nonce);
        let entropy = RandomState::new();
        let password = format!(
            "Fixture-A9!{:x}#{:x}",
            entropy.hash_one(0),
            entropy.hash_one(1)
        );
        let result: Value = self
            .client(None)
            .send(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username": username,
                    "email": format!("{username}@example.invalid"),
                    "password": password,
                })),
            )
            .await
            .unwrap();
        let session = self.client(result["token"].as_str());
        (username, session)
    }

    async fn verify_build(&self) {
        // This is the first registration against the empty disposable instance.
        let (_, admin) = self.register("admin").await;
        let me: Value = admin.send(Method::GET, "users/me", None).await.unwrap();
        let admin_record: Value = admin
            .send(Method::GET, &format!("admin/users/{}", me["id"]), None)
            .await
            .unwrap();
        assert_eq!(admin_record["is_admin"], true);
        let capabilities: Value = admin
            .send(Method::GET, "collaboration/capabilities", None)
            .await
            .unwrap();
        let commit = std::env::var("IFG_E2E_BUILD_COMMIT").expect("set the IronForge SHA");
        assert_eq!(commit.len(), 40);
        assert!(commit.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(capabilities["build_commit"], commit);
        assert_eq!(capabilities["build_dirty"], false);
        let projects = admin.projects().capabilities(None).await.unwrap();
        assert_eq!(projects["project_number_fields"], true);
        assert_eq!(projects["project_item_boolean_query"], true);
    }

    async fn account(&self, role: &str) -> Account {
        let (username, session) = self.register(role).await;
        let me: Value = session.send(Method::GET, "users/me", None).await.unwrap();
        let id = me["id"].as_i64().unwrap();
        let token: Value = session
            .send(
                Method::POST,
                "users/tokens",
                Some(&json!({"name": "projects-fixture", "scopes": "repo,user"})),
            )
            .await
            .unwrap();
        let token = token["token"].as_str().unwrap().to_owned();
        Account {
            client: self.client(Some(&token)),
            username,
            token,
            id,
        }
    }

    fn run(&self, account: &Account, args: &[&str], expected: i32, json: bool) -> Output {
        let mut command = Command::new(&self.binary);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env(
                "SystemRoot",
                std::env::var_os("SystemRoot").unwrap_or_default(),
            )
            .env("IRONFORGE_CONFIG_DIR", self.config.path())
            .env("XDG_CONFIG_HOME", self.config.path())
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &account.token)
            .current_dir(self.config.path())
            .arg("--no-input");
        if json {
            command.arg("--json");
        }
        let output = command.args(args).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        if expected != 0 {
            assert!(output.stdout.is_empty());
        }
        output
    }

    fn json(&self, account: &Account, args: &[&str]) -> Value {
        serde_json::from_slice(&self.run(account, args, 0, true).stdout).unwrap()
    }
}

impl Account {
    async fn create(&self, path: &str, body: Value) -> Value {
        self.client
            .send(Method::POST, path, Some(&body))
            .await
            .unwrap()
    }
}

fn assert_bad_request(output: &Output) {
    // The CLI's JSON envelope exposes the HTTP status, not the API's internal code.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(report["error"]["http_status"], 400, "{report}");
    assert_eq!(report["error"]["retryable"], false);
}

fn project_command<'a>(org: &'a str, args: &[&'a str]) -> Vec<&'a str> {
    ["projects", "--org", org]
        .into_iter()
        .chain(args.iter().copied())
        .collect()
}

#[tokio::test]
#[ignore = "requires a clean commit-pinned isolated IronForge and compiled ifg"]
async fn numeric_projects_cover_copy_conversion_visibility_and_boolean_pagination() {
    let fixture = Fixture::isolated();
    fixture.verify_build().await;
    let owner = fixture.account("owner").await;
    let viewer = fixture.account("viewer").await;
    let organization = format!("numeric-{}", fixture.nonce);
    owner
        .create(
            "orgs",
            json!({"name": organization, "visibility": "private"}),
        )
        .await;
    owner
        .create(
            &format!("orgs/{organization}/members"),
            json!({"user_id": viewer.id, "role": "member"}),
        )
        .await;
    for (repo, is_private) in [("public", false), ("private", true)] {
        owner
            .create(
                "repos",
                json!({"name": repo, "is_private": is_private, "auto_init": true}),
            )
            .await;
    }
    let public = format!("{}/public", owner.username);
    let private = format!("{}/private", owner.username);
    let json = |account: &Account, args: &[&str]| {
        fixture.json(account, &project_command(&organization, args))
    };
    let run = |account: &Account, args: &[&str], status, structured| {
        fixture.run(
            account,
            &project_command(&organization, args),
            status,
            structured,
        )
    };
    let project = json(&owner, &["create", "Numeric project"]);
    let project = format!("id:{}", project["id"]);
    json(&owner, &["edit", &project, "--visibility", "organization"]);
    for (key, kind, name) in [
        ("estimate", "number", "Estimate"),
        ("comment", "text", "Comment"),
        ("due", "date", "Due"),
        ("priority", "single_select", "Priority"),
    ] {
        let mut args = vec![
            "field", "create", &project, key, "--type", kind, "--name", name,
        ];
        if kind == "single_select" {
            args.extend(["--option", "ready"]);
        }
        let field = json(&owner, &args);
        assert_eq!(field["kind"], kind);
    }
    json(
        &owner,
        &["field", "edit", &project, "estimate", "--name", "Effort"],
    );
    let fields = json(&viewer, &["field", "list", &project]);
    assert!(fields.as_array().unwrap().iter().any(|field| {
        field["key"] == "estimate" && field["kind"] == "number" && field["name"] == "Effort"
    }));

    let mut items = Vec::new();
    for (repo, title, status, estimate, labels) in [
        (
            &public,
            "Negative",
            "todo",
            Some("-002.5000"),
            vec!["needs review"],
        ),
        (&public, "Zero", "in_progress", Some("-0.000"), vec![]),
        (
            &public,
            "Large",
            "done",
            Some("999999999999999999.999999999"),
            vec![],
        ),
        (&public, "Empty", "todo", None, vec!["hold"]),
        (
            &private,
            "Private hit",
            "done",
            Some("9007199254740993.000000001"),
            vec![],
        ),
    ] {
        let issue = owner
            .create(
                &format!("repos/{repo}/issues"),
                json!({"title": title, "labels": labels}),
            )
            .await;
        let item = json(
            &owner,
            &[
                "item",
                "add",
                &project,
                repo,
                "--type",
                "issue",
                "--number",
                &issue["number"].to_string(),
                "--status",
                status,
            ],
        );
        let item = item["id"].to_string();
        if let Some(estimate) = estimate {
            json(
                &owner,
                &[
                    "item",
                    "plan",
                    &project,
                    &item,
                    "--field",
                    &format!("estimate={estimate}"),
                ],
            );
        }
        items.push(item);
    }
    let negative = json(
        &owner,
        &[
            "item",
            "plan",
            &project,
            &items[0],
            "--field",
            "comment=001.2500",
            "--field",
            "due=2031-12-15",
            "--field",
            "priority=ready",
        ],
    );
    assert_eq!(
        negative["field_values"],
        json!({
            "estimate": "-2.5", "comment": "001.2500", "due": "2031-12-15", "priority": "ready"
        })
    );
    for wrong in [
        "NaN",
        "1e2",
        "1000000000000000000",
        "0.0000000001",
        "1' OR 1=1",
    ] {
        let result = run(
            &owner,
            &[
                "item",
                "plan",
                &project,
                &items[0],
                "--field",
                &format!("estimate={wrong}"),
            ],
            1,
            true,
        );
        assert_bad_request(&result);
    }
    let preserved = json(&owner, &["item", "view", &project, &items[0]]);
    assert_eq!(preserved["version"], negative["version"]);
    assert_eq!(preserved["field_values"], negative["field_values"]);

    json(&owner, &["item", "archive", &project, &items[2]]);
    let page = |page: &str| {
        json(
            &viewer,
            &[
                "item",
                "list",
                &project,
                "--archived",
                "false",
                "--query",
                r#"status:done OR field:estimate:-2.5..0 AND -label:"hold""#,
                "--page",
                page,
                "--limit",
                "1",
                "--field",
                "Effort",
                "--field-id",
                "estimate",
            ],
        )
    };
    let first = page("1");
    let second = page("2");
    for result in [&first, &second] {
        assert_eq!(result["pagination"]["total"], 2);
        assert_eq!(result["item_count"], 2);
        assert_eq!(
            result["status_counts"],
            json!({"todo":1,"in_progress":1,"done":0})
        );
        assert_eq!(result["data"].as_array().unwrap().len(), 1);
    }
    let mut numbers =
        [&first, &second].map(|p| p["data"][0]["field_values"]["estimate"].as_str().unwrap());
    numbers.sort_unstable();
    assert_eq!(numbers, ["-2.5", "0"]);
    let table = run(
        &viewer,
        &[
            "item",
            "list",
            &project,
            "--query",
            "field:estimate:<0",
            "--field",
            "Effort",
            "--field-id",
            "estimate",
        ],
        0,
        false,
    );
    let table = String::from_utf8(table.stdout).unwrap();
    assert!(
        table.contains("Effort") && table.contains("-2.5"),
        "{table}"
    );
    let archived = json(
        &viewer,
        &[
            "item",
            "list",
            &project,
            "--query",
            "archived:true field:estimate:>9007199254740993.000000001 OR archived:false -is:issue",
        ],
    );
    assert_eq!(archived["item_count"], 1);
    assert_eq!(
        archived["data"][0]["field_values"]["estimate"],
        "999999999999999999.999999999"
    );

    owner
        .create(
            &format!("repos/{private}/collaborators"),
            json!({"user_id": viewer.id, "permission": "read"}),
        )
        .await;
    assert_eq!(
        page("1")["status_counts"],
        json!({"todo":1,"in_progress":1,"done":1})
    );
    let hidden_match = json(
        &viewer,
        &[
            "item",
            "list",
            &project,
            "--query",
            "field:estimate:9007199254740993.000000001",
        ],
    );
    assert_eq!(hidden_match["item_count"], 1);
    assert_eq!(hidden_match["data"][0]["title"], "Private hit");
    // Disabling Issues hides the same rows from mixed search and projects,
    // without revoking access to the source repository or erasing its data.
    let search_private = || {
        fixture.json(
            &viewer,
            &[
                "-R",
                &private,
                "search",
                "issues",
                "--include-prs",
                "--visibility",
                "private",
            ],
        )
    };
    assert_eq!(search_private()["total"], 1);
    fixture.json(
        &owner,
        &["-R", &private, "repo", "edit", "--enable-issues=false"],
    );
    let disabled = page("1");
    assert_eq!(disabled["item_count"], 2);
    assert_eq!(disabled["status_counts"]["done"], 0);
    assert_eq!(search_private()["total"], 0);
    fixture.json(
        &owner,
        &["-R", &private, "repo", "edit", "--enable-issues=true"],
    );
    assert_eq!(page("1")["item_count"], 3);
    assert_eq!(search_private()["total"], 1);
    owner
        .client
        .repos()
        .remove_collaborator(&owner.username, "private", viewer.id)
        .await
        .unwrap();
    assert_eq!(page("1")["item_count"], 2);
    let dedup = json(
        &viewer,
        &[
            "item",
            "list",
            &project,
            "--archived",
            "false",
            "--query",
            "field:estimate:-2.5..0 OR status:todo",
        ],
    );
    assert_eq!(dedup["item_count"], 3);
    let negated = json(
        &viewer,
        &[
            "item",
            "list",
            &project,
            "--archived",
            "false",
            "--query",
            "-field:estimate:>0",
        ],
    );
    assert_eq!(negated["item_count"], 3);
    assert!(negated["data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["title"] == "Empty"));
    for query in [
        "field:due:empty",
        "field:absent:empty",
        "field:estimate:1..-1",
        "status:done OR",
    ] {
        let result = run(
            &viewer,
            &["item", "list", &project, "--query", query],
            1,
            true,
        );
        assert_bad_request(&result);
    }

    let updated = json(
        &owner,
        &[
            "item",
            "plan",
            &project,
            &items[0],
            "--field",
            "estimate=-0.000000001",
        ],
    );
    assert_eq!(updated["field_values"]["estimate"], "-0.000000001");
    let unset = json(
        &owner,
        &[
            "item",
            "plan",
            &project,
            &items[0],
            "--clear-field",
            "estimate",
        ],
    );
    assert!(unset["field_values"].get("estimate").is_none());
    assert_eq!(unset["field_values"]["comment"], "001.2500");
    assert_eq!(
        json(
            &viewer,
            &["item", "list", &project, "--query", "field:estimate:empty"]
        )["item_count"],
        2
    );

    let draft = json(&owner, &["draft", "create", &project, "Decimal draft"])["id"].to_string();
    json(
        &owner,
        &[
            "draft",
            "edit",
            &project,
            &draft,
            "--field",
            "estimate=9007199254740993.000000001",
            "--field",
            "priority=ready",
        ],
    );
    let draft_view = json(&owner, &["draft", "view", &project, &draft]);
    assert_eq!(
        draft_view["field_values"]["estimate"],
        "9007199254740993.000000001"
    );
    json(&owner, &["template", &project]);
    let copy = fixture.json(
        &owner,
        &[
            "projects",
            "copy",
            &project,
            "--from-org",
            &organization,
            "--name",
            "Copy",
            "--drafts",
        ],
    );
    let copy_id = format!("id:{}", copy["id"]);
    let fields = fixture.json(&owner, &["projects", "field", "list", &copy_id]);
    assert!(fields
        .as_array()
        .unwrap()
        .iter()
        .any(|field| field["kind"] == "number"));
    let copied_drafts = fixture.json(&owner, &["projects", "draft", "list", &copy_id]);
    assert_eq!(copied_drafts[0]["field_values"], draft_view["field_values"]);
    let conversion = json(
        &owner,
        &["draft", "convert", &project, &draft, &public, "--yes"],
    );
    let converted_item = json(
        &viewer,
        &["item", "view", &project, &conversion["item_id"].to_string()],
    );
    assert_eq!(converted_item["field_values"], draft_view["field_values"]);
}
