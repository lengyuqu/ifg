//! Disposable server, repository and worktree CLI for Runner integration tests.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

pub(crate) struct Fixture {
    pub(crate) root: TempDir,
    ifg: PathBuf,
    pub(crate) url: String,
    pub(crate) repo: String,
    token: Secret,
    pub(crate) client: Client,
}

impl Fixture {
    pub(crate) async fn new() -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("isolated loopback instance");
        let port = url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|port| port.parse::<u16>().ok())
            .expect("explicit loopback port");
        assert_ne!(port, 0);
        assert!(std::env::var_os("IFG_E2E_PAT").is_none());
        let ifg = PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("built ifg binary"));
        assert!(ifg.is_absolute() && ifg.is_file());
        let (username, session) = register(&url, "automation").await;
        let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("clean server commit");
        assert_eq!(expected.len(), 40);
        let capabilities = session.capabilities().await.unwrap();
        assert_eq!(capabilities["build_commit"], expected);
        assert_eq!(capabilities["build_dirty"], false);
        eprintln!("build_commit={expected} build_dirty=false");
        let token = issue_pat(&session).await;
        let client = Client::builder(&url).token(token.clone()).build().unwrap();
        let fixture = Self {
            root: TempDir::new().unwrap(),
            ifg,
            url,
            repo: format!("{username}/automation"),
            token,
            client,
        };
        fixture.run(
            &[
                "repo",
                "create",
                "automation",
                "--private",
                "--init",
                "--default-branch",
                "main",
            ],
            None,
            0,
        );
        fixture.git(
            false,
            &[
                "clone",
                "-q",
                &format!("{}/git/{}.git", fixture.url, fixture.repo),
                "repo",
            ],
        );
        fixture
    }

    pub(crate) fn isolated(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(self.root.path())
            .env_clear()
            .env("HOME", self.root.path())
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
        command
    }

    pub(crate) fn run(&self, args: &[&str], stdin: Option<&str>, expected: i32) -> Output {
        self.run_as(&self.token, args, stdin, expected)
    }

    pub(crate) fn run_as(
        &self,
        token: &Secret,
        args: &[&str],
        stdin: Option<&str>,
        expected: i32,
    ) -> Output {
        let mut child = self
            .isolated(&self.ifg)
            .env("IRONFORGE_CONFIG_DIR", self.root.path().join("config"))
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", token.expose())
            .args(["--no-input", "-R", &self.repo])
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("execute the worktree ifg");
        if let Some(stdin) = stdin {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(stdin.as_bytes())
                .unwrap();
        }
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).replace(token.expose(), "***");
        assert_eq!(
            output.status.code(),
            Some(expected),
            "ifg {args:?}: {stderr}"
        );
        output
    }

    pub(crate) fn json(&self, args: &[&str], stdin: Option<&str>, expected: i32) -> Value {
        let output = self.run(&[&["--json"][..], args].concat(), stdin, expected);
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn git(&self, in_repo: bool, args: &[&str]) -> String {
        let mut command = self.isolated("git");
        if in_repo {
            command.current_dir(self.root.path().join("repo"));
        }
        let output = command
            .args(args)
            .envs([
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_AUTHOR_NAME", "ifg-e2e"),
                ("GIT_AUTHOR_EMAIL", "ifg-e2e@ifg.invalid"),
                ("GIT_COMMITTER_NAME", "ifg-e2e"),
                ("GIT_COMMITTER_EMAIL", "ifg-e2e@ifg.invalid"),
            ])
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", self.url),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.token.expose()),
            )
            .output()
            .expect("git");
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    pub(crate) fn push(&self, file: &str, content: &str) -> String {
        let path = self.root.path().join("repo").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
        self.git(true, &["add", file]);
        self.git(true, &["commit", "-m", "Test automation"]);
        self.git(true, &["push", "-q", "origin", "main"]);
        self.git(true, &["rev-parse", "HEAD"])
    }

    pub(crate) async fn find_run(&self, commit: &str) -> String {
        for _ in 0..80 {
            let runs = self.json(&["ci", "runs", "--commit", commit], None, 0);
            if let Some(id) = runs[0]["id"].as_i64() {
                return id.to_string();
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("pushed commit did not schedule a run");
    }

    pub(crate) async fn cleanup(&self) {
        self.client
            .raw(Method::DELETE, &format!("repos/{}", self.repo), None)
            .await
            .unwrap();
    }
}

pub(crate) async fn register(url: &str, tag: &str) -> (String, Client) {
    let anonymous = Client::builder(url).build().unwrap();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let username = format!("{tag}-{nonce:x}");
    let registration: Value = anonymous
        .send(
            Method::POST,
            "users/register",
            Some(&json!({
                "username": username,
                "email": format!("{username}@ifg.invalid"),
                "password": format!("Zq7!Disposable-{:x}", nonce.rotate_left(41)),
            })),
        )
        .await
        .expect("register temporary user");
    let session = Client::builder(url)
        .token(Secret::new(
            registration["token"].as_str().unwrap().to_owned(),
        ))
        .build()
        .unwrap();
    (username, session)
}

pub(crate) async fn issue_pat(session: &Client) -> Secret {
    let issued: Value = session
        .send(
            Method::POST,
            "users/tokens",
            Some(&json!({"name": "automation", "scopes": "repo,user"})),
        )
        .await
        .expect("create temporary PAT");
    Secret::new(issued["token"].as_str().unwrap())
}
