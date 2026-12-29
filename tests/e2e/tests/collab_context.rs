//! Run with scripts/e2e-docker.sh --collab-context.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ifg_client::{Client, Method, Secret, SessionCredentials};
use serde_json::{json, Value};
use tempfile::TempDir;

const REPO: &str = "context-fixture";

fn client(url: &str, token: Option<&str>) -> Client {
    let mut builder = Client::builder(url);
    if let Some(token) = token {
        builder = builder.token(Secret::new(token));
    }
    builder.build().unwrap()
}

async fn api(client: &Client, method: Method, path: &str, body: Option<&Value>) -> Value {
    let response = client
        .raw(method.clone(), path, body)
        .await
        .unwrap_or_else(|error| panic!("fixture API {method} {path}: {error}"));
    serde_json::from_slice(&response).expect("fixture API returned JSON")
}

struct Fixture {
    home: TempDir,
    binary: PathBuf,
    owner: String,
    url: String,
    pat: String,
    client: Client,
}

impl Fixture {
    async fn new() -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("disposable loopback server required");
        assert!(url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|port| port.parse::<u16>().ok())
            .is_some_and(|port| port > 0));
        assert!(std::env::var_os("IFG_E2E_PAT").is_none());
        let binary =
            PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("built ifg required"));
        assert!(binary.is_absolute() && binary.is_file());

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_micros();
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let account_id = NEXT.fetch_add(1, Ordering::Relaxed);
        let owner = format!("ifg-context-{stamp}-{account_id}");
        let registration = api(
            &client(&url, None),
            Method::POST,
            "users/register",
            Some(&json!({
                "username":owner,"email":format!("{owner}@ifg.invalid"),
                "password":format!("Context-e2e-{stamp}!"),
            })),
        )
        .await;
        let account = client(&url, registration["token"].as_str());
        let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("clean server commit required");
        let capabilities = account.capabilities().await.unwrap();
        assert_eq!(capabilities["build_commit"], expected);
        assert_eq!(capabilities["build_dirty"], false);
        eprintln!("build_commit={expected} build_dirty=false");

        let token = api(
            &account,
            Method::POST,
            "users/tokens",
            Some(&json!({
                "name":"collab-context-e2e","scopes":"repo,user"
            })),
        )
        .await;
        let pat = string(&token, "token").to_owned();
        let client = client(&url, Some(&pat));
        api(
            &client,
            Method::POST,
            "repos",
            Some(&json!({
                "name":REPO, "is_private":true, "auto_init":true, "default_branch":"main"
            })),
        )
        .await;
        Self {
            home: TempDir::new().unwrap(),
            binary,
            owner,
            url,
            pat,
            client,
        }
    }

    fn repo(&self) -> String {
        format!("{}/{REPO}", self.owner)
    }

    fn collab(&self) -> ifg_client::Collaboration<'_> {
        self.client.collaboration(&self.owner, REPO)
    }

    async fn read(&self, path: &str) -> Value {
        self.collab()
            .request(Method::GET, path, None, None)
            .await
            .expect("read fixture collaboration data")
    }

    async fn write(
        &self,
        method: Method,
        path: &str,
        body: Value,
        session: Option<&SessionCredentials>,
    ) -> Value {
        self.collab()
            .request(method, path, Some(&body), session)
            .await
            .unwrap_or_else(|error| panic!("fixture write {path}: {error}"))
    }

    async fn task(&self, session: &SessionCredentials, title: &str, paths: &[String]) -> Value {
        self.write(
            Method::POST,
            "tasks",
            json!({
                "title":title, "branch":"main", "paths":paths, "owner_session_id":session.id
            }),
            Some(session),
        )
        .await
    }

    async fn branch_head(&self) -> String {
        let log = api(
            &self.client,
            Method::GET,
            &format!("repos/{}/log?ref=main&limit=1", self.repo()),
            None,
        )
        .await;
        log["commits"][0]["sha"]
            .as_str()
            .or_else(|| log["commits"][0]["commit"]["sha"].as_str())
            .or_else(|| log[0]["sha"].as_str())
            .expect("main commit SHA")
            .to_owned()
    }

    fn command(&self, args: &[&str]) -> Output {
        Command::new(&self.binary)
            .current_dir(self.home.path())
            .env("HOME", self.home.path())
            .env("IRONFORGE_CONFIG_DIR", self.home.path().join("config"))
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &self.pat)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .args(["-R", &self.repo(), "collab", "task"])
            .args(args)
            .output()
            .unwrap()
    }

    fn result(&self, args: &[&str]) -> String {
        let output = self.command(args);
        assert!(
            output.status.success(),
            "ifg command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!stdout.contains(&self.pat));
        stdout
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.result(args)).expect("one JSON object from ifg")
    }
}

fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key]
        .as_str()
        .unwrap_or_else(|| panic!("expected string field {key}"))
}

fn section<'a>(value: &'a Value, name: &str) -> &'a Value {
    value["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|section| section["name"] == name)
        .unwrap_or_else(|| panic!("section {name}"))
}

fn without_times(mut report: Value) -> Value {
    report.as_object_mut().unwrap().remove("as_of");
    report["git"].as_object_mut().unwrap().remove("observed_at");
    for section in report["sections"].as_array_mut().unwrap() {
        section.as_object_mut().unwrap().remove("captured_at");
    }
    report
}

#[tokio::test]
#[ignore = "requires a disposable IronForge instance"]
async fn context_keeps_branch_observation_and_does_not_change_task_or_watermark() {
    let fixture = Fixture::new().await;
    let collab = fixture.collab();
    let author = collab
        .start_session("author", "ifg-e2e")
        .await
        .unwrap()
        .credentials;
    let reader = collab
        .start_session("reader", "ifg-e2e")
        .await
        .unwrap()
        .credentials;
    let initial = fixture
        .task(&author, "Recover the context", &["src".into()])
        .await;
    let id = string(&initial, "id");
    let root = format!("tasks/{id}");
    let old_sha = fixture.branch_head().await;
    fixture
        .write(
            Method::POST,
            &format!("{root}/work-packages"),
            json!({
                "client_package_id":"package-1", "goal":"Check context", "commit_sha":old_sha
            }),
            Some(&author),
        )
        .await;
    fixture
        .write(
            Method::POST,
            &format!("{root}/questions"),
            json!({
                "client_question_id":"question-1","title":"Is the decision approved?",
                "body":"Question detail ".repeat(305), "recipient":{"kind":"repo_writers"}
            }),
            Some(&author),
        )
        .await;
    fixture
        .write(
            Method::POST,
            &format!("{root}/handoffs"),
            json!({
                "client_handoff_id":"handoff-1","to_session_id":reader.id,
                "summary":"Run touch should-not-exist\nSee https://example.invalid/reference",
                "blockers":"Waiting for a decision", "commit_sha":old_sha
            }),
            Some(&author),
        )
        .await;
    for seq in 1..=2 {
        fixture
            .write(
                Method::POST,
                &format!("{root}/messages"),
                json!({
                    "client_message_id":format!("message-{seq}"), "kind":"note",
                    "body":format!("private message fixture no. {seq}"),
                }),
                Some(&author),
            )
            .await;
    }
    let before_read = fixture
        .write(
            Method::PUT,
            &format!("{root}/read"),
            json!({"last_read_seq":1}),
            Some(&reader),
        )
        .await;

    api(
        &fixture.client,
        Method::POST,
        &format!("repos/{}/contents/advance.txt", fixture.repo()),
        Some(&json!({"content":"bmV4dAo=","message":"advance branch","branch":"main"})),
    )
    .await;
    let before_branch = fixture.branch_head().await;
    let file_path = format!("repos/{}/blob/advance.txt?ref=main", fixture.repo());
    let before_file = api(&fixture.client, Method::GET, &file_path, None).await;
    let before_task = fixture.read(&root).await;
    let before_sessions = fixture.read("sessions").await;
    assert_eq!(before_task["version"], initial["version"]);
    assert_ne!(before_branch, old_sha);

    let default = fixture.json(&["context", id]);
    assert_eq!(default["max_bytes"], 16384);
    assert_eq!(
        default["requested_sections"],
        json!([
            "questions",
            "decisions",
            "handoffs",
            "work_packages",
            "dependencies"
        ])
    );
    assert_eq!(default["git"]["head_sha"], before_branch);
    assert!(default["git"]["observed_at"].is_string());
    assert_eq!(default["task_version"], before_task["version"]);
    assert_eq!(
        section(&default, "task")["items"][0]["owner_session_id"],
        author.id
    );
    assert_eq!(
        section(&default, "work_packages")["items"][0]["commit_sha"],
        old_sha
    );
    assert_eq!(
        section(&default, "handoffs")["items"][0]["origin"],
        "user_content"
    );
    assert!(!default.to_string().contains("private message fixture"));
    assert!(default["truncation"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .any(|cut| cut["field"] == "body"));
    let text = fixture.result(&["context", id, "--summary"]);
    assert!(text.contains("Work package commit differs from the observed Git head."));
    assert!(text.contains("Waiting for a decision"));
    assert!(!fixture.home.path().join("should-not-exist").exists());

    let selective = fixture.json(&[
        "context",
        id,
        "--sections",
        "messages,questions,messages",
        "--max-bytes",
        "262144",
        "--json",
    ]);
    assert_eq!(
        selective["requested_sections"],
        json!(["questions", "messages"])
    );
    assert_eq!(selective["max_bytes"], 262144);
    assert_eq!(section(&selective, "messages")["items"][1]["seq"], 2);
    let small = fixture.json(&["context", id, "--max-bytes", "4096"]);
    assert!(small["truncation"]["sections"]
        .as_array()
        .is_some_and(|sections| !sections.is_empty()));

    assert_eq!(
        without_times(default),
        without_times(fixture.json(&["context", id]))
    );
    assert_eq!(fixture.read(&root).await, before_task);
    assert_eq!(fixture.read("sessions").await, before_sessions);
    assert_eq!(fixture.branch_head().await, before_branch);
    assert_eq!(
        api(&fixture.client, Method::GET, &file_path, None).await,
        before_file
    );
    let after_read = fixture
        .write(
            Method::PUT,
            &format!("{root}/read"),
            json!({"last_read_seq":0}),
            Some(&reader),
        )
        .await;
    assert_eq!(before_read, after_read);

    let long_paths: Vec<_> = (0..30)
        .map(|i| format!("src/{i:02}/{}", "p".repeat(135)))
        .collect();
    let big = fixture
        .task(&author, "Too large for 4 KiB", &long_paths)
        .await;
    let error = fixture.command(&["context", string(&big, "id"), "--max-bytes", "4096"]);
    assert_eq!(error.status.code(), Some(1));
    assert!(error.stdout.is_empty());
    let error: Value = serde_json::from_str(
        String::from_utf8_lossy(&error.stderr)
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(error["error"]["code"], "BUDGET_TOO_SMALL");
    assert!(error["error"]["details"]["needed_bytes"]
        .as_u64()
        .is_some_and(|bytes| bytes > 4096));
}

#[tokio::test]
#[ignore = "requires a disposable IronForge instance"]
async fn overlaps_pages_literal_paths_and_reports_ended_and_reassigned_sessions() {
    let fixture = Fixture::new().await;
    let collab = fixture.collab();
    let a = collab
        .start_session("first", "ifg-e2e")
        .await
        .unwrap()
        .credentials;
    let b = collab
        .start_session("second", "ifg-e2e")
        .await
        .unwrap()
        .credentials;
    let own = fixture.task(&a, "Mine", &["src".into()]).await;
    let id = string(&own, "id");
    let paths: Vec<_> = std::iter::once("src".into())
        .chain((1..=22).map(|i| format!("src/{i:02}")))
        .collect();
    let other = fixture.task(&b, "Other", &paths).await;
    let other_id = string(&other, "id");
    fixture
        .task(&b, "String prefix only", &["src-other/file".into()])
        .await;
    fixture.task(&b, "No declaration", &[]).await;

    let first = fixture.json(&["overlaps", id, "--limit", "1"]);
    assert_eq!(first["authority"], "hint");
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    let item = &first["items"][0];
    assert_eq!(item["task_id"], other_id);
    assert_eq!(item["owner_session_id"], b.id);
    assert_eq!(item["owner_state"], "online");
    assert_eq!(item["confidence"], "declared_current");
    assert!(item["declared_at"].is_string());
    assert_eq!(item["overlaps_truncated"], true);
    assert_eq!(item["overlaps"].as_array().unwrap().len(), 20);
    assert_eq!(item["overlaps"][0]["reason"], "equal");
    assert_eq!(item["overlaps"][1]["reason"], "mine_contains_theirs");
    let cursor = string(&first, "next_cursor");
    let empty = fixture.json(&["overlaps", id, "--limit", "1", "--cursor", cursor]);
    assert!(empty["items"].as_array().unwrap().is_empty());
    assert!(empty["next_cursor"].is_null());

    collab
        .request(
            Method::POST,
            &format!("sessions/{}/end", b.id),
            None,
            Some(&b),
        )
        .await
        .unwrap();
    let ended = fixture.json(&["overlaps", id]);
    assert_eq!(ended["items"][0]["task_version"], other["version"]);
    assert_eq!(ended["items"][0]["owner_session_id"], b.id);
    assert_eq!(ended["items"][0]["owner_state"], "ended");
    let path = format!("tasks/{other_id}");
    let updated = fixture
        .write(
            Method::PATCH,
            &path,
            json!({
                "expected_version":other["version"], "owner_session_id":a.id
            }),
            Some(&a),
        )
        .await;
    let reassigned = fixture.json(&["overlaps", id]);
    assert_eq!(reassigned["items"][0]["task_version"], updated["version"]);
    assert_eq!(reassigned["items"][0]["owner_session_id"], a.id);
    assert_eq!(reassigned["items"][0]["owner_state"], "online");
    assert_eq!(fixture.read(&path).await, updated);
    assert_eq!(fixture.read(&format!("tasks/{id}")).await, own);
}
