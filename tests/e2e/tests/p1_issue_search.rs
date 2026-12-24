//! P1 group B real E2E: @me identity, issue relationships, templates,
//! attachments, comment lifecycle, search conditions and structured output
//! against a live isolated IronForge instance built from this branch.
//!
//! Run: cargo test -p ifg-e2e --test p1_issue_search --locked -- --ignored

use std::time::Duration;

use assert_cmd::Command as IfgCommand;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

fn e2e_url() -> String {
    std::env::var("IFG_E2E_URL").unwrap_or_else(|_| "http://localhost:8080".into())
}

fn run_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "p1b-e2e-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn anonymous() -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p1b-e2e")
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

fn pat_client(pat: &str) -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p1b-e2e")
        .token(Secret::new(pat))
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

async fn register_pat(username: &str, password: &str) -> (String, i64) {
    let client = anonymous();
    let register = json!({
        "username": username,
        "email": format!("{username}@ifg.invalid"),
        "password": password
    });
    let raw = client
        .raw(Method::POST, "users/register", Some(&register))
        .await
        .expect("register");
    let jwt = serde_json::from_slice::<Value>(&raw).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let raw = pat_client(&jwt)
        .raw(
            Method::POST,
            "users/tokens",
            Some(&json!({"name": format!("{username}-pat"), "scopes": "repo,user"})),
        )
        .await
        .expect("PAT");
    let value: Value = serde_json::from_slice(&raw).unwrap();
    let pat = value["token"].as_str().unwrap().to_string();
    let me: Value = serde_json::from_slice(
        &pat_client(&pat)
            .raw(Method::GET, "users/me", None)
            .await
            .unwrap(),
    )
    .unwrap();
    (pat, me["id"].as_i64().unwrap())
}

struct Harness {
    _home: TempDir,
    home: std::path::PathBuf,
    user: String,
    pat: String,
}

async fn bootstrap() -> (String, String) {
    let client = anonymous();
    for _ in 0..30 {
        if client.health().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    if let Ok(pat) = std::env::var("IFG_E2E_PAT") {
        if !pat.is_empty() {
            let me = pat_client(&pat).users().me().await.expect("PAT");
            return (me.username, pat);
        }
    }
    let id = run_id();
    let username = format!("{id}-user");
    let password = "Zq7!Pass-e2e-p1b";
    let (pat, _) = register_pat(&username, password).await;
    (username, pat)
}

async fn harness() -> Harness {
    let (user, pat) = bootstrap().await;
    let home = TempDir::new().unwrap();
    Harness {
        home: home.path().to_path_buf(),
        _home: home,
        user,
        pat,
    }
}

impl Harness {
    fn ifg(&self) -> IfgCommand {
        let mut cmd = IfgCommand::cargo_bin("ifg").unwrap();
        cmd.env("XDG_CONFIG_HOME", &self.home)
            .env("IRONFORGE_URL", e2e_url())
            .env("IRONFORGE_PAT", &self.pat)
            .env_remove("IFG_NO_INPUT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY");
        cmd
    }

    fn ifg_with_pat(&self, pat: &str) -> IfgCommand {
        let mut cmd = IfgCommand::cargo_bin("ifg").unwrap();
        cmd.env("XDG_CONFIG_HOME", &self.home)
            .env("IRONFORGE_URL", e2e_url())
            .env("IRONFORGE_PAT", pat)
            .env_remove("IFG_NO_INPUT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY");
        cmd
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let output = self.ifg().args(args).assert().success();
        String::from_utf8(output.get_output().stdout.clone()).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run_ok(args)).expect("JSON stdout")
    }
}

async fn delete_repo(pat: &str, repo: &str) {
    let _ = pat_client(pat)
        .raw(Method::DELETE, &format!("repos/{repo}"), None)
        .await;
}

async fn create_label(pat: &str, repo: &str, name: &str) {
    let raw = pat_client(pat)
        .raw(
            Method::POST,
            &format!("repos/{repo}/labels"),
            Some(&json!({"name": name, "color": "#a52648"})),
        )
        .await
        .expect("create label");
    assert_eq!(serde_json::from_slice::<Value>(&raw).unwrap()["name"], name);
}

