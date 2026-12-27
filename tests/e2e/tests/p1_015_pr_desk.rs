//! PR desk acceptance against a disposable IronForge and the worktree CLI.

use assert_cmd::{assert::OutputAssertExt, Command};
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

async fn api(client: &Client, method: Method, path: &str, body: Option<Value>) -> Value {
    client
        .send(method, path, body.as_ref())
        .await
        .unwrap_or_else(|error| panic!("{path}: {error}"))
}

struct User {
    name: String,
    url: String,
    binary: PathBuf,
    pat: String,
    client: Client,
    config: TempDir,
}

impl User {
    async fn new(label: &str) -> Self {
        assert!(std::env::var_os("IFG_E2E_PAT").is_none());
        let url = std::env::var("IFG_E2E_URL").expect("isolated IFG_E2E_URL is required");
        url.strip_prefix("http://127.0.0.1:")
            .expect("E2E requires its own fixed loopback port")
            .parse::<u16>()
            .expect("valid port");
        let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("exact server build required");
        let binary = PathBuf::from(
            std::env::var_os("CARGO_BIN_EXE_ifg").expect("set the worktree CLI path"),
        );
        assert!(binary.is_absolute() && binary.is_file());
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 100_000_000_000;
        let name = format!("desk-{label}-{nonce}");
        let client = |token: Option<&str>| {
            let mut builder = Client::builder(&url).timeout(Duration::from_secs(15));
            if let Some(token) = token {
                builder = builder.token(Secret::new(token.to_owned()));
            }
            builder.build().unwrap()
        };
        let registration = api(
            &client(None),
            Method::POST,
            "users/register",
            Some(json!({
                "username": name, "email": format!("{name}@ifg.invalid"),
                "password":format!("Desk-{nonce}-L4!")
            })),
        )
        .await;
        let session = client(registration["token"].as_str());
        let capabilities = api(&session, Method::GET, "collaboration/capabilities", None).await;
        assert_eq!(capabilities["build_commit"], expected);
        assert_eq!(capabilities["build_dirty"], false);
        eprintln!("IronForge build_commit={expected} build_dirty=false");
        let token = api(
            &session,
            Method::POST,
            "users/tokens",
            Some(json!({"name":"pr-desk-e2e","scopes":"repo,user"})),
        )
        .await;
        let pat = token["token"].as_str().unwrap().to_owned();
        Self {
            name,
            binary,
            client: client(Some(&pat)),
            pat,
            url,
            config: TempDir::new().unwrap(),
        }
    }

    fn ifg(&self, dir: &Path, repo: &str, args: &[&str]) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .current_dir(dir)
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &self.pat)
            .env("IRONFORGE_CONFIG_DIR", self.config.path())
            .env_remove("IFG_NO_INPUT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.config.path().join("gitconfig"))
            .timeout(Duration::from_secs(45))
            .args(["-R", repo])
            .args(args);
        command
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .envs([
                ("GIT_AUTHOR_NAME", "Desk Fixture"),
                ("GIT_AUTHOR_EMAIL", "desk@ifg.invalid"),
                ("GIT_COMMITTER_NAME", "Desk Fixture"),
                ("GIT_COMMITTER_EMAIL", "desk@ifg.invalid"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_CONFIG_COUNT", "1"),
            ])
            .env("GIT_CONFIG_GLOBAL", self.config.path().join("gitconfig"))
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", self.url),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.pat),
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn commit(&self, dir: &Path, file: &str, contents: &str) {
        std::fs::write(dir.join(file), contents).unwrap();
        self.git(dir, &["add", "--", file]);
        self.git(dir, &["commit", "-m", contents.trim()]);
    }
}

fn report(output: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&output.get_output().stdout).unwrap()
}

struct Desk {
    owner: User,
    repo: String,
    work: TempDir,
}

