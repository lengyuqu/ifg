//! Failure injection in transit to an isolated, real IronForge instance.
use assert_cmd::Command;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Output;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

#[derive(Clone, Copy)]
enum Failure {
    DropCommittedResponse,
    RejectBeforeWrite,
}

struct Fault {
    prefix: String,
    skip: usize,
    failure: Failure,
}

struct Proxy {
    endpoint: String,
    faults: Arc<Mutex<Vec<Fault>>>,
    thread: Option<std::thread::JoinHandle<()>>,
    listener: std::net::SocketAddr,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Proxy {
    fn start(backend: &str) -> Self {
        let backend = backend
            .strip_prefix("http://")
            .expect("use an isolated loopback HTTP server")
            .trim_end_matches('/')
            .to_owned();
        assert!(backend.starts_with("127.0.0.1:"));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let faults = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread = {
            let faults = faults.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    relay(stream.unwrap(), &backend, &faults).unwrap();
                }
            })
        };
        Self {
            endpoint: format!("http://{address}"),
            listener: address,
            faults,
            thread: Some(thread),
            stop,
        }
    }

    fn fail(&self, prefix: &str, skip: usize, failure: Failure) {
        self.faults.lock().unwrap().push(Fault {
            prefix: format!("/api/v1/{prefix}"),
            skip,
            failure,
        });
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = TcpStream::connect(self.listener);
        let joined = self.thread.take().unwrap().join();
        if !std::thread::panicking() {
            joined.unwrap();
            assert!(
                self.faults.lock().unwrap().is_empty(),
                "configured fault was not exercised"
            );
        }
    }
}

fn relay(mut local: TcpStream, backend: &str, faults: &Mutex<Vec<Fault>>) -> io::Result<()> {
    let stream = local.try_clone()?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut input = BufReader::new(stream);
    let mut line = String::new();
    if input.read_line(&mut line)? == 0 {
        return Ok(());
    }
    let mut words = line.split_whitespace();
    let method = words.next().unwrap().to_owned();
    let path = words.next().unwrap().to_owned();
    let mut request = line.as_bytes().to_vec();
    let mut length = 0;
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').expect("valid request header");
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().unwrap();
        }
        assert!(
            !name.eq_ignore_ascii_case("transfer-encoding"),
            "test sends only bounded inputs"
        );
        if !name.eq_ignore_ascii_case("connection") {
            request.extend_from_slice(line.as_bytes());
        }
    }
    request.extend_from_slice(b"Connection: close\r\n\r\n");
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    request.extend_from_slice(&body);
    let fault = {
        let mut faults = faults.lock().unwrap();
        let matched = faults.iter().position(|fault| {
            method == "POST"
                && (path == fault.prefix
                    || path
                        .strip_prefix(&fault.prefix)
                        .is_some_and(|suffix| suffix.starts_with('?')))
        });
        match matched {
            Some(i) if faults[i].skip == 0 => Some(faults.remove(i).failure),
            Some(i) => {
                faults[i].skip -= 1;
                None
            }
            None => None,
        }
    };
    if let Some(Failure::RejectBeforeWrite) = fault {
        return local.write_all(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    }
    let mut upstream = TcpStream::connect(backend)?;
    upstream.set_read_timeout(Some(Duration::from_secs(30)))?;
    upstream.write_all(&request)?;
    let mut response = Vec::new();
    upstream.read_to_end(&mut response)?;
    if let Some(Failure::DropCommittedResponse) = fault {
        assert!(
            response.starts_with(b"HTTP/1.1 20"),
            "the real server did not commit the request"
        );
        return Ok(());
    }
    match local.write_all(&response) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}

struct Trial {
    direct: Client,
    proxy: Proxy,
    config: TempDir,
    owner: String,
    pat: String,
    repo: String,
}

async fn actor(url: &str, user: &str) -> (Client, String, Client) {
    let anonymous = Client::builder(url).build().unwrap();
    let value: Value = anonymous.send(Method::POST, "users/register", Some(&json!({
        "username":user,"email":format!("{user}@example.invalid"),"password":"Isolated-recovery-test-48!"
    }))).await.unwrap();
    let session = Client::builder(url)
        .token(Secret::new(value["token"].as_str().unwrap()))
        .build()
        .unwrap();
    let token: Value = session
        .send(
            Method::POST,
            "users/tokens",
            Some(&json!({"name":"recovery-test","scopes":"repo,user"})),
        )
        .await
        .unwrap();
    let pat = token["token"].as_str().unwrap().to_owned();
    (
        Client::builder(url)
            .token(Secret::new(pat.clone()))
            .build()
            .unwrap(),
        pat,
        session,
    )
}

