//! Runs actual pipelines against a disposable IronForge build. Run the same
//! test with embedded execution and with an isolated ironforge-runner polling
//! an external-runner instance.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Account {
    instance: String,
    client: Client,
    session: Client,
    pat: Secret,
    home: TempDir,
}

async fn register(instance: &str, name: &str) -> Account {
    let anonymous = Client::builder(instance).build().expect("HTTP client");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let registration: Value = anonymous
        .send(
            Method::POST,
            "users/register",
            Some(&json!({
                "username": name,
                "email": format!("{name}@ifg.invalid"),
                "password": format!("Zq7!Disposable-{nonce:x}"),
            })),
        )
        .await
        .expect("register isolated test account");
    let authed = Client::builder(instance)
        .token(Secret::new(
            registration["token"]
                .as_str()
                .expect("session token")
                .to_owned(),
        ))
        .build()
        .expect("session client");
    let token: Value = authed
        .send(
            Method::POST,
            "users/tokens",
            Some(&json!({
                "name": "ci-scopes", "scopes": "repo,user",
            })),
        )
        .await
        .expect("create isolated PAT");
    let pat = Secret::new(token["token"].as_str().expect("PAT").to_owned());
    let client = Client::builder(instance)
        .token(pat.clone())
        .build()
        .expect("PAT client");
    Account {
        instance: instance.to_owned(),
        client,
        session: authed,
        pat,
        home: TempDir::new().expect("isolated config and checkout"),
    }
}

impl Account {
    fn cli(&self, args: &[&str], input: Option<&str>) -> Output {
        let bin = PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("absolute ifg path"));
        assert!(bin.is_absolute());
        let mut child = Command::new(bin)
            .current_dir(self.home.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path())
            .env("IRONFORGE_URL", &self.instance)
            .env("IRONFORGE_PAT", self.pat.expose())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .arg("--no-input")
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start ifg");
        if let Some(value) = input {
            child
                .stdin
                .take()
                .expect("stdin")
                .write_all(value.as_bytes())
                .expect("send stdin");
        }
        child.wait_with_output().expect("finish ifg")
    }

    fn cli_json(&self, args: &[&str], input: Option<&str>) -> Value {
        let result = self.cli(args, input);
        // These arguments contain names and ordinary variables only. Do not
        // include process output in failures involving Secret operations.
        assert!(
            result.status.success(),
            "ifg {args:?} returned {}",
            result.status
        );
        if let Some(value) = input {
            assert!(!String::from_utf8_lossy(&result.stdout).contains(value));
            assert!(!String::from_utf8_lossy(&result.stderr).contains(value));
        }
        serde_json::from_slice(&result.stdout).expect("JSON output")
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("HOME", self.home.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "ifg-e2e")
            .env("GIT_AUTHOR_EMAIL", "ifg-e2e@ifg.invalid")
            .env("GIT_COMMITTER_NAME", "ifg-e2e")
            .env("GIT_COMMITTER_EMAIL", "ifg-e2e@ifg.invalid")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", self.instance),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.pat.expose()),
            )
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8(output.stdout)
            .expect("git output")
            .trim()
            .to_owned()
    }

    fn create_repo(&self, org: &str, name: &str, private: bool) -> (String, i64, PathBuf) {
        let mut args = vec![
            "repo",
            "create",
            name,
            "--org",
            org,
            "--init",
            "--default-branch",
            "main",
            "--json",
        ];
        if private {
            args.push("--private");
        }
        let repo = format!("{org}/{name}");
        self.cli_json(&args, None);
        let id = self.cli_json(&["-R", &repo, "repo", "view", "--json"], None)["id"]
            .as_i64()
            .expect("repository ID");
        self.git(
            self.home.path(),
            &[
                "clone",
                "-q",
                &format!("{}/git/{repo}.git", self.instance),
                name,
            ],
        );
        (repo, id, self.home.path().join(name))
    }
}

async fn find_run(account: &Account, repo: &str, commit: &str) -> i64 {
    for _ in 0..120 {
        let runs = account.cli_json(
            &["-R", repo, "ci", "runs", "--commit", commit, "--json"],
            None,
        );
        if let Some(id) = runs[0]["id"].as_i64() {
            return id;
        }
        tokio::time::sleep(Duration::from_millis(350)).await;
    }
    panic!("no pipeline for pushed commit");
}

