//! Real CLI and live server contract for project lifecycle operations.

use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Fixture {
    url: String,
    bin: PathBuf,
    config: TempDir,
    client: Client,
    token: String,
    username: String,
}

impl Fixture {
    async fn connect() -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("set the isolated loopback server URL");
        assert!(url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|port| port.parse::<u16>().ok())
            .is_some_and(|port| port > 0));
        assert!(std::env::var_os("IFG_E2E_PAT").is_none());
        let bin =
            PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("set the test CLI path"));
        assert!(bin.is_absolute() && bin.is_file());
        let commit = std::env::var("IFG_E2E_BUILD_COMMIT").expect("set the clean IronForge commit");
        assert_eq!(commit.len(), 40);
        let mut client = Client::builder(&url).build().unwrap();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let username = format!("lifecycle-{nonce:x}");
        let register = client
            .send::<Value>(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username": username,
                    "email": format!("{username}@example.invalid"),
                    "password": format!("Fixture-{nonce:032X}!a9"),
                })),
            )
            .await
            .unwrap();
        client = Client::builder(&url)
            .token(Secret::new(register["token"].as_str().unwrap()))
            .build()
            .unwrap();
        let capabilities: Value = client
            .send(Method::GET, "collaboration/capabilities", None)
            .await
            .unwrap();
        assert_eq!(capabilities["build_commit"], commit);
        assert_eq!(capabilities["build_dirty"], false);
        let pat: Value = client
            .send(
                Method::POST,
                "users/tokens",
                Some(&json!({
                    "name":"project-lifecycle-fixture","scopes":"repo,user"
                })),
            )
            .await
            .unwrap();
        let token = pat["token"].as_str().unwrap().to_owned();
        let client = Client::builder(&url)
            .token(Secret::new(&token))
            .build()
            .unwrap();
        Self {
            url,
            bin,
            config: TempDir::new().unwrap(),
            client,
            token,
            username,
        }
    }

    fn run(&self, args: &[&str], exit: i32) -> Value {
        let output = Command::new(&self.bin)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env(
                "SystemRoot",
                std::env::var_os("SystemRoot").unwrap_or_default(),
            )
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &self.token)
            .env("IRONFORGE_CONFIG_DIR", self.config.path())
            .env("XDG_CONFIG_HOME", self.config.path())
            .current_dir(self.config.path())
            .args(["--json", "--no-input", "projects"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(exit),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        if exit == 0 {
            serde_json::from_slice(&output.stdout).unwrap()
        } else {
            assert!(output.stdout.is_empty());
            Value::Null
        }
    }

    async fn create(&self, path: &str, body: Value) -> Value {
        self.client
            .send(Method::POST, path, Some(&body))
            .await
            .unwrap()
    }
}

fn selector(value: &Value) -> String {
    format!("id:{}", value["id"].as_i64().unwrap())
}