impl Trial {
    async fn start() -> Self {
        for key in ["IFG_E2E_PAT", "IRONFORGE_PAT", "IRONFORGE_IDEMPOTENCY_KEY"] {
            assert!(
                std::env::var_os(key).is_none(),
                "clear external credentials before testing"
            );
        }
        let url = std::env::var("IFG_E2E_URL").expect("isolated E2E URL");
        let proxy = Proxy::start(&url);
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 1_000_000_000;
        let owner = format!("recovery-{suffix}");
        let (direct, pat, session) = actor(&url, &owner).await;
        let capability = session.capabilities().await.unwrap();
        let expected =
            std::env::var("IFG_E2E_BUILD_COMMIT").expect("required exact server build commit");
        assert_eq!(capability["build_commit"], expected);
        assert_eq!(capability["build_dirty"], false);
        eprintln!("isolated server build_commit={expected} build_dirty=false");
        let trial = Self {
            direct,
            proxy,
            config: TempDir::new().unwrap(),
            pat,
            repo: format!("{owner}/work"),
            owner,
        };
        trial.ok(&["repo", "create", "work", "--private", "--init"]);
        trial
    }

    fn run_for(&self, repo: &str, pat: &str, args: &[&str]) -> Output {
        let mut command = std::env::var_os("CARGO_BIN_EXE_ifg")
            .map(Command::new)
            .unwrap_or_else(|| Command::cargo_bin("ifg").unwrap());
        command
            .env("IRONFORGE_URL", &self.proxy.endpoint)
            .env("IRONFORGE_PAT", pat)
            .env("IRONFORGE_CONFIG_DIR", self.config.path())
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .args(["--no-input", "--json"]);
        // Personal and organization projects have their own namespace.
        if args.first() != Some(&"projects") {
            command.args(["-R", repo]);
        }
        command.args(args).output().unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_for(&self.repo, &self.pat, args)
    }