async fn wait_job(account: &Account, repo: &str, run: i64, status: &str) -> Value {
    let mut observed = String::new();
    for _ in 0..120 {
        let run_id = run.to_string();
        let result = account.cli_json(&["-R", repo, "ci", "view", &run_id, "--json"], None);
        if let Some(job) = result["stages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|stage| stage["jobs"].as_array())
            .flatten()
            .find(|job| job["name"] == "verify")
        {
            observed = job["status"].as_str().unwrap_or_default().to_owned();
            if observed == status || (status == "failed" && observed == "failure") {
                return job.clone();
            }
            assert!(
                !matches!(
                    observed.as_str(),
                    "failed" | "failure" | "error" | "canceled"
                ),
                "pipeline {run} job reached {observed} while waiting for {status}"
            );
        }
        tokio::time::sleep(Duration::from_millis(350)).await;
    }
    panic!("pipeline {run} did not reach {status} (last status: {observed})");
}

async fn schedule(
    account: &Account,
    repo: &str,
    work: &Path,
    environment: bool,
    check: &str,
) -> i64 {
    let environment = if environment {
        "  environment: production\n"
    } else {
        ""
    };
    let workflow = format!(
        "stages: [verify]\nverify:\n  stage: verify\n{environment}  script:\n    - |\n      set -eu\n      {check}\n      echo verified-ci-scopes\n"
    );
    std::fs::write(work.join(".ironforge-ci.yml"), workflow).expect("write test workflow");
    account.git(work, &["add", ".ironforge-ci.yml"]);
    account.git(
        work,
        &["commit", "-qm", "Check CI configuration", "--allow-empty"],
    );
    let commit = account.git(work, &["rev-parse", "HEAD"]);
    account.git(work, &["push", "-q", "origin", "main"]);
    find_run(account, repo, &commit).await
}

fn manipulate_test_container(container: &str, prefix: &str, action: &str) {
    assert!(container.starts_with(prefix));
    let inspect = Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{index .Config.Labels \"ifg-p2-scopes\"}}",
            container,
        ])
        .output()
        .expect("check disposable container ownership");
    assert!(inspect.status.success() && inspect.stdout == b"disposable\n");
    assert!(Command::new("docker")
        .args([action, container])
        .output()
        .expect("operate on disposable container")
        .status
        .success());
}

async fn restart_server(account: &Account) {
    let Ok(container) = std::env::var("IFG_E2E_SCOPES_CONTAINER") else {
        return;
    };
    manipulate_test_container(&container, "ifg-p2-b-server-", "restart");
    for _ in 0..60 {
        if account.client.health().await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(350)).await;
    }
    panic!("disposable IronForge did not restart");
}

fn check_log(job: &Value, secrets: &[&str], should_mask: bool) {
    let log = job["log"].as_str().expect("completed job log");
    assert!(
        log.contains("verified-ci-scopes"),
        "missing task success marker"
    );
    if should_mask {
        assert!(log.contains("masked=***"), "missing masking marker");
    }
    for secret in secrets {
        assert!(!log.contains(secret), "unmasked test Secret in log");
    }
}

