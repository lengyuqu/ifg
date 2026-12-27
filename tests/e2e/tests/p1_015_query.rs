//! List queries and mixed issue/PR search against a clean isolated IronForge build.

use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Account {
    client: Client,
    url: String,
    name: String,
    id: i64,
    pat: String,
    config: TempDir,
}

impl Account {
    async fn register(tag: &str) -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("isolated IronForge URL");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("query-{tag}-{}", nonce % 1_000_000_000);
        let anonymous = Client::builder(&url)
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let registered: Value = anonymous
            .send(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username":name, "email":format!("{name}@example.invalid"),
                    "password":format!("Disposable-Z8!{nonce}"),
                })),
            )
            .await
            .unwrap();
        let session = Client::builder(&url)
            .token(Secret::new(registered["token"].as_str().unwrap()))
            .build()
            .unwrap();
        let id = session.users().me().await.unwrap().id;
        let token: Value = session
            .send(
                Method::POST,
                "users/tokens",
                Some(&json!({"name":"query-e2e","scopes":"repo,user"})),
            )
            .await
            .unwrap();
        let pat = token["token"].as_str().unwrap().to_owned();
        let client = Client::builder(&url)
            .token(Secret::new(pat.clone()))
            .build()
            .unwrap();
        Self {
            client,
            url,
            name,
            id,
            pat,
            config: tempfile::tempdir().unwrap(),
        }
    }

    async fn api(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let result = self
            .client
            .raw(method, path, body.as_ref())
            .await
            .unwrap_or_else(|error| panic!("{path}: {error}"));
        if result.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&result).unwrap()
        }
    }

    async fn create_repo(&self, name: &str) -> String {
        self.api(
            Method::POST,
            "repos",
            Some(json!({
                "name":name, "auto_init":true, "default_branch":"main", "is_private":true
            })),
        )
        .await;
        format!("{}/{name}", self.name)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(std::env::var_os("CARGO_BIN_EXE_ifg").expect("fresh ifg binary"))
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &self.pat)
            .env("IRONFORGE_CONFIG_DIR", self.config.path())
            .env_remove("IFG_NO_INPUT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .args(args)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let result = self.run(args);
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&result.stdout).unwrap()
    }
}

#[tokio::test]
#[ignore = "requires an isolated IronForge with exact clean build provenance"]
async fn scoped_lists_keep_rows_and_mixed_search_obeys_visibility() {
    let owner = Account::register("owner").await;
    let viewer = Account::register("viewer").await;
    let repo = owner.create_repo("shared").await;
    let hidden = owner.create_repo("hidden").await;
    let build = owner
        .api(
            Method::GET,
            &format!("repos/{repo}/collaboration/capabilities"),
            None,
        )
        .await;
    let sha = std::env::var("IFG_E2E_BUILD_COMMIT").expect("clean IronForge build SHA");
    assert_eq!(sha.len(), 40);
    assert_eq!(build["build_commit"], sha);
    assert_eq!(build["build_dirty"], false);
    eprintln!("build_commit={sha} build_dirty=false");

    owner
        .api(
            Method::POST,
            &format!("repos/{repo}/collaborators"),
            Some(json!({"user_id":viewer.id,"permission":"read"})),
        )
        .await;
    for target in [&repo, &hidden] {
        owner
            .api(
                Method::POST,
                &format!("repos/{target}/labels"),
                Some(json!({"name":"triage","color":"#a52648"})),
            )
            .await;
        owner.api(Method::POST, &format!("repos/{target}/issues"), Some(json!({
            "title":"Shared query", "body":format!("Ping @{} and (@platform/infra)", owner.name),
            "labels":["triage"]
        }))).await;
    }
    owner
        .api(
            Method::POST,
            &format!("repos/{repo}/refs/branches"),
            Some(json!({"name":"query-head","source":"refs/heads/main"})),
        )
        .await;
    owner.api(Method::POST, &format!("repos/{repo}/contents/query.txt"),
        Some(json!({"branch":"query-head","content":"query fixture\n","message":"Add query fixture"}))).await;
    owner.api(Method::POST, &format!("repos/{repo}/pulls"),
        Some(json!({"title":"Query PR","body":"Review (@platform/infra)","head":"query-head","base":"main"}))).await;

    let issue_query = "is:open author:@me no:assignee label:triage no:milestone";
    let pr_query = "is:open author:@me review:none checks:pending";
    for (item, search, query) in [("issue", "issues", issue_query), ("pr", "prs", pr_query)] {
        let ordinary = owner.json(&[item, "list", "-R", &repo, "--json"]);
        let advanced = owner.json(&[item, "list", "-R", &repo, "--query", query, "--json"]);
        let searched = owner.json(&["search", search, "-R", &repo, query, "--json"]);
        assert_eq!(advanced, ordinary);
        assert_eq!(advanced[0]["number"], 1);
        assert_eq!(advanced[0]["id"], searched["results"][0]["id"]);
        assert_eq!(
            owner.json(&[item, "list", "-R", &repo, "-S", "is:open", "--json"]),
            json!([])
        );
    }
    assert_eq!(
        owner
            .json(&["issue", "list", "-R", &repo, "--mention", "@me", "--json"])
            .as_array()
            .unwrap()
            .len(),
        1
    );

    owner
        .api(
            Method::POST,
            &format!("repos/{repo}/issues/1/comments"),
            Some(json!({"body":"Count this comment"})),
        )
        .await;
    owner
        .api(
            Method::POST,
            &format!("repos/{repo}/issues/1/reactions"),
            Some(json!({"content":"+1"})),
        )
        .await;
    assert_eq!(
        owner.json(&[
            "search",
            "issues",
            "--interactions",
            "2",
            "--reactions",
            "1",
            "-R",
            &repo,
            "--json"
        ])["total"],
        1
    );
    assert_eq!(
        owner.json(&[
            "search",
            "prs",
            "--merged-at",
            ">=2020-01-01",
            "--no-milestone",
            "-R",
            &repo,
            "--json"
        ])["total"],
        0
    );
    let args = [
        "search",
        "issues",
        "is:open",
        "--include-prs",
        "--no-milestone",
        "--team-mentions",
        "platform/infra",
        "--owner",
        &owner.name,
        "--json",
    ];
    let visible = viewer.json(&args);
    assert_eq!(visible["total"], 2);
    let rows = visible["results"].as_array().unwrap();
    assert!(rows
        .iter()
        .any(|row| row["result_type"] == "issue" && row["number"] == 1));
    assert!(rows
        .iter()
        .any(|row| row["result_type"] == "pull" && row["number"] == 1));
    assert!(rows.iter().all(|row| row["repo_name"] == "shared"));
    owner
        .api(
            Method::DELETE,
            &format!("repos/{repo}/collaborators/{}", viewer.id),
            None,
        )
        .await;
    assert_eq!(viewer.json(&args)["total"], 0);
    let denied = viewer.run(&["pr", "list", "-R", &repo, "--query", "is:open", "--json"]);
    assert!(!denied.status.success());
    assert!(denied.stdout.is_empty());
}