impl Desk {
    async fn new() -> Self {
        let owner = User::new("owner").await;
        api(
            &owner.client,
            Method::POST,
            "repos",
            Some(json!({
                "name":"desk","is_private":false,"auto_init":true
            })),
        )
        .await;
        let repo = format!("{}/desk", owner.name);
        let work = TempDir::new().unwrap();
        owner.git(
            work.path(),
            &["clone", "-q", &format!("{}/git/{repo}.git", owner.url), "."],
        );
        owner.commit(work.path(), "shared.txt", "base\n");
        owner.git(work.path(), &["push", "origin", "main"]);
        Self { owner, repo, work }
    }

    fn run(&self, args: &[&str]) -> Value {
        report(
            &self
                .owner
                .ifg(self.work.path(), &self.repo, args)
                .args(["--json", "--no-input"])
                .output()
                .unwrap()
                .assert()
                .success(),
        )
    }

    async fn api(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        api(
            &self.owner.client,
            method,
            &format!("repos/{}/{path}", self.repo),
            body,
        )
        .await
    }

    fn open(&self, branch: &str, file: &str, draft: bool) -> Value {
        let dir = self.work.path();
        self.owner.git(dir, &["switch", "-c", branch, "main"]);
        self.owner.commit(dir, file, &format!("{branch}\n"));
        self.owner.git(dir, &["push", "origin", branch]);
        let mut args = vec![
            "pr", "create", "--base", "main", "--head", branch, "-t", branch,
        ];
        if draft {
            args.push("--draft");
        }
        self.run(&args)
    }
}