#[tokio::test]
#[ignore = "requires a disposable IronForge instance and an isolated Runner"]
async fn p2_ci_scopes_live_inheritance_and_gate() {
    assert!(std::env::var_os("IFG_E2E_PAT").is_none());
    let instance = std::env::var("IFG_E2E_URL").expect("explicit loopback IFG_E2E_URL");
    let authority = instance
        .strip_prefix("http://127.0.0.1:")
        .expect("isolated loopback instance");
    assert!(
        authority.parse::<u16>().is_ok(),
        "use a dedicated, explicit loopback port"
    );
    let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("full server build commit");
    assert!(expected.len() == 40 && expected.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let owner = register(&instance, &format!("scope-a-{stamp:x}")).await;
    let outsider = register(&instance, &format!("scope-b-{stamp:x}")).await;
    let capabilities = owner
        .session
        .capabilities()
        .await
        .expect("authenticated capabilities");
    assert_eq!(capabilities["build_commit"], expected);
    assert_eq!(capabilities["build_dirty"], false);
    assert_eq!(capabilities["supports_ci_scopes"], true);
    let org = format!("scopes-{stamp}");
    owner
        .client
        .raw(
            Method::POST,
            "orgs",
            Some(&json!({"name": org, "display_name": org})),
        )
        .await
        .expect("create isolated organization");
    let (private, private_id, private_work) = owner.create_repo(&org, "private", true);
    let (public, _, public_work) = owner.create_repo(&org, "public", false);
    let id = private_id.to_string();
    let imported = owner.cli_json(
        &[
            "variable",
            "set",
            "--env-file",
            "-",
            "--org",
            &org,
            "--visibility",
            "selected",
            "--repository-id",
            &id,
            "--json",
        ],
        Some("P1_BATCH=org\nP1_OTHER=1\n"),
    );
    assert_eq!(imported["requested"], 2);
    assert_eq!(imported["complete"], true);
    let org_secret = format!("{stamp}-from-org");
    let repo_secret = format!("{stamp}-from-repo");
    let env_secret = format!("{stamp}-from-env");
    let secrets = [
        org_secret.as_str(),
        repo_secret.as_str(),
        env_secret.as_str(),
    ];

    for (name, visibility) in [("FROM_ALL", "all"), ("FROM_PRIVATE", "private")] {
        owner.cli_json(
            &[
                "variable",
                "set",
                name,
                "yes",
                "--org",
                &org,
                "--visibility",
                visibility,
                "--json",
            ],
            None,
        );
    }
    owner.cli_json(
        &[
            "secret",
            "set",
            "CHOICE",
            "--org",
            &org,
            "--visibility",
            "selected",
            "--repository-id",
            &id,
            "--stdin",
            "--json",
        ],
        Some(&org_secret),
    );
    owner.cli_json(
        &[
            "-R", &private, "secret", "set", "CHOICE", "--stdin", "--json",
        ],
        Some(&repo_secret),
    );
    owner.cli_json(
        &[
            "-R",
            &private,
            "ci",
            "environment",
            "create",
            "production",
            "--protected",
            "--json",
        ],
        None,
    );
    let imported = owner.cli_json(
        &[
            "-R",
            &private,
            "variable",
            "set",
            "--env-file",
            "-",
            "--environment",
            "production",
            "--json",
        ],
        Some("P1_BATCH=env\n"),
    );
    assert_eq!(imported["complete"], true);
    owner.cli_json(
        &[
            "-R",
            &private,
            "secret",
            "set",
            "CHOICE",
            "--environment",
            "production",
            "--stdin",
            "--json",
        ],
        Some(&env_secret),
    );
    owner.cli_json(
        &[
            "-R",
            &private,
            "variable",
            "set",
            "CHOICE",
            "ordinary",
            "--environment",
            "production",
            "--json",
        ],
        None,
    );
    let denial = outsider.cli(&["secret", "list", "--org", &org, "--json"], None);
    assert!(matches!(denial.status.code(), Some(4 | 8)));
    assert!(denial.stdout.is_empty());
    let unknown = owner.cli(
        &[
            "-R",
            &public,
            "secret",
            "set",
            "CHOICE",
            "--environment",
            "production",
            "--stdin",
        ],
        Some(&env_secret),
    );
    assert_eq!(unknown.status.code(), Some(8));

    let public_run = schedule(
        &owner,
        &public,
        &public_work,
        false,
        r#"test -z "${P1_BATCH:-}" && test -z "${P1_OTHER:-}" && test "$FROM_ALL" = yes && test -z "${FROM_PRIVATE:-}" && test -z "${CHOICE:-}""#,
    )
    .await;
    check_log(
        &wait_job(&owner, &public, public_run, "success").await,
        &secrets,
        false,
    );
    let gated_run = schedule(
        &owner,
        &private,
        &private_work,
        true,
        r#"test "$P1_BATCH" = env && test "$P1_OTHER" = 1 && test "$FROM_ALL" = yes && test "$FROM_PRIVATE" = yes && test "${CHOICE##*-}" = env
      printf 'masked=%s\n' "$CHOICE""#,
    )
    .await;
    let awaiting = wait_job(&owner, &private, gated_run, "waiting_approval").await;
    assert!(awaiting["log"].as_str().unwrap_or_default().is_empty());
    owner.cli_json(
        &[
            "-R",
            &private,
            "ci",
            "approve",
            &gated_run.to_string(),
            "verify",
            "--json",
        ],
        None,
    );
    check_log(
        &wait_job(&owner, &private, gated_run, "success").await,
        &secrets,
        true,
    );

    owner.cli_json(
        &[
            "-R",
            &private,
            "secret",
            "delete",
            "CHOICE",
            "--environment",
            "production",
            "--yes",
            "--json",
        ],
        None,
    );
    let repo_run = schedule(
        &owner,
        &private,
        &private_work,
        false,
        r#"test "${CHOICE##*-}" = repo
      printf 'masked=%s\n' "$CHOICE""#,
    )
    .await;
    check_log(
        &wait_job(&owner, &private, repo_run, "success").await,
        &secrets,
        true,
    );
    owner.cli_json(
        &[
            "-R", &private, "secret", "delete", "CHOICE", "--yes", "--json",
        ],
        None,
    );
    let org_run = schedule(
        &owner,
        &private,
        &private_work,
        true,
        r#"test "${CHOICE##*-}" = org
      printf 'masked=%s\n' "$CHOICE""#,
    )
    .await;
    wait_job(&owner, &private, org_run, "waiting_approval").await;
    owner.cli_json(
        &[
            "-R",
            &private,
            "ci",
            "approve",
            &org_run.to_string(),
            "verify",
            "--json",
        ],
        None,
    );
    check_log(
        &wait_job(&owner, &private, org_run, "success").await,
        &secrets,
        true,
    );

    owner.cli_json(
        &[
            "-R",
            &private,
            "repo",
            "edit",
            "--visibility",
            "public",
            "--json",
        ],
        None,
    );
    let visibility_run = schedule(
        &owner,
        &private,
        &private_work,
        false,
        r#"test "$FROM_ALL" = yes && test -z "${FROM_PRIVATE:-}" && test "${CHOICE##*-}" = org"#,
    )
    .await;
    check_log(
        &wait_job(&owner, &private, visibility_run, "success").await,
        &secrets,
        false,
    );
    let scratch = owner.cli_json(
        &[
            "-R",
            &private,
            "ci",
            "environment",
            "create",
            "scratch",
            "--json",
        ],
        None,
    );
    owner.cli_json(
        &[
            "-R",
            &private,
            "secret",
            "set",
            "SCRATCH",
            "--environment",
            "scratch",
            "--stdin",
            "--json",
        ],
        Some(&env_secret),
    );
    owner.cli_json(
        &[
            "-R",
            &private,
            "ci",
            "environment",
            "delete",
            "scratch",
            "--yes",
            "--json",
        ],
        None,
    );
    let recreated = owner.cli_json(
        &[
            "-R",
            &private,
            "ci",
            "environment",
            "create",
            "scratch",
            "--json",
        ],
        None,
    );
    assert_ne!(scratch["id"], recreated["id"]);
    let scratch_secrets = owner.cli_json(
        &[
            "-R",
            &private,
            "secret",
            "list",
            "--environment",
            "scratch",
            "--json",
        ],
        None,
    );
    assert!(scratch_secrets.as_array().is_some_and(Vec::is_empty));

    let retry = schedule(
        &owner,
        &private,
        &private_work,
        true,
        r#"test "${CHOICE##*-}" = rotated
      printf 'masked=%s\n' "$CHOICE""#,
    )
    .await;
    wait_job(&owner, &private, retry, "waiting_approval").await;
    owner.cli_json(
        &[
            "-R",
            &private,
            "ci",
            "approve",
            &retry.to_string(),
            "verify",
            "--json",
        ],
        None,
    );
    wait_job(&owner, &private, retry, "failed").await;
    let rotated = format!("{stamp}-from-rotated");
    owner.cli_json(
        &[
            "-R",
            &private,
            "secret",
            "set",
            "CHOICE",
            "--environment",
            "production",
            "--stdin",
            "--json",
        ],
        Some(&rotated),
    );
    restart_server(&owner).await;
    owner.cli_json(
        &[
            "-R",
            &private,
            "ci",
            "retry",
            &retry.to_string(),
            "--job",
            "verify",
            "--json",
        ],
        None,
    );
    let waiting = wait_job(&owner, &private, retry, "waiting_approval").await;
    assert!(waiting["log"].as_str().unwrap_or_default().is_empty());
    owner.cli_json(
        &[
            "-R",
            &private,
            "ci",
            "approve",
            &retry.to_string(),
            "verify",
            "--json",
        ],
        None,
    );
    check_log(
        &wait_job(&owner, &private, retry, "success").await,
        &[&org_secret, &repo_secret, &env_secret, &rotated],
        true,
    );
    if let Ok(runner) = std::env::var("IFG_E2E_SCOPES_RUNNER") {
        let approver: Value = outsider
            .client
            .send(Method::GET, "users/me", None)
            .await
            .unwrap();
        let approver = approver["id"].as_i64().unwrap().to_string();
        owner.cli_json(
            &[
                "-R",
                &private,
                "ci",
                "environment",
                "update",
                "production",
                "--approver",
                &approver,
                "--json",
            ],
            None,
        );
        let revoked = schedule(&owner, &private, &private_work, true, "test -n \"$CHOICE\"").await;
        wait_job(&owner, &private, revoked, "waiting_approval").await;
        manipulate_test_container(&runner, "ifg-p2-b-runner-", "stop");
        outsider.cli_json(
            &[
                "-R",
                &private,
                "ci",
                "approve",
                &revoked.to_string(),
                "verify",
                "--json",
            ],
            None,
        );
        owner.cli_json(
            &[
                "-R",
                &private,
                "ci",
                "environment",
                "update",
                "production",
                "--clear-approvers",
                "--json",
            ],
            None,
        );
        manipulate_test_container(&runner, "ifg-p2-b-runner-", "start");
        let blocked = wait_job(&owner, &private, revoked, "error").await;
        let log = blocked["log"].as_str().unwrap_or_default();
        assert!(!log.contains("verified-ci-scopes") && !log.contains(&rotated));
    }
}
