//! P1 group C real E2E: issue create/edit/comment, attachments and label
//! clone against a live isolated IronForge instance.
//! Run: cargo test -p ifg-e2e --test p1_issue_collab --locked -- --ignored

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
        "p1c-e2e-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn anonymous() -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p1c-e2e")
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

fn pat_client(pat: &str) -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p1c-e2e")
        .token(Secret::new(pat))
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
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
    let password = "Zq7!Pass-e2e-p1c";
    let register = json!({"username": username, "email": format!("{username}@ifg.invalid"), "password": password});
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
            Some(&json!({"name": format!("{id}-pat"), "scopes": "repo,user"})),
        )
        .await
        .expect("PAT");
    let pat = serde_json::from_slice::<Value>(&raw).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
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

    fn run_ok(&self, args: &[&str]) -> String {
        let output = self.ifg().args(args).assert().success();
        String::from_utf8(output.get_output().stdout.clone()).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run_ok(args)).expect("JSON stdout")
    }
}

fn page(items: Value) -> Value {
    let total = items.as_array().map(Vec::len).unwrap_or(0);
    json!({
        "data": items,
        "pagination": {"page": 1, "per_page": 100, "total": total, "total_pages": 1,
                       "has_next": false, "has_prev": false}
    })
}

async fn create_label(pat: &str, owner: &str, repo: &str, name: &str, color: &str) {
    let raw = pat_client(pat)
        .raw(
            Method::POST,
            &format!("repos/{owner}/{repo}/labels"),
            Some(&json!({"name": name, "color": color})),
        )
        .await
        .expect("create label");
    assert_eq!(serde_json::from_slice::<Value>(&raw).unwrap()["name"], name);
}

#[tokio::test]
#[ignore = "needs a live IronForge (scripts/e2e.sh / isolated image)"]
async fn issue_collaboration_attachments_and_label_clone() {
    let h = harness().await;
    let name = format!("{}-p1c", run_id());
    let repo = format!("{}/{}", h.user, name);
    h.run_ok(&["repo", "create", &name, "--init"]);
    let _ = page(json!([]));
    create_label(&h.pat, &h.user, &name, "bug", "a52648").await;
    create_label(&h.pat, &h.user, &name, "old", "112233").await;
    // Source repository for label clone.
    let source = format!("{}-src", run_id());
    let source_repo = format!("{}/{}", h.user, source);
    h.run_ok(&["repo", "create", &source, "--init"]);
    create_label(&h.pat, &h.user, &source, "bug", "ff0000").await;
    create_label(&h.pat, &h.user, &source, "cloned", "00aa00").await;

    // create with @me assignee and milestone
    let milestone = h.run_ok(&["-R", &repo, "milestone", "create", "v1"]);
    assert!(milestone.contains("v1"));
    let created = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "create",
        "-t",
        "collab e2e",
        "--label",
        "bug",
        "--assignee",
        "@me",
        "--milestone",
        "v1",
    ]);
    assert_eq!(created["assignees"], json!([h.user]));
    assert_eq!(created["milestone_title"], json!("v1"));
    let number = created["number"].as_i64().unwrap().to_string();

    // comment from stdin, edit-last, then delete-last with --yes
    let commented = h
        .ifg()
        .args(["-R", &repo, "issue", "comment", &number, "--body-file", "-"])
        .write_stdin("first comment\n")
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&commented.get_output().stdout).contains("Commented"));
    let edited = h.run_ok(&[
        "-R",
        &repo,
        "issue",
        "comment",
        &number,
        "--edit-last",
        "-b",
        "edited comment",
    ]);
    assert!(edited.contains("Updated comment"));

    // incremental edit + clear, plus multi-number batch dry-run
    let second = h.json(&["--json", "-R", &repo, "issue", "create", "-t", "second"]);
    let second_number = second["number"].as_i64().unwrap().to_string();
    let preview = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "edit",
        &number,
        &second_number,
        "--add-label",
        "old",
        "--remove-label",
        "bug",
        "--dry-run",
    ]);
    assert_eq!(preview.as_array().map(Vec::len), Some(2));
    let updated = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "edit",
        &number,
        "--remove-label",
        "bug",
        "--add-label",
        "old",
        "--clear-assignees",
        "--remove-milestone",
    ]);
    assert_eq!(updated["labels"], json!("[\"old\"]"));
    assert_eq!(updated["assignees"], json!([]));
    assert!(updated["milestone_id"].is_null());

    // attachments: upload, list, view, download and path conflict
    let evidence = h.home.join("evidence.txt");
    std::fs::write(&evidence, b"e2e attachment").unwrap();
    let uploaded = h.json(&[
        "--json",
        "--idempotency-key",
        "p1c-e2e-asset",
        "-R",
        &repo,
        "issue",
        "attachment",
        "upload",
        &number,
        evidence.to_str().unwrap(),
    ]);
    let attachment_id = uploaded["id"].as_i64().unwrap().to_string();
    let listed = h.run_ok(&["-R", &repo, "issue", "attachment", "list", &number]);
    assert!(listed.contains("evidence.txt"));
    let viewed = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "attachment",
        "view",
        &number,
        &attachment_id,
    ]);
    assert_eq!(viewed["name"], "evidence.txt");
    let out_dir = TempDir::new().unwrap();
    let out = out_dir.path().join("out.txt");
    std::fs::write(&out, b"occupied").unwrap();
    h.ifg()
        .args([
            "-R",
            &repo,
            "issue",
            "attachment",
            "download",
            &number,
            &attachment_id,
            "-o",
            out.to_str().unwrap(),
        ])
        .assert()
        .code(2);
    h.run_ok(&[
        "-R",
        &repo,
        "issue",
        "attachment",
        "download",
        &number,
        &attachment_id,
        "-o",
        out.to_str().unwrap(),
        "--clobber",
    ]);
    assert_eq!(std::fs::read(&out).unwrap(), b"e2e attachment");

    // label clone default skips existing; --overwrite updates it.
    let cloned = h.run_ok(&["-R", &repo, "label", "clone", &source_repo]);
    assert!(cloned.contains("Skipped existing label 'bug'"), "{cloned}");
    assert!(cloned.contains("Created label 'cloned'"), "{cloned}");
    let overwritten = h.run_ok(&["-R", &repo, "label", "clone", &source_repo, "--overwrite"]);
    assert!(overwritten.contains("Updated label 'bug'"), "{overwritten}");
    let labels = h.json(&["--json", "-R", &repo, "label", "list"]);
    let bug = labels
        .as_array()
        .unwrap()
        .iter()
        .find(|label| label["name"] == "bug")
        .unwrap();
    assert_eq!(bug["color"], "#ff0000");

    // delete-last
    let deleted = h.json(&[
        "--json",
        "-R",
        &repo,
        "issue",
        "comment",
        &number,
        "--delete-last",
        "--yes",
    ]);
    assert_eq!(deleted["deleted"], true);

    // cleanup repositories
    let client = pat_client(&h.pat);
    let _ = client
        .raw(Method::DELETE, &format!("repos/{repo}"), None)
        .await;
    let _ = client
        .raw(Method::DELETE, &format!("repos/{source_repo}"), None)
        .await;
}