    fn ok(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn fail(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(!output.status.success(), "{args:?} unexpectedly succeeded");
        String::from_utf8(output.stderr).unwrap()
    }

    async fn get(&self, path: &str) -> Value {
        let target = format!("repos/{}/{path}", self.repo);
        self.direct
            .send(Method::GET, target.trim_end_matches('/'), None)
            .await
            .unwrap()
    }

    async fn write_file_on_branch(&self, branch: &str) {
        let path = format!("repos/{}/contents/recovery.txt", self.repo);
        self.direct
            .raw(
                Method::POST,
                &path,
                Some(&json!({"content":"YQ==","message":"branch fixture","branch":branch})),
            )
            .await
            .unwrap();
    }

    async fn count_events(&self, kind: &str) -> usize {
        self.get(&format!("events?since=0&types={kind}&limit=100"))
            .await["events"]
            .as_array()
            .unwrap()
            .len()
    }

    async fn restart(&self) {
        let name = std::env::var("IFG_E2E_CONTAINER").expect("disposable recovery container");
        assert!(
            name.starts_with("ifg-p1-recovery-e2e-"),
            "refusing to restart an unrelated container"
        );
        assert!(std::process::Command::new("docker")
            .args(["restart", &name])
            .status()
            .unwrap()
            .success());
        for _ in 0..60 {
            if self
                .direct
                .health()
                .await
                .is_ok_and(|value| value["status"] == "ok")
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("recovery container did not become healthy");
    }

    fn file(&self, name: &str, text: &str) -> std::path::PathBuf {
        let path = self.config.path().join(name);
        std::fs::write(&path, text).unwrap();
        path
    }
}

fn recover_id(error: &str) -> &str {
    let (_, hint) = error.split_once("--recover=").expect("recovery hint");
    let id = hint.split_whitespace().next().unwrap();
    assert_eq!(id.len(), 32);
    id
}

fn resume_id(error: &str) -> &str {
    let (_, hint) = error
        .split_once("attachment resume ")
        .expect("attachment retry hint");
    let id = hint.split_whitespace().next().unwrap();
    assert_eq!(id.len(), 32);
    id
}

#[tokio::test]
#[ignore = "requires a disposable server built from the recovery branch"]
async fn lost_issue_response_and_partial_project_and_attachment_steps() {
    let trial = Trial::start().await;
    let a = trial.file("first.txt", "first file");
    let b = trial.file("second.txt", "original second file");
    let body = trial.file("issue.md", "original issue body");
    let first = trial.ok(&["projects", "create", "first project"]);
    let second = trial.ok(&["projects", "create", "second project"]);
    let first_selector = format!("id:{}", first["id"]);
    let second_selector = format!("id:{}", second["id"]);
    trial.proxy.fail(
        &format!("repos/{}/issues", trial.repo),
        0,
        Failure::DropCommittedResponse,
    );
    let loss = trial.fail(&[
        "issue",
        "create",
        "--title",
        "recoverable",
        "--body-file",
        body.to_str().unwrap(),
        "--project",
        &first_selector,
        "--project",
        &second_selector,
        "--attach",
        a.to_str().unwrap(),
        "--attach",
        b.to_str().unwrap(),
    ]);
    let id = recover_id(&loss);
    let flag = format!("--recover={id}");
    let records = std::fs::read_dir(trial.config.path().join("recovery")).unwrap();
    let paths: Vec<_> = records
        .flat_map(|directory| std::fs::read_dir(directory.unwrap().path()).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.file_stem().unwrap() == id)
        .collect();
    assert_eq!(paths.len(), 1);
    let private = std::fs::read_to_string(&paths[0]).unwrap();
    assert!(!private.contains("original issue body"));
    assert!(!private.contains(&trial.pat));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&paths[0]).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert_eq!(trial.count_events("issue.opened").await, 1);
    trial.ok(&["repo", "create", "other", "--private", "--init"]);
    let wrong_repo = format!("{}/other", trial.owner);
    let other = trial.run_for(
        &wrong_repo,
        &trial.pat,
        &["issue", "create", "--title", "same-number"],
    );
    assert!(other.status.success());
    let other = trial.run_for(&wrong_repo, &trial.pat, &["issue", "create", &flag]);
    assert!(!other.status.success());

    trial.proxy.fail(
        &format!("projects/{}/items", second["id"]),
        0,
        Failure::RejectBeforeWrite,
    );
    assert!(trial.fail(&["issue", "create", &flag]).contains(id));
    assert_eq!(
        trial.ok(&["projects", "item", "list", &first_selector])["data"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        trial.ok(&["projects", "item", "list", &second_selector])["data"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    trial.proxy.fail(
        &format!("repos/{}/issues/1/assets", trial.repo),
        1,
        Failure::RejectBeforeWrite,
    );
    assert!(trial.fail(&["issue", "create", &flag]).contains(id));
    assert_eq!(
        trial.get("issues/1/assets").await.as_array().unwrap().len(),
        1
    );
    assert_eq!(
        trial.ok(&["projects", "item", "list", &second_selector])["data"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Both resumed links must be searchable after the service restarts.
    trial.restart().await;
    std::fs::write(&b, "changed bytes").unwrap();
    assert!(trial
        .fail(&["issue", "create", &flag])
        .contains("changed since preflight"));
    assert_eq!(
        trial.get("issues/1/assets").await.as_array().unwrap().len(),
        1
    );
    std::fs::write(&b, "original second file").unwrap();
    let recovered = trial.ok(&["issue", "create", &flag]);
    for project in [&first_selector, &second_selector] {
        let hits = trial.ok(&["search", "issues", "--project", project]);
        assert_eq!(hits["total"], 1);
        assert_eq!(hits["results"][0]["id"], trial.get("issues/1").await["id"]);
    }
    assert_eq!(recovered["attachments"].as_array().unwrap().len(), 2);
    assert_eq!(
        trial.get("issues/1/assets").await.as_array().unwrap().len(),
        2
    );
    assert_eq!(trial.count_events("issue.opened").await, 1);
    assert!(!paths[0].exists());
    trial.ok(&["issue", "edit", "1", "--attach", a.to_str().unwrap()]);
    assert_eq!(
        trial.get("issues/1/assets").await.as_array().unwrap().len(),
        3
    );

    // Simulate retrying while an earlier request with the same operation ID
    // is still in flight. Both callers receive the one committed issue.
    let repo = trial.get("").await;
    let path = format!("repos/{}/issues", trial.repo);
    let header = format!(
        "afc3db29d21446519108ca16ed25d769:{}:{}",
        repo["id"], repo["recovery_actor_id"]
    );
    let request = ifg_client::ApiRequest {
        method: Method::POST,
        path,
        body: Some(json!({"title":"concurrent retry"})),
        headers: vec![(
            "x-ironforge-write-recovery".parse().unwrap(),
            header.parse().unwrap(),
        )],
    };
    let (a, b) = tokio::join!(
        trial.direct.send_api(&request),
        trial.direct.send_api(&request)
    );
    let a: Value = serde_json::from_slice(&a.unwrap().body).unwrap();
    let b: Value = serde_json::from_slice(&b.unwrap().body).unwrap();
    assert_eq!(a["id"], b["id"]);
    assert_eq!(trial.count_events("issue.opened").await, 2);
}

#[tokio::test]
#[ignore = "requires a disposable server built from the recovery branch"]
async fn recover_pr_comments_and_validate_distinct_attachment_parents() {
    let trial = Trial::start().await;
    let attachment = trial.file("review.txt", "a file for each parent");
    let attachment = attachment.to_str().unwrap();
    trial.write_file_on_branch("feature").await;
    trial.proxy.fail(
        &format!("repos/{}/pulls", trial.repo),
        0,
        Failure::DropCommittedResponse,
    );
    let failure = trial.fail(&[
        "pr",
        "create",
        "--head",
        "feature",
        "--base",
        "main",
        "--title",
        "recover PR",
        "--attach",
        attachment,
    ]);
    let id = recover_id(&failure);
    trial.ok(&["pr", "create", &format!("--recover={id}")]);
    assert_eq!(trial.count_events("pull_request.opened").await, 1);
    assert_eq!(
        trial.get("pulls/1/assets").await.as_array().unwrap().len(),
        1
    );
    let edited = trial.ok(&[
        "pr",
        "edit",
        "1",
        "--title",
        "edited PR",
        "--attach",
        attachment,
    ]);
    assert_eq!(edited["title"], "edited PR");
    assert_eq!(edited["attachments"].as_array().unwrap().len(), 1);
    trial.proxy.fail(
        &format!("repos/{}/pulls/1/reviews", trial.repo),
        0,
        Failure::DropCommittedResponse,
    );
    let failure = trial.fail(&[
        "pr",
        "comment",
        "1",
        "--body",
        "general comment",
        "--attach",
        attachment,
    ]);
    let general = resume_id(&failure);
    let recovered = trial.ok(&["pr", "attachment", "resume", general]);
    let general_id = recovered["id"].as_i64().unwrap();
    let assets = trial
        .get(&format!("pulls/1/reviews/{general_id}/assets"))
        .await;
    assert_eq!(assets.as_array().unwrap().len(), 1);
    let review = trial.ok(&[
        "pr",
        "review",
        "1",
        "--body",
        "regular review",
        "--attach",
        attachment,
    ]);
    let review_id = review["id"].as_i64().unwrap();
    assert_ne!(review_id, general_id);
    let download = trial.config.path().join("downloaded-review.txt");
    let attachment_id = review["attachments"][0]["id"].as_i64().unwrap().to_string();
    trial.ok(&[
        "pr",
        "attachment",
        "download",
        &review_id.to_string(),
        &attachment_id,
        "--review-on",
        "1",
        "--output",
        download.to_str().unwrap(),
    ]);
    assert_eq!(
        std::fs::read_to_string(download).unwrap(),
        "a file for each parent"
    );
    let inline = trial.ok(&[
        "pr",
        "comment",
        "1",
        "--path",
        "recovery.txt",
        "--line",
        "1",
        "--body",
        "inline",
        "--attach",
        attachment,
    ]);
    let inline_id = inline["id"].as_i64().unwrap();
    assert_eq!(
        trial
            .ok(&[
                "pr",
                "attachment",
                "list",
                &inline_id.to_string(),
                "--comment"
            ])
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        trial
            .ok(&[
                "pr",
                "attachment",
                "list",
                &review_id.to_string(),
                "--review-on",
                "1"
            ])
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        trial.get("pulls/1/assets").await.as_array().unwrap().len(),
        2
    );
    assert_eq!(
        trial
            .get("pulls/1/reviews")
            .await
            .as_array()
            .unwrap()
            .iter()
            .filter(|review| review["body"] == "general comment")
            .count(),
        1
    );
    trial
        .direct
        .raw(
            Method::DELETE,
            &format!("repos/{}/pulls/1/reviews/{general_id}", trial.repo),
            None,
        )
        .await
        .unwrap();
    let missing = trial
        .direct
        .raw(
            Method::GET,
            &format!("repos/{}/pulls/1/reviews/{general_id}/assets", trial.repo),
            None,
        )
        .await
        .unwrap_err();
    assert!(missing.is_not_found());
    assert_eq!(
        trial
            .get(&format!("pulls/1/reviews/{review_id}/assets"))
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
#[ignore = "requires a disposable server built from the recovery branch"]
async fn reopening_and_lock_reasons_commit_once_and_clear_metadata() {
    let trial = Trial::start().await;
    trial.ok(&["issue", "create", "--title", "close and reopen"]);
    trial.ok(&[
        "issue",
        "close",
        "1",
        "--reason",
        "completed",
        "--comment",
        "closing",
    ]);
    trial.ok(&["issue", "lock", "1", "--reason", "resolved"]);
    let version = trial.get("issues/1").await["updated_at"].clone();
    trial.ok(&["issue", "lock", "1", "--reason", "resolved"]);
    assert_eq!(trial.get("issues/1").await["updated_at"], version);
    assert_eq!(trial.get("issues/1").await["lock_reason"], "resolved");
    let stale = trial.get("issues/1").await;
    trial.ok(&["issue", "edit", "1", "--title", "changed before reopen"]);
    let reopen_path = format!("repos/{}/issues/1/reopen", trial.repo);
    let request = json!({
        "expected_object_id": stale["id"],
        "expected_updated_at": stale["updated_at"],
        "expected_snapshot": stale,
        "comment": "stale request",
    });
    let stale = trial
        .direct
        .raw(Method::POST, &reopen_path, Some(&request))
        .await
        .unwrap_err();
    assert_eq!(stale.status(), Some(409));
    assert_eq!(trial.count_events("issue.reopened").await, 0);

    let foreign = format!("{}-other", trial.owner);
    let (foreign_client, outsider, _) =
        actor(&std::env::var("IFG_E2E_URL").unwrap(), &foreign).await;
    trial
        .direct
        .repos()
        .add_collaborator(&trial.owner, "work", &foreign, "write")
        .await
        .unwrap();
    let authorized = foreign_client
        .issues(&trial.owner, "work")
        .get_raw(1)
        .await
        .unwrap();
    assert_eq!(authorized["state"], "closed");
    let foreign_id = foreign_client.users().me().await.unwrap().id;
    trial
        .direct
        .repos()
        .remove_collaborator(&trial.owner, "work", foreign_id)
        .await
        .unwrap();
    let denied = trial.run_for(
        &trial.repo,
        &outsider,
        &["issue", "reopen", "1", "--comment", "unauthorized"],
    );
    assert!(!denied.status.success());
    assert_eq!(trial.get("issues/1").await["state"], "closed");
    assert_eq!(
        trial.ok(&["issue", "reopen", "1", "--comment", "reopening"])["reopened"],
        true
    );
    assert_eq!(
        trial.ok(&["issue", "reopen", "1", "--comment", "reopening"])["reopened"],
        false
    );
    let issue = trial.get("issues/1").await;
    assert!(issue["closed_at"].is_null());
    assert!(issue["close_reason"].is_null());
    assert_eq!(trial.count_events("issue.reopened").await, 1);
    assert_eq!(trial.count_events("issue.comment").await, 2);
    trial.ok(&["issue", "unlock", "1"]);
    assert!(trial.get("issues/1").await["lock_reason"].is_null());

    trial.ok(&["repo", "create", "moved", "--private", "--init"]);
    let destination = format!("{}/moved", trial.owner);
    trial.ok(&["issue", "create", "--title", "transfer this issue"]);
    trial.ok(&["issue", "close", "2"]);
    let before_move = trial.get("issues/2").await;
    trial.ok(&["issue", "transfer", "2", &destination, "--yes"]);
    let request = json!({
        "expected_object_id": before_move["id"],
        "expected_updated_at": before_move["updated_at"],
        "expected_snapshot": before_move,
        "comment": "wrong coordinate",
    });
    let result = trial
        .direct
        .raw(
            Method::POST,
            &format!("repos/{}/issues/2/reopen", trial.repo),
            Some(&request),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(
        trial
            .direct
            .issues(&trial.owner, "moved")
            .get_raw(1)
            .await
            .unwrap()["state"],
        "closed"
    );
    assert_eq!(trial.count_events("issue.reopened").await, 1);

    trial.write_file_on_branch("feature").await;
    trial.ok(&[
        "pr", "create", "--head", "feature", "--base", "main", "--title", "close PR",
    ]);
    trial.ok(&["pr", "lock", "1", "--reason", "off-topic"]);
    trial.ok(&["pr", "lock", "1", "--reason", "off-topic"]);
    assert_eq!(trial.get("pulls/1").await["lock_reason"], "off-topic");
    trial.ok(&["pr", "unlock", "1"]);
    assert!(trial.get("pulls/1").await["lock_reason"].is_null());
    trial.ok(&["pr", "close", "1", "--delete-branch", "--yes"]);
    assert!(trial
        .fail(&["pr", "reopen", "1", "--comment", "reopen PR"])
        .contains("branch is unavailable"));
    assert_eq!(trial.get("pulls/1").await["state"], "closed");
    trial.write_file_on_branch("feature").await;
    assert_eq!(
        trial.ok(&["pr", "reopen", "1", "--comment", "reopen PR"])["reopened"],
        true
    );
    assert_eq!(
        trial.ok(&["pr", "reopen", "1", "--comment", "reopen PR"])["reopened"],
        false
    );
    assert!(trial.get("pulls/1").await["closed_at"].is_null());
    assert_eq!(trial.count_events("pull_request.reopened").await, 1);
    assert_eq!(
        trial
            .get("pulls/1/reviews")
            .await
            .as_array()
            .unwrap()
            .iter()
            .filter(|review| review["body"] == "reopen PR")
            .count(),
        1
    );
}

#[tokio::test]
#[ignore = "requires an isolated IronForge with issue and pull request templates"]
async fn creation_templates_seed_real_bodies_and_survive_lost_responses() {
    let trial = Trial::start().await;
    for (path, content) in [
        (
            ".github/ISSUE_TEMPLATE/bug.md",
            "---\nname: Bug Report\nabout: Report bugs\n---\n### Steps\n",
        ),
        (
            ".github/PULL_REQUEST_TEMPLATE.md",
            "### Review steps\n- [ ] tested\n",
        ),
    ] {
        trial
            .direct
            .raw(
                Method::POST,
                &format!("repos/{}/contents/{path}", trial.repo),
                Some(&json!({"content":content,"message":"add template"})),
            )
            .await
            .unwrap();
    }
    trial.write_file_on_branch("feature").await;
    // Do not add --json here: it conflicts with --template even on older versions.
    for args in [
        vec!["issue", "create", "-t", "wrong", "--template", "Bug Report"],
        vec![
            "pr",
            "create",
            "-t",
            "wrong",
            "--head",
            "feature",
            "--base",
            "main",
            "--template",
            "PULL_REQUEST_TEMPLATE.md",
        ],
    ] {
        let result = Command::new(std::env::var_os("CARGO_BIN_EXE_ifg").unwrap())
            .env("IRONFORGE_URL", &trial.proxy.endpoint)
            .env("IRONFORGE_PAT", &trial.pat)
            .env("IRONFORGE_CONFIG_DIR", trial.config.path())
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .args(["--no-input", "-R", &trial.repo])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
    }
    let issue = trial.ok(&["issue", "create", "-t", "typed", "-T", "Bug Report"]);
    assert_eq!(issue["number"], 1);
    assert_eq!(trial.get("issues/1").await["body"], "### Steps\n");
    trial.proxy.fail(
        &format!("repos/{}/pulls", trial.repo),
        0,
        Failure::DropCommittedResponse,
    );
    let failure = trial.fail(&[
        "pr",
        "create",
        "--head",
        "feature",
        "--base",
        "main",
        "-t",
        "PR",
        "--repo-template",
    ]);
    trial.ok(&[
        "pr",
        "create",
        &format!("--recover={}", recover_id(&failure)),
    ]);
    assert_eq!(
        trial.get("pulls/1").await["body"],
        "### Review steps\n- [ ] tested\n"
    );
    assert_eq!(trial.count_events("pull_request.opened").await, 1);
}