#[tokio::test]
#[ignore = "requires an isolated commit-pinned IronForge and the built ifg CLI"]
async fn links_templates_draft_copy_and_recycle_bin() {
    let fixture = Fixture::connect().await;
    let org = format!("{}-org", fixture.username);
    fixture
        .create("orgs", json!({"name":org,"visibility":"private"}))
        .await;
    fixture
        .create(
            &format!("orgs/{org}/teams"),
            json!({"name":"Planning","permission":"read"}),
        )
        .await;
    fixture
        .create(
            "repos",
            json!({"name":"private","is_private":true,"auto_init":true}),
        )
        .await;
    let team = format!("{org}/Planning");
    let repo = format!("{}/private", fixture.username);
    let issue = fixture
        .create(
            &format!("repos/{repo}/issues"),
            json!({"title":"Retained issue"}),
        )
        .await;

    let source = fixture.run(&["create", "Release", "--org", &org], 0);
    let project = selector(&source);
    for (flag, target) in [("--repo", &repo), ("--team", &team)] {
        for changed in [true, false] {
            let link = fixture.run(&["link", &project, flag, target, "--org", &org], 0);
            assert_eq!(link["changed"], changed);
            assert_eq!(link["link"]["target"], target.as_str());
        }
    }
    assert_eq!(
        fixture
            .run(&["links", &project, "--org", &org], 0)
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        fixture.run(&["view", &project, "--org", &org], 0)["item_count"],
        0
    );
    let entry = fixture.run(
        &[
            "item", "add", &project, &repo, "--type", "issue", "--number", "1", "--org", &org,
        ],
        0,
    );
    assert_eq!(entry["object_id"], issue["id"]);
    fixture.run(&["template", &project, "--org", &org], 0);
    assert_eq!(
        fixture.run(&["list", "--templates", "--all", "--org", &org], 0)[0]["id"],
        source["id"]
    );
    fixture.run(
        &[
            "field", "create", &project, "stage", "--type", "text", "--org", &org,
        ],
        0,
    );
    let iteration = fixture.run(
        &[
            "iteration",
            "create",
            &project,
            "Cycle",
            "--start",
            "2027-01-01",
            "--end",
            "2027-01-07",
            "--org",
            &org,
        ],
        0,
    );
    let iteration_id = iteration["id"].to_string();
    let draft = fixture.run(
        &["draft", "create", &project, "Planned work", "--org", &org],
        0,
    );
    let draft_id = draft["id"].to_string();
    fixture.run(
        &[
            "draft",
            "edit",
            &project,
            &draft_id,
            "--field",
            "stage=ready",
            "--iteration",
            &iteration_id,
            "--org",
            &org,
        ],
        0,
    );
    let structure = fixture.run(
        &["copy", &project, "--from-org", &org, "--name", "Structure"],
        0,
    );
    assert_eq!(
        fixture.run(&["draft", "list", &selector(&structure)], 0),
        json!([])
    );
    let copied = fixture.run(
        &[
            "copy",
            &project,
            "--from-org",
            &org,
            "--name",
            "With drafts",
            "--drafts",
        ],
        0,
    );
    assert_eq!(copied["item_count"], 0);
    let target = selector(&copied);
    let drafts = fixture.run(&["draft", "list", &target], 0);
    assert_eq!(drafts.as_array().unwrap().len(), 1);
    assert_eq!(drafts[0]["field_values"]["stage"], "ready");
    assert_eq!(
        drafts[0]["iteration_id"],
        fixture.run(&["iteration", "list", &target], 0)[0]["id"]
    );
    assert_ne!(drafts[0]["iteration_id"], iteration["id"]);
    assert_eq!(fixture.run(&["links", &target], 0), json!([]));

    fixture.run(&["delete", &project, "--org", &org], 2);
    let deleted = fixture.run(&["delete", &project, "--org", &org, "--yes"], 0);
    assert_eq!(deleted["id"], source["id"]);
    assert!(deleted["deleted_at"].is_string());
    fixture.run(&["view", &project, "--org", &org], 8);
    assert_eq!(
        fixture.run(&["list", "--templates", "--org", &org], 0)["data"],
        json!([])
    );
    assert_eq!(
        fixture.run(&["deleted", "--org", &org, "--all"], 0)[0]["id"],
        source["id"]
    );
    let issue_id = issue["id"].as_i64().unwrap();
    let reverse: Value = fixture
        .client
        .send(
            Method::GET,
            &format!("projects/links/issue/{issue_id}"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(reverse, json!([]));
    let restored = fixture.run(&["restore", &project, "--org", &org], 0);
    assert_eq!(restored["id"], source["id"]);
    assert_eq!(restored["item_count"], 1);
    assert_eq!(restored["is_template"], true);
    let links = fixture.run(&["links", &project, "--org", &org], 0);
    assert_eq!(links.as_array().unwrap().len(), 2);
    for changed in [true, false] {
        let link = fixture.run(&["unlink", &project, "--team", &team, "--org", &org], 0);
        assert_eq!(link["changed"], changed);
    }
}