#[tokio::test]
#[ignore = "needs an IronForge build with issue relationships"]
async fn relation_round_trip_with_reverse_links_cycles_and_versions() {
    let h = harness().await;
    let name = run_id();
    let repo = format!("{}/{}", h.user, name);
    h.run_ok(&["repo", "create", &name, "--init", "--private"]);
    for title in ["Parent", "Child", "Blocker"] {
        h.run_ok(&["-R", &repo, "issue", "create", "--title", title]);
    }
    let links = |args: &[&str]| {
        let mut all = vec!["-R", repo.as_str(), "--json", "issue", "relation"];
        all.extend_from_slice(args);
        h.json(&all)
    };
    let initial = links(&["2"]);
    let ts = initial["updated_at"].as_str().unwrap();
    let parent = links(&["set-parent", "2", "1", "--expected-updated-at", ts]);
    assert_eq!(parent["parent"]["number"], 1);
    assert_eq!(links(&["1"])["children"][0]["number"], 2);
    for args in [
        vec!["set-parent", "1", "2"],
        vec!["clear-parent", "2", "--yes", "--expected-updated-at", ts],
    ] {
        h.ifg()
            .args(["-R", &repo, "issue", "relation"])
            .args(args)
            .assert()
            .failure();
    }
    let result = links(&[
        "add-dependency",
        "2",
        "3",
        "--idempotency-key",
        "rel-blocker",
    ]);
    assert_eq!(result["blocked_by"][0]["number"], 3);
    assert_eq!(links(&["3"])["blocks"][0]["number"], 2);
    h.ifg()
        .args(["-R", &repo, "issue", "relation", "add-dependency", "3", "2"])
        .assert()
        .failure();
    assert!(links(&["clear-parent", "2", "--yes"])["parent"].is_null());
    assert_eq!(
        links(&["remove-dependency", "2", "3", "--yes"])["blocked_by"],
        json!([])
    );
    assert_eq!(links(&["3"])["blocks"], json!([]));
    assert_eq!(links(&["1"])["children"], json!([]));
    pat_client(&h.pat)
        .raw(Method::DELETE, &format!("repos/{repo}"), None)
        .await
        .unwrap();
}