#[tokio::test]
#[ignore = "requires the isolated IronForge image"]
async fn conflict_status_and_ready_follow_the_target_repository() {
    let desk = Desk::new().await;
    desk.run(&[
        "repo",
        "edit",
        "--default-merge-method",
        "squash",
        "--allow-merge=false",
    ]);
    let conflicting = desk.open("conflicting", "shared.txt", true);
    let clean = desk.open("clean", "other.txt", true);
    let dir = desk.work.path();
    desk.owner.git(dir, &["switch", "main"]);
    desk.owner.commit(dir, "shared.txt", "main change\n");
    desk.owner.git(dir, &["push", "origin", "main"]);
    desk.owner.git(dir, &["switch", "clean"]);

    assert_eq!(desk.run(&["pr", "ready"])["is_draft"], false);
    let clean_number = clean["number"].as_i64().unwrap();
    let link = format!("{}/{}/pulls/{clean_number}", desk.owner.url, desk.repo);
    assert_eq!(
        desk.run(&["pr", "ready", &link, "--undo"])["is_draft"],
        true
    );
    assert_eq!(
        desk.api(Method::GET, &format!("pulls/{clean_number}"), None)
            .await["is_draft"],
        true
    );

    desk.api(
        Method::POST,
        "branches/protection",
        Some(json!({
            "branch_name":"main","require_status_check":true,"required_status_checks":["build"]
        })),
    )
    .await;
    let default = desk.run(&["pr", "status"]);
    assert_eq!(default["current"][0]["number"], clean_number);
    assert!(default["current"][0].get("conflict_status").is_none());
    let status = desk.run(&["pr", "status", "--conflict-status"]);
    assert_eq!(status["conflict_status_complete"], true);
    assert_eq!(status["current"][0]["conflict_status"]["state"], "clean");
    assert_eq!(
        status["current"][0]["conflict_status"]["checks"],
        "not_passed"
    );
    assert_eq!(
        status["current"][0]["conflict_status"]["strategy"],
        "squash"
    );
    let items = status["authored"].as_array().unwrap();
    let row = items
        .iter()
        .find(|row| row["number"] == conflicting["number"])
        .unwrap();
    assert_eq!(row["conflict_status"]["state"], "conflicts");
    let all = desk.run(&["pr", "status", "--all", "--conflict-status"]);
    assert_eq!(
        all["sections"]["authored_pulls"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let org = desk.run(&[
        "pr",
        "status",
        "--org",
        &desk.owner.name,
        "--conflict-status",
    ]);
    assert_eq!(
        org["sections"]["authored_pulls"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    desk.run(&["repo", "edit", "--default-merge-method", "rebase"]);
    let partial = desk
        .owner
        .ifg(
            dir,
            &desk.repo,
            &["pr", "status", "--conflict-status", "--json"],
        )
        .output()
        .unwrap()
        .assert()
        .code(1);
    let status = report(&partial);
    assert_eq!(status["conflict_status_complete"], false);
    assert_eq!(
        status["current"][0]["conflict_status"]["state"],
        "undetermined"
    );
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires the isolated IronForge image"]
async fn editors_and_comment_reviews_save_markdown_and_attachments() {
    let desk = Desk::new().await;
    desk.open("comments", "other.txt", false);
    desk.run(&["issue", "create", "-t", "Comment test"]);
    let editor = desk.work.path().join("test-editor.sh");
    let attachment = desk.work.path().join("note.txt");
    let body = "# Review note\n\nText from the editor.\n";
    std::fs::write(&editor, "printf 'Editor started\\n'\ncat \"$1\" > \"$2\"\n").unwrap();
    std::fs::write(&attachment, body).unwrap();
    let command = format!("sh '{}' '{}'", editor.display(), attachment.display());
    for kind in ["issue", "pr"] {
        let args = [
            kind,
            "comment",
            "1",
            "--editor",
            "--attach",
            attachment.to_str().unwrap(),
            "--json",
        ];
        desk.owner
            .ifg(desk.work.path(), &desk.repo, &args)
            .arg("--no-input")
            .env("VISUAL", &command)
            .output()
            .unwrap()
            .assert()
            .code(2);
        desk.owner
            .ifg(desk.work.path(), &desk.repo, &args)
            .env("VISUAL", "true")
            .output()
            .unwrap()
            .assert()
            .code(2);
        let result = desk
            .owner
            .ifg(desk.work.path(), &desk.repo, &args)
            .env("VISUAL", &command)
            .output()
            .unwrap()
            .assert()
            .success();
        assert_eq!(report(&result)["attachments"].as_array().unwrap().len(), 1);
    }
    let issue = desk.api(Method::GET, "issues/1/comments", None).await;
    let comments = issue
        .as_array()
        .unwrap_or_else(|| issue["data"].as_array().unwrap());
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0]["body"], body);
    let reviews = desk.api(Method::GET, "pulls/1/reviews", None).await;
    assert_eq!(reviews.as_array().unwrap().len(), 1);
    assert_eq!(reviews[0]["body"], body);
    let result = desk
        .owner
        .ifg(
            desk.work.path(),
            &desk.repo,
            &[
                "pr",
                "review",
                "1",
                "-c",
                "--body-file",
                "-",
                "--attach",
                attachment.to_str().unwrap(),
                "--no-input",
                "--json",
            ],
        )
        .write_stdin("Comment review\n")
        .output()
        .unwrap()
        .assert()
        .success();
    assert_eq!(report(&result)["attachments"].as_array().unwrap().len(), 1);
    let reviews = desk.api(Method::GET, "pulls/1/reviews", None).await;
    assert_eq!(reviews.as_array().unwrap().len(), 2);
    assert_eq!(reviews[1]["action"], "comment");
    assert_eq!(reviews[1]["body"], "Comment review\n");
}

#[tokio::test]
#[ignore = "requires the isolated IronForge image"]
async fn draft_revert_does_not_move_the_base_branch() {
    let desk = Desk::new().await;
    desk.open("feature", "feature.txt", false);
    let merge = desk.run(&["pr", "merge", "1", "--squash"]);
    let base = merge["merge_commit_sha"].as_str().unwrap();
    let preview = desk.run(&["pr", "revert", "1", "--draft", "--dry-run"]);
    assert_eq!(preview["would"][2]["draft"], true);
    let reverted = desk.run(&["pr", "revert", "1", "--draft"]);
    assert_eq!(reverted["ok"], true);
    assert_eq!(reverted["pull_request"]["is_draft"], true);
    assert_eq!(reverted["base_sha"], base);
    let pr = desk.api(Method::GET, "pulls/2", None).await;
    assert_eq!(pr["is_draft"], true);
    let main = desk.owner.git(
        desk.work.path(),
        &["ls-remote", "origin", "refs/heads/main"],
    );
    assert_eq!(main.split_whitespace().next(), Some(base));
}

#[tokio::test]
#[ignore = "requires the isolated IronForge image"]
async fn dismissal_records_reason_and_respects_pr_identity_and_permissions() {
    let desk = Desk::new().await;
    let reviewer = User::new("reviewer").await;
    desk.open("feature", "feature.txt", false);
    desk.open("other", "other.txt", false);
    desk.api(
        Method::POST,
        "branches/protection",
        Some(json!({"branch_name":"main","require_approval":true,"required_approvals":1})),
    )
    .await;
    desk.run(&["pr", "reviewers", "add", "1", &reviewer.name]);
    let output = reviewer
        .ifg(
            desk.work.path(),
            &desk.repo,
            &["pr", "review", "1", "--approve", "--no-input", "--json"],
        )
        .output()
        .unwrap()
        .assert()
        .success();
    let review = report(&output);
    let approvals = |readiness: &Value| {
        readiness["gates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|gate| gate["gate"] == "reviews")
            .unwrap()["observed"]["current"]
            .as_i64()
            .unwrap()
    };
    assert_eq!(approvals(&desk.run(&["pr", "readiness", "1"])), 1);
    let id = review["id"].as_i64().unwrap().to_string();
    let args = [
        "pr",
        "dismiss-review",
        "1",
        &id,
        "--reason",
        "Superseded by updated review",
        "--no-input",
    ];
    desk.owner
        .ifg(desk.work.path(), &desk.repo, &args)
        .output()
        .unwrap()
        .assert()
        .code(2);
    reviewer
        .ifg(desk.work.path(), &desk.repo, &args)
        .arg("--yes")
        .output()
        .unwrap()
        .assert()
        .code(4);
    desk.owner
        .ifg(
            desk.work.path(),
            &desk.repo,
            &[
                "pr",
                "dismiss-review",
                "2",
                &id,
                "--reason",
                "Wrong PR",
                "--no-input",
                "--yes",
            ],
        )
        .output()
        .unwrap()
        .assert()
        .code(8);
    desk.owner
        .ifg(
            desk.work.path(),
            &desk.repo,
            &[
                "pr",
                "dismiss-review",
                "1",
                &id,
                "--reason",
                " ",
                "--no-input",
                "--yes",
            ],
        )
        .output()
        .unwrap()
        .assert()
        .code(2);
    let result = desk
        .owner
        .ifg(desk.work.path(), &desk.repo, &args)
        .args(["--yes", "--json", "--idempotency-key", "dismiss-review-e2e"])
        .output()
        .unwrap();
    let current = approvals(&desk.run(&["pr", "readiness", "1"]));
    let result = if current == 0 {
        result.assert().success()
    } else {
        assert_eq!(current, 1);
        assert!(String::from_utf8_lossy(&result.stderr).contains("still counts the approval"));
        result.assert().code(1)
    };
    let dismissal = report(&result);
    assert_eq!(dismissal["action"], "dismiss");
    let replay = desk
        .owner
        .ifg(desk.work.path(), &desk.repo, &args)
        .args(["--yes", "--json", "--idempotency-key", "dismiss-review-e2e"])
        .output()
        .unwrap()
        .assert()
        .code(i32::from(current != 0));
    assert_eq!(report(&replay), dismissal);
    let timeline = desk.api(Method::GET, "pulls/1/timeline", None).await;
    let events: Vec<_> = timeline
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| {
            event["kind"] == "review_dismiss"
                && event["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("event:"))
        })
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["metadata"]["review_id"], review["id"]);
    assert_eq!(events[0]["body"], "Superseded by updated review");
    let reviews = desk.api(Method::GET, "pulls/1/reviews", None).await;
    let reviews = reviews.as_array().unwrap();
    assert!(reviews.iter().any(|item| item["id"] == review["id"]));
    assert_eq!(
        reviews
            .iter()
            .filter(|item| item["action"] == "dismiss")
            .count(),
        1
    );
}
