//! Acceptance against the exact worktree CLI and a disposable IronForge.

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

struct Forge {
    url: String,
    binary: PathBuf,
    config: TempDir,
}

struct Account {
    id: i64,
    name: String,
    session: String,
    pat: String,
}

impl Forge {
    fn new() -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("disposable server URL");
        assert!(url
            .strip_prefix("http://127.0.0.1:")
            .is_some_and(|port| port.parse::<u16>().is_ok()));
        assert!(std::env::var("IFG_E2E_PAT").unwrap_or_default().is_empty());
        let binary =
            PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("worktree CLI path"));
        assert!(binary.is_absolute() && binary.is_file());
        Self {
            url,
            binary,
            config: TempDir::new().unwrap(),
        }
    }

    fn client(&self, token: Option<&str>) -> Client {
        let mut builder = Client::builder(&self.url).timeout(Duration::from_secs(20));
        if let Some(token) = token {
            builder = builder.token(Secret::new(token));
        }
        builder.build().unwrap()
    }

    async fn api(
        &self,
        token: Option<&str>,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Value {
        let response = self
            .client(token)
            .raw(method, path, body.as_ref())
            .await
            .unwrap_or_else(|error| panic!("{path}: {error}"));
        if response.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&response).unwrap()
        }
    }

    async fn account(&self, label: &str) -> Account {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("tr-{label}-{:x}", nonce % 0x1000_0000_0000);
        let registration = self
            .api(
                None,
                Method::POST,
                "users/register",
                Some(json!({
                    "username": name,
                    "email": format!("{name}@ifg.invalid"),
                    "password": format!("Temporary-Team-Review!{nonce}"),
                })),
            )
            .await;
        let session = registration["token"].as_str().unwrap().to_owned();
        let user = self
            .api(Some(&session), Method::GET, "users/me", None)
            .await;
        let pat = self
            .api(
                Some(&session),
                Method::POST,
                "users/tokens",
                Some(json!({"name": "team-review-e2e", "scopes": "repo,user"})),
            )
            .await;
        Account {
            id: user["id"].as_i64().unwrap(),
            name,
            session,
            pat: pat["token"].as_str().unwrap().into(),
        }
    }

    fn cli(&self, user: &Account, repo: &str, args: &[&str]) -> Output {
        Command::new(&self.binary)
            .current_dir(self.config.path())
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &user.pat)
            .env("IRONFORGE_CONFIG_DIR", self.config.path())
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .args(["--no-input", "-R", repo, "--json", "pr"])
            .args(args)
            .output()
            .unwrap()
    }

    fn run(&self, user: &Account, repo: &str, args: &[&str]) -> Value {
        let output = self.cli(user, repo, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn rejected(&self, user: &Account, repo: &str, args: &[&str], message: &str) {
        let output = self.cli(user, repo, args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains(message),
            "{args:?}: {error}"
        );
    }
}

fn review_gate(readiness: &Value) -> &Value {
    readiness["gates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|gate| gate["code"] == "REQUIRED_APPROVALS_MISSING")
        .unwrap()
}

#[tokio::test]
#[ignore = "requires a disposable IronForge and the matching CLI build"]
async fn personal_and_team_review_requests_keep_their_own_identity() {
    let forge = Forge::new();
    let admin = forge.account("admin").await;
    let admin_user = forge
        .api(Some(&admin.session), Method::GET, "users/me", None)
        .await;
    assert_eq!(admin_user["is_admin"], true);
    let capabilities = forge
        .api(
            Some(&admin.session),
            Method::GET,
            "collaboration/capabilities",
            None,
        )
        .await;
    let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("exact *clean* server build");
    assert_eq!(capabilities["build_commit"], expected);
    assert_eq!(capabilities["build_dirty"], false);
    eprintln!("IronForge build_commit={expected} build_dirty=false");
    let legacy = std::env::var_os("TEAM_REVIEW_TEST_LEGACY").is_some();
    assert_eq!(
        capabilities["api_capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry == "pr.team_reviewers.v1"),
        !legacy
    );

    let owner = forge.account("owner").await;
    let reviewer = forge.account("reviewer").await;
    let opted_in = forge.account("reader").await;
    let org = format!("{}-org", owner.name);
    forge
        .api(
            Some(&owner.pat),
            Method::POST,
            "orgs",
            Some(json!({"name": org, "visibility":"private"})),
        )
        .await;
    let org_api = format!("orgs/{org}");
    for user in [&reviewer, &opted_in] {
        forge
            .api(
                Some(&owner.pat),
                Method::POST,
                &format!("{org_api}/members"),
                Some(json!({"user_id":user.id, "role":"member"})),
            )
            .await;
    }
    let backend = forge
        .api(
            Some(&owner.pat),
            Method::POST,
            &format!("{org_api}/teams"),
            Some(json!({"name":"backend", "permission":"write"})),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    let docs = forge
        .api(
            Some(&owner.pat),
            Method::POST,
            &format!("{org_api}/teams"),
            Some(json!({"name":"docs", "permission":"read"})),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    for (team, user) in [(backend, &reviewer), (docs, &reviewer), (docs, &opted_in)] {
        forge
            .api(
                Some(&owner.pat),
                Method::POST,
                &format!("{org_api}/teams/{team}/members"),
                Some(json!({"user_id":user.id})),
            )
            .await;
    }
    forge
        .api(
            Some(&owner.pat),
            Method::POST,
            "repos",
            Some(json!({"org":org, "name":"work", "auto_init":true, "is_private":true})),
        )
        .await;
    let repo = format!("{org}/work");
    let repo_api = format!("repos/{repo}");
    forge
        .api(
            Some(&owner.pat),
            Method::POST,
            &format!("{repo_api}/contents/topic.txt"),
            Some(json!({"branch":"topic", "message":"add example", "content":"example\n"})),
        )
        .await;
    let backend_handle = format!("{org}/backend");
    let docs_handle = format!("{org}/docs");
    let mixed = format!("{},{backend_handle}", reviewer.name);
    let create = [
        "create",
        "--base",
        "main",
        "--head",
        "topic",
        "--title",
        "team review",
        "--reviewer",
        &mixed,
    ];
    if legacy {
        forge.rejected(
            &owner,
            &repo,
            &create,
            "does not support team review requests",
        );
        let pull = forge.run(
            &owner,
            &repo,
            &[
                "create",
                "--base",
                "main",
                "--head",
                "topic",
                "--title",
                "legacy personal",
                "--reviewer",
                &reviewer.name,
            ],
        );
        assert_eq!(pull["number"], 1);
        forge.rejected(
            &owner,
            &repo,
            &["edit", "1", "--add-reviewer", &docs_handle],
            "does not support team review requests",
        );
        let rows = forge.run(&owner, &repo, &["reviewers", "list", "1"]);
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["username"], reviewer.name);
        return;
    }
    let preview = [create.as_slice(), &["--dry-run"]].concat();
    let would_create = forge.run(&owner, &repo, &preview);
    assert_eq!(would_create["dry_run"], true);
    assert_eq!(
        would_create["requested_reviewers"],
        json!([reviewer.name, backend_handle])
    );
    let pull = forge.run(&owner, &repo, &create);
    assert_eq!(pull["number"], 1);
    let initial = forge.run(&owner, &repo, &["reviewers", "list", "1"]);
    assert_eq!(initial.as_array().unwrap().len(), 2);
    assert_eq!(initial[0]["username"], reviewer.name);
    assert_eq!(initial[1]["team_id"], backend);
    let legacy_list = forge
        .api(
            Some(&owner.pat),
            Method::GET,
            &format!("{repo_api}/pulls/1/reviewers"),
            None,
        )
        .await;
    assert_eq!(legacy_list, json!([initial[0]]));
    let edited = forge.run(
        &owner,
        &repo,
        &["edit", "1", "--add-reviewer", &docs_handle],
    );
    assert_eq!(edited["requested_reviewers"].as_array().unwrap().len(), 3);
    let added = forge.run(&owner, &repo, &["reviewers", "add", "1", &docs_handle]);
    assert_eq!(added["team_id"], docs);
    assert_eq!(added["eligible_member_count"], 2);
    forge.rejected(
        &opted_in,
        &repo,
        &["review", "1", "--approve"],
        "requires write access or a reviewer seat",
    );
    forge.rejected(
        &opted_in,
        &repo,
        &["reviewers", "remove", "1", &docs_handle],
        "only the PR author or a repository writer",
    );

    forge
        .api(
            Some(&owner.pat),
            Method::POST,
            &format!("{repo_api}/branches/protection"),
            Some(json!({"branch_name":"main", "require_approval":true, "required_approvals":1})),
        )
        .await;
    // The inherited minimum still applies when one person is requested
    // directly and through two teams.
    forge
        .api(
            Some(&owner.pat),
            Method::POST,
            &format!("{org_api}/branches/protection"),
            Some(json!({"branch_name":"ma*", "require_approval":true, "required_approvals":2})),
        )
        .await;
    let before = forge.run(&owner, &repo, &["readiness", "1"]);
    assert_eq!(review_gate(&before)["observed"]["required"], 2);
    assert_eq!(review_gate(&before)["observed"]["current"], 0);
    forge.run(&reviewer, &repo, &["review", "1", "--approve"]);
    let approval = forge.run(&reviewer, &repo, &["review", "1", "--approve"]);
    let after = forge.run(&owner, &repo, &["readiness", "1"]);
    assert_eq!(
        review_gate(&after)["observed"]["approved_by"],
        json!([reviewer.id])
    );
    assert_eq!(review_gate(&after)["observed"]["current"], 1);
    assert_eq!(review_gate(&after)["result"], "FAIL");
    forge.run(
        &owner,
        &repo,
        &[
            "dismiss-review",
            "1",
            &approval["id"].to_string(),
            "-m",
            "review again",
            "--yes",
        ],
    );
    let dismissed = forge.run(&owner, &repo, &["readiness", "1"]);
    assert_eq!(review_gate(&dismissed)["observed"]["current"], 0);

    forge
        .api(
            Some(&owner.pat),
            Method::DELETE,
            &format!("{org_api}/teams/{docs}/members/{}", opted_in.id),
            None,
        )
        .await;
    let remaining = forge.run(&owner, &repo, &["reviewers", "list", "1"]);
    assert_eq!(
        remaining
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["team_id"] == docs)
            .unwrap()["eligible_member_count"],
        1
    );
    for _ in 0..2 {
        assert_eq!(
            forge.run(
                &owner,
                &repo,
                &["reviewers", "remove", "1", &backend_handle]
            )["removed"],
            backend_handle
        );
    }
    let personal_only_removed = forge.run(
        &owner,
        &repo,
        &["edit", "1", "--remove-reviewer", &reviewer.name],
    );
    let requested = personal_only_removed["requested_reviewers"]
        .as_array()
        .unwrap();
    assert_eq!(requested.len(), 1);
    assert_eq!(requested[0]["team_id"], docs);
    forge
        .api(
            Some(&owner.pat),
            Method::DELETE,
            &format!("{org_api}/teams/{docs}"),
            None,
        )
        .await;
    assert_eq!(
        forge.run(&owner, &repo, &["reviewers", "list", "1"]),
        json!([])
    );
}