async fn default_branch_sha(pat: &str, repo: &str) -> String {
    let raw = pat_client(pat)
        .raw(Method::GET, &format!("repos/{repo}/log?limit=1"), None)
        .await
        .expect("log");
    let log: Value = serde_json::from_slice(&raw).unwrap();
    log["commits"][0]["sha"]
        .as_str()
        .or_else(|| log["commits"][0]["commit"]["sha"].as_str())
        .or_else(|| log[0]["sha"].as_str())
        .unwrap_or_else(|| panic!("unexpected log response: {log}"))
        .to_string()
}

#[tokio::test]
#[ignore = "needs an IronForge build with the P1 B issue/search changes"]
async fn issue_search_relationships_templates_attachments_and_search() {
    let h = harness().await;
    let id = run_id();
    let repo_name = format!("{id}-repo");
    let repo = format!("{}/{}", h.user, repo_name);
    let private_name = format!("{id}-private");
    let private_repo = format!("{}/{}", h.user, private_name);
    let archived_name = format!("{id}-archived");
    let archived_repo = format!("{}/{}", h.user, archived_name);

    let (other_user, other_pat, other_id) = {
        let name = format!("{id}-other");
        let password = "Zq7!Pass-e2e-other";
        let (pat, id) = register_pat(&name, password).await;
        (name, pat, id)
    };

    h.run_ok(&["repo", "create", &repo_name, "--init"]);
    create_label(&h.pat, &repo, "bug").await;
    h.run_ok(&["-R", &repo, "milestone", "create", "v1"]);
    // Issue template committed to the default branch, then discovered.
    let files = h.home.join("template-files.json");
    std::fs::write(
        &files,
        serde_json::to_vec(&json!([{
            "operation": "create",
            "path": ".github/ISSUE_TEMPLATE/bug-report.md",
            "content": "---\nname: bug-report\ntitle: Template bug\nabout: bug template\nlabels: bug\nassignees: \"\"\n---\n\n### Steps\n"
        }]))
        .unwrap(),
    )
    .unwrap();
    let sha = default_branch_sha(&h.pat, &repo).await;
    h.run_ok(&[
        "-R",
        &repo,
        "commit",
        "create",
        "--branch",
        "main",
        "--expected-sha",
        &sha,
        "-m",
        "add issue template",
        "--files",
        files.to_str().unwrap(),
    ]);
    let templates = h.json(&["--json", "-R", &repo, "issue", "template", "list"]);
    assert!(
        templates
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "bug-report"),
        "{templates}"
    );
    let templated = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "create",
        "--issue-template",
        "bug-report",
    ]);
    assert_eq!(templated["title"], "Template bug");
    assert_eq!(templated["labels"], json!("[\"bug\"]"));

    // @me in list/create/edit/search with a normal PAT.
    let assigned = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "create",
        "-t",
        "alphaword milestone issue",
        "-b",
        &format!("mentions @{other_user}"),
        "--assignee",
        "@me",
        "--assignee",
        &other_user,
        "--milestone",
        "v1",
        "--label",
        "bug",
    ]);
    let assigned_number = assigned["number"].as_i64().unwrap().to_string();
    let list_me = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "list",
        "--assignee",
        "@me",
        "--author",
        "@me",
    ]);
    assert!(list_me
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["number"].as_i64() == Some(assigned_number.parse().unwrap())));

    // Relationships on create and edit, validation leaves no new issue.
    let base_issue = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "create",
        "-t",
        "betaword relation base",
        "--assignee",
        &other_user,
    ]);
    let base_number = base_issue["number"].as_i64().unwrap();
    let before = h
        .json(&["--json", "-R", &repo, "issue", "list", "--state", "all"])
        .as_array()
        .unwrap()
        .len() as i64;
    h.ifg()
        .args([
            "-R",
            &repo,
            "issue",
            "create",
            "-t",
            "invalid relation",
            "--parent",
            "9999",
        ])
        .assert()
        .failure()
        .code(8);
    h.ifg()
        .args([
            "-R",
            &repo,
            "issue",
            "create",
            "-t",
            "cycle relation",
            "--parent",
            &assigned_number,
            "--child",
            &assigned_number,
        ])
        .assert()
        .failure();
    assert_eq!(
        h.json(&["--json", "-R", &repo, "issue", "list", "--state", "all"])
            .as_array()
            .unwrap()
            .len() as i64,
        before,
        "rejected relationship creates must not add issues"
    );
    let linked = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "create",
        "-t",
        "gammaword linked",
        "--parent",
        &assigned_number,
        "--child",
        &base_number.to_string(),
        "--blocked-by",
        &base_number.to_string(),
        "--blocks",
        &assigned_number,
    ]);
    let linked_number = linked["number"].as_i64().unwrap().to_string();
    let relation = h.json(&["--json", "-R", &repo, "issue", "relation", &linked_number]);
    assert_eq!(
        relation["parent"]["number"],
        assigned_number.parse::<i64>().unwrap()
    );
    assert!(relation["children"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["number"] == base_number));
    // Editing title plus relationships in one request.
    let edited = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "edit",
        &linked_number,
        "--title",
        "gammaword renamed",
        "--remove-blocked-by",
        &base_number.to_string(),
    ]);
    assert_eq!(edited["title"], "gammaword renamed");
    let relation = h.json(&["--json", "-R", &repo, "issue", "relation", &linked_number]);
    assert_eq!(relation["blocked_by"], json!([]));
    h.run_ok(&[
        "-R",
        &repo,
        "issue",
        "edit",
        &linked_number,
        "--add-blocked-by",
        &base_number.to_string(),
    ]);
    let relation = h.json(&["--json", "-R", &repo, "issue", "relation", &linked_number]);
    assert!(relation["blocked_by"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["number"] == base_number));

    // Idempotent create with a relation.
    let key_args = [
        "--json",
        "--idempotency-key",
        "p1b-rel-idem",
        "-R",
        &repo,
        "issue",
        "create",
        "-t",
        "idem relation",
        "--parent",
        &assigned_number,
    ];
    let first = h.json(&key_args);
    let second = h.json(&key_args);
    assert_eq!(first["number"], second["number"]);

    // Create with attachments and report.
    let evidence = h.home.join("evidence.txt");
    std::fs::write(&evidence, b"real e2e attachment").unwrap();
    let with_file = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "create",
        "-t",
        "issue with attachment",
        "--attach",
        evidence.to_str().unwrap(),
    ]);
    assert_eq!(with_file["ok"], true);
    assert_eq!(with_file["attachments"].as_array().unwrap().len(), 1);
    let attached_number = with_file["issue"]["number"].as_i64().unwrap().to_string();
    let listed = h.run_ok(&["-R", &repo, "issue", "attachment", "list", &attached_number]);
    assert!(listed.contains("evidence.txt"), "{listed}");

    // Comment edit-last with --create-if-none and comment attachments.
    let first_comment = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "comment",
        &attached_number,
        "--edit-last",
        "--create-if-none",
        "-b",
        "first comment",
    ]);
    assert_eq!(first_comment["body"], "first comment");
    let edited_comment = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "comment",
        &attached_number,
        "--edit-last",
        "-b",
        "edited comment",
    ]);
    assert_eq!(edited_comment["body"], "edited comment");
    let _ = edited_comment["id"].as_i64().unwrap();
    let with_comment_attachment = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "comment",
        &attached_number,
        "-b",
        "comment with file",
        "--attach",
        evidence.to_str().unwrap(),
    ]);
    assert_eq!(with_comment_attachment["ok"], true);
    assert_eq!(with_comment_attachment["action"], "created");
    let comment_id = with_comment_attachment["comment"]["id"]
        .as_i64()
        .unwrap()
        .to_string();
    let comment_assets = h.run_ok(&[
        "-R",
        &repo,
        "issue",
        "attachment",
        "list",
        &comment_id,
        "--comment",
    ]);
    assert!(comment_assets.contains("evidence.txt"), "{comment_assets}");

    // Search conditions: milestone, mentions, participant, owner.
    let found = h.json(&[
        "--json",
        "search",
        "issues",
        "alphaword",
        "--milestone",
        "v1",
        "--mentions",
        &other_user,
        "--participant",
        &h.user,
        "--owner",
        &h.user,
        "--owner",
        "someone-else",
    ]);
    assert_eq!(found["total"], 1, "{found}");
    assert_eq!(
        found["results"][0]["number"].as_i64().unwrap(),
        assigned_number.parse::<i64>().unwrap()
    );
    let hits = h.json(&[
        "--json",
        "search",
        "issues",
        "alphaword",
        "--items",
        "--fields",
        "number,title",
    ]);
    assert_eq!(hits[0]["title"], "alphaword milestone issue");
    let strict_missing = h
        .ifg()
        .args([
            "--json",
            "search",
            "issues",
            "alphaword",
            "--items",
            "--fields",
            "number,missing",
            "--strict-fields",
        ])
        .assert()
        .failure()
        .code(1)
        .stdout("");
    assert!(
        String::from_utf8_lossy(&strict_missing.get_output().stderr).contains("missing field(s)")
    );
    let jsonl = h.run_ok(&[
        "search",
        "issues",
        "alphaword",
        "--items",
        "--jsonl",
        "--fields",
        "number,title",
    ]);
    assert_eq!(jsonl.lines().count(), 1, "{jsonl}");
    let paths = h.json(&[
        "--json",
        "search",
        "issues",
        "alphaword",
        "--items",
        "--list-fields",
    ]);
    assert!(paths
        .as_array()
        .unwrap()
        .iter()
        .any(|path| path == "number"));
    let envelope = h.json(&["--json", "search", "issues", "alphaword"]);
    assert!(envelope["results"].is_array());
    assert!(envelope["page"].is_number());

    // Private repository: visible before collaborator revocation, hidden and
    // excluded from the total afterwards.
    h.run_ok(&["repo", "create", &private_name, "--init", "--private"]);
    let secret = h.json(&[
        "--json",
        "-R",
        &private_repo,
        "issue",
        "create",
        "-t",
        "privateword issue",
        "--assignee",
        &other_user,
    ]);
    assert!(secret["number"].is_i64());
    let added: Value = serde_json::from_slice(
        &pat_client(&h.pat)
            .raw(
                Method::POST,
                &format!("repos/{private_repo}/collaborators"),
                Some(&json!({"username": other_user, "permission": "read"})),
            )
            .await
            .expect("add collaborator"),
    )
    .unwrap();
    assert_eq!(added["user_id"].as_i64(), Some(other_id));
    let visible: Value = serde_json::from_slice(
        &pat_client(&other_pat)
            .raw(Method::GET, "search?type=issues&q=privateword", None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(visible["total"], 1);
    let revoked = pat_client(&h.pat)
        .raw(
            Method::DELETE,
            &format!("repos/{private_repo}/collaborators/{other_id}"),
            None,
        )
        .await;
    assert!(revoked.is_ok(), "revoke: {revoked:?}");
    let hidden: Value = serde_json::from_slice(
        &pat_client(&other_pat)
            .raw(Method::GET, "search?type=issues&q=privateword", None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(hidden["total"], 0);
    assert_eq!(hidden["results"], json!([]));

    // Archived repository search.
    h.run_ok(&["repo", "create", &archived_name, "--init"]);
    h.run_ok(&[
        "-R",
        &archived_repo,
        "issue",
        "create",
        "-t",
        "archivedword issue",
    ]);
    pat_client(&h.pat)
        .raw(
            Method::POST,
            &format!("repos/{archived_repo}/archive"),
            None,
        )
        .await
        .expect("archive");
    let archived = h.json(&[
        "--json",
        "search",
        "issues",
        "archivedword",
        "--archived",
        "--owner",
        &h.user,
    ]);
    assert!(archived["results"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["title"] == "archivedword issue"));

    // A repository-restricted token lacks the user scope: @me fails with a
    // clear error and does not drop the filter; explicit usernames work.
    let restricted_raw = pat_client(&h.pat)
        .raw(
            Method::POST,
            "users/tokens",
            Some(&json!({
                "name": format!("{id}-restricted"),
                "scopes": "repo:read",
                "repos": [repo]
            })),
        )
        .await
        .expect("restricted PAT");
    let restricted = serde_json::from_slice::<Value>(&restricted_raw).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let denied = h
        .ifg_with_pat(&restricted)
        .args(["-R", &repo, "issue", "list", "--assignee", "@me"])
        .assert()
        .failure()
        .code(4);
    let stderr = String::from_utf8_lossy(&denied.get_output().stderr);
    assert!(stderr.contains("user` scope"), "{stderr}");
    assert!(stderr.contains("cannot resolve @me"), "{stderr}");
    h.ifg_with_pat(&restricted)
        .args([
            "-R",
            &repo,
            "issue",
            "list",
            "--assignee",
            &other_user,
            "--json",
        ])
        .assert()
        .success();

    delete_repo(&h.pat, &repo).await;
    delete_repo(&h.pat, &private_repo).await;
    delete_repo(&h.pat, &archived_repo).await;
}
