//! P2 group C real E2E: login, `auth status` metadata, `auth refresh`
//! (token stdin and browser device authorization), restricted PAT safety and
//! `auth status --org` against a live isolated IronForge instance.
//!
//! Run against a disposable server/container:
//!   IFG_E2E_URL=http://127.0.0.1:PORT \
//!   CARGO_BIN_EXE_ifg=/path/to/ifg \
//!   cargo test --locked -p ifg-e2e --test p2_auth_refresh -- --ignored --nocapture
//!
//! `IFG_E2E_URL_2` optionally names a second isolated instance for the
//! cross-instance isolation test; when it is unset that test reports a skip
//! without contacting anything.

use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::time::Duration;

use assert_cmd::Command as IfgCommand;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

const PW: &str = "Zq7!Pass-e2e-p2c";

fn e2e_url() -> String {
    std::env::var("IFG_E2E_URL").unwrap_or_else(|_| "http://localhost:8080".into())
}

fn e2e_url_2() -> Option<String> {
    std::env::var("IFG_E2E_URL_2")
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn ifg_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_ifg")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ifg"))
}

fn run_id() -> String {
    format!(
        "p2c-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs()
    )
}

fn anonymous(url: &str) -> Client {
    Client::builder(url)
        .user_agent("ifg-p2c-e2e")
        .timeout(Duration::from_secs(15))
        .max_retries(0)
        .build()
        .unwrap()
}

fn with_token(url: &str, token: &str) -> Client {
    Client::builder(url)
        .user_agent("ifg-p2c-e2e")
        .token(Secret::new(token))
        .timeout(Duration::from_secs(15))
        .max_retries(0)
        .build()
        .unwrap()
}

fn parse(bytes: Vec<u8>) -> Value {
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

async fn wait_health(url: &str) {
    let client = anonymous(url);
    for _ in 0..40 {
        if client.health().await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("no IronForge at {url}");
}

async fn register(url: &str, username: &str) -> (String, String) {
    let body = json!({
        "username": username,
        "email": format!("{username}@ifg.invalid"),
        "password": PW,
    });
    let response = parse(
        anonymous(url)
            .raw(Method::POST, "users/register", Some(&body))
            .await
            .expect("register user"),
    );
    let jwt = response["token"].as_str().expect("jwt").to_string();
    (jwt.clone(), jwt)
}

async fn create_pat(url: &str, jwt: &str, body: Value) -> (i64, String) {
    let response = parse(
        with_token(url, jwt)
            .raw(Method::POST, "users/tokens", Some(&body))
            .await
            .expect("create token"),
    );
    (
        response["id"].as_i64().expect("token id"),
        response["token"].as_str().expect("token value").to_string(),
    )
}

async fn create_repo(url: &str, jwt: &str, name: &str, org: Option<&str>) -> i64 {
    let mut body = json!({"name": name, "is_private": true, "auto_init": true});
    if let Some(org) = org {
        body["org"] = json!(org);
    }
    let response = parse(
        with_token(url, jwt)
            .raw(Method::POST, "repos", Some(&body))
            .await
            .expect("create repo"),
    );
    response["id"].as_i64().expect("repo id")
}

fn ifg(home: &TempDir) -> IfgCommand {
    let mut cmd = IfgCommand::new(ifg_bin());
    cmd.env("XDG_CONFIG_HOME", home.path())
        .env("HOME", home.path())
        .env_remove("IRONFORGE_CONFIG_DIR")
        .env_remove("IRONFORGE_URL")
        .env_remove("IRONFORGE_PAT")
        .env_remove("IFG_NO_INPUT")
        .env("NO_COLOR", "1");
    cmd
}

fn assert_no_secret(text: &str, secrets: &[&str]) {
    for secret in secrets {
        assert!(!text.contains(secret), "secret leaked in output: {text}");
    }
}

fn config_text(home: &TempDir) -> String {
    std::fs::read_to_string(home.path().join("ironforge/hosts.toml")).unwrap_or_default()
}

async fn login_with_token(home: &TempDir, url: &str, token: &str, repo: Option<&str>) {
    let mut cmd = ifg(home);
    cmd.args(["auth", "login", "--host", url, "--with-token"]);
    if let Some(repo) = repo {
        cmd.args(["-R", repo]);
    }
    let out = cmd.write_stdin(format!("{token}\n")).assert().success();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.get_output().stdout),
        String::from_utf8_lossy(&out.get_output().stderr)
    );
    assert_no_secret(&text, &[token]);
}

fn status_json(home: &TempDir, extra: &[&str]) -> (Value, String, String) {
    let mut args = vec!["auth", "status", "--json"];
    args.extend_from_slice(extra);
    let out = ifg(home).args(&args).assert().success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    let value: Value = serde_json::from_str(&stdout).expect("status JSON");
    (value, stdout, stderr)
}

fn org_row<'a>(value: &'a Value, key: &str) -> &'a Value {
    value
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["host"] == key)
        .unwrap()
}

#[tokio::test]
#[ignore = "needs a live IronForge (IFG_E2E_URL)"]
async fn status_refresh_org_and_device_authorization_on_a_real_server() {
    let url = e2e_url();
    wait_health(&url).await;
    let id = run_id();
    let owner = format!("{id}-owner");
    let outsider = format!("{id}-outsider");
    let (owner_jwt, _) = register(&url, &owner).await;
    let (outsider_jwt, _) = register(&url, &outsider).await;

    // One private org with one private repository.
    let org_name = format!("{id}-org");
    let org = parse(
        with_token(&url, &owner_jwt)
            .raw(
                Method::POST,
                "orgs",
                Some(&json!({"name": org_name, "visibility": "private"})),
            )
            .await
            .expect("create org"),
    );
    assert_eq!(org["name"], org_name.as_str());
    let repo_name = format!("{id}-repo");
    create_repo(&url, &owner_jwt, &repo_name, Some(&org_name)).await;

    let pat_a = create_pat(
        &url,
        &owner_jwt,
        json!({"name": format!("{id}-a"), "scopes": "repo,user", "expires_at": "2099-01-01T00:00:00Z"}),
    )
    .await;
    let pat_b = create_pat(
        &url,
        &owner_jwt,
        json!({"name": format!("{id}-b"), "scopes": "repo,user", "expires_at": "2098-01-01T00:00:00Z"}),
    )
    .await;
    let outsider_pat = create_pat(
        &url,
        &outsider_jwt,
        json!({"name": format!("{id}-out"), "scopes": "repo,user"}),
    )
    .await;

    let home = TempDir::new().unwrap();
    login_with_token(&home, &url, &pat_a.1, None).await;

    // 1. status: metadata, expiry, scope restriction and source.
    let (rows, stdout, stderr) = status_json(&home, &[]);
    assert_no_secret(&format!("{stdout}{stderr}"), &[&pat_a.1, &pat_b.1]);
    let row = &rows[0];
    let key = row["host"].as_str().unwrap().to_string();
    assert_eq!(row["user"], owner.as_str());
    assert_eq!(row["credential_kind"], "personal_access_token");
    assert_eq!(row["credential_state"], "active");
    assert_eq!(row["scope_status"], "known");
    assert_eq!(row["repo_restricted"], false);
    assert_eq!(row["expiry_known"], true);
    assert_eq!(row["expired"], false);
    assert_eq!(row["expires_at"], "2099-01-01T00:00:00Z");
    assert_eq!(row["diagnosis"]["basis"], "server-metadata");
    let scopes = row["scopes"].as_array().unwrap();
    assert!(scopes.iter().any(|s| s == "repo"));
    assert!(scopes.iter().any(|s| s == "user"));

    // 2. refresh with stdin token: same account/profile switches, old stays valid.
    let out = ifg(&home)
        .args(["--no-input", "auth", "refresh", "--with-token"])
        .write_stdin(format!("{}\n", pat_b.1))
        .assert()
        .success();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.get_output().stdout),
        String::from_utf8_lossy(&out.get_output().stderr)
    );
    assert!(text.contains("Refreshed credential"), "{text}");
    assert!(text.contains("previous token was NOT revoked"), "{text}");
    assert_no_secret(&text, &[&pat_a.1, &pat_b.1]);
    assert!(config_text(&home).contains(&pat_b.1));
    assert!(!config_text(&home).contains(&pat_a.1));
    // Old token still authenticates and still exists in the token list.
    with_token(&url, &pat_a.1)
        .users()
        .me()
        .await
        .expect("old token remains valid server-side");
    let tokens = parse(
        with_token(&url, &owner_jwt)
            .raw(Method::GET, "users/tokens", None)
            .await
            .unwrap(),
    );
    let token_ids: Vec<i64> = tokens
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|token| token["id"].as_i64())
        .collect();
    assert!(
        token_ids.contains(&pat_a.0),
        "old token was revoked unexpectedly"
    );
    let (rows, _, _) = status_json(&home, &[]);
    assert_eq!(org_row(&rows, &key)["expires_at"], "2098-01-01T00:00:00Z");

    // 3. org access diagnostic: owner sees membership and the repository;
    // an outsider cannot see a private org.
    let (value, stdout, stderr) = status_json(&home, &["--org", &org_name]);
    assert_no_secret(&format!("{stdout}{stderr}"), &[&pat_a.1, &pat_b.1]);
    assert_eq!(value["status"], "ok");
    assert_eq!(value["request_authorized"], true);
    assert_eq!(value["membership"]["is_member"], true);
    assert_eq!(value["membership"]["role"], "owner");
    assert_eq!(value["access"]["can_admin_org"], true);
    assert!(value["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .any(|repo| repo["full_name"] == format!("{org_name}/{repo_name}")));

    let outsider_home = TempDir::new().unwrap();
    login_with_token(&outsider_home, &url, &outsider_pat.1, None).await;
    let (value, stdout, stderr) = status_json(&outsider_home, &["--org", &org_name]);
    assert_no_secret(&format!("{stdout}{stderr}"), &[&outsider_pat.1]);
    assert_eq!(value["status"], "not_found");
    assert_eq!(value["organization"], Value::Null);

    // 4. repository-restricted PAT: login, metadata, refresh safety.
    let restricted_a = create_pat(
        &url,
        &owner_jwt,
        json!({"name": format!("{id}-ra"), "scopes": "repo:read", "repos": [format!("{org_name}/{repo_name}")], "expires_at": "2099-01-01T00:00:00Z"}),
    )
    .await;
    let restricted_b = create_pat(
        &url,
        &owner_jwt,
        json!({"name": format!("{id}-rb"), "scopes": "repo:read", "repos": [format!("{org_name}/{repo_name}")]}),
    )
    .await;
    let unbounded_read = create_pat(
        &url,
        &owner_jwt,
        json!({"name": format!("{id}-unbounded"), "scopes": "repo:read"}),
    )
    .await;
    let restricted_home = TempDir::new().unwrap();
    login_with_token(
        &restricted_home,
        &url,
        &restricted_a.1,
        Some(&format!("{org_name}/{repo_name}")),
    )
    .await;
    let (rows, stdout, stderr) = status_json(&restricted_home, &[]);
    assert_no_secret(&format!("{stdout}{stderr}"), &[&restricted_a.1]);
    let restricted_row = &rows[0];
    assert_eq!(restricted_row["user"], owner.as_str());
    assert_eq!(restricted_row["credential_kind"], "personal_access_token");
    assert_eq!(restricted_row["repo_restricted"], true);
    assert_eq!(
        restricted_row["repos"],
        json!([format!("{org_name}/{repo_name}")])
    );
    assert_eq!(restricted_row["scopes"], json!(["repo:read"]));
    assert_eq!(restricted_row["diagnosis"]["basis"], "server-metadata");

    // refresh to a token with the same restriction works
    let out = ifg(&restricted_home)
        .args(["auth", "refresh", "--with-token"])
        .write_stdin(format!("{}\n", restricted_b.1))
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stdout).contains("limited to repositories"));
    with_token(&url, &restricted_a.1)
        .repos()
        .starred(&org_name, &repo_name)
        .await
        .expect("old restricted token remains valid");

    // refresh must not widen a restricted token with an unrestricted PAT
    let before =
        std::fs::read_to_string(restricted_home.path().join("ironforge/hosts.toml")).unwrap();
    let out = ifg(&restricted_home)
        .args(["auth", "refresh", "--with-token"])
        .write_stdin(format!("{}\n", unbounded_read.1))
        .assert()
        .code(4);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(stderr.contains("repository-restricted"), "{stderr}");
    // A token with a different scope profile is refused as well.
    let out = ifg(&restricted_home)
        .args(["auth", "refresh", "--with-token"])
        .write_stdin(format!("{}\n", pat_a.1))
        .assert()
        .code(4);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(stderr.contains("scopes"), "{stderr}");
    let after =
        std::fs::read_to_string(restricted_home.path().join("ironforge/hosts.toml")).unwrap();
    assert_eq!(before, after, "config changed on refused widening");
    with_token(&url, &token_from_config(&after))
        .users()
        .credential()
        .await
        .expect("restricted token still works after refused widening");

    // organization diagnostic with a restricted token is explained, not leaked
    let (value, stdout, stderr) = status_json(&restricted_home, &["--org", &org_name]);
    assert_no_secret(
        &format!("{stdout}{stderr}"),
        &[&restricted_b.1, &unbounded_read.1, &pat_a.1],
    );
    assert_eq!(value["status"], "denied");
    assert_eq!(value["request_authorized"], false);
    let diagnosis = value["diagnosis"].to_string();
    assert!(diagnosis.contains("limited to repositories"), "{diagnosis}");
    assert!(
        !diagnosis.contains(&repo_name) || diagnosis.contains("allow-list"),
        "{diagnosis}"
    );

    // 5. browser device authorization against the real server (success then denied).
    // Use a fresh account/config as the active account.
    let device_user = format!("{id}-dev");
    let (device_jwt, _) = register(&url, &device_user).await;
    let device_seed = create_pat(
        &url,
        &device_jwt,
        json!({"name": format!("{id}-seed"), "scopes": "repo,user"}),
    )
    .await;
    let device_home = TempDir::new().unwrap();
    login_with_token(&device_home, &url, &device_seed.1, None).await;

    // Success: approve the device code from the account session.
    let before_seed = with_token(&url, &device_seed.1);
    let success_log = device_home.path().join("device-success.log");
    let child = StdCommand::new(ifg_bin())
        .args(["auth", "refresh", "--web", "--no-browser"])
        .env("XDG_CONFIG_HOME", device_home.path())
        .env("HOME", device_home.path())
        .env_remove("IRONFORGE_CONFIG_DIR")
        .env_remove("IRONFORGE_URL")
        .env_remove("IRONFORGE_PAT")
        .env_remove("IFG_NO_INPUT")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(
            std::fs::File::create(&success_log).expect("device log"),
        ))
        .spawn()
        .expect("spawn ifg auth refresh --web");
    let code = wait_for_device_code(&success_log);
    let confirm = with_token(&url, &device_jwt)
        .raw(
            Method::POST,
            "oauth/device/confirm",
            Some(&json!({"user_code": code, "approve": true})),
        )
        .await
        .expect("confirm device code");
    assert_eq!(parse(confirm)["approved"], true);
    let output = child.wait_with_output().expect("device refresh result");
    let log = std::fs::read_to_string(&success_log).unwrap_or_default();
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), log);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("Refreshed credential"), "{text}");
    assert!(config_text(&device_home).contains("ifp_"));
    assert_no_secret(&text, &[&device_seed.1]);
    let refreshed = config_text(&device_home);
    assert!(
        !refreshed.contains(&device_seed.1),
        "device refresh did not replace token"
    );
    // The device-issued token must authenticate.
    let refreshed_token = token_from_config(&refreshed);
    with_token(&url, &refreshed_token)
        .users()
        .me()
        .await
        .expect("device-issued token authenticates");
    before_seed
        .users()
        .me()
        .await
        .expect("seed token stays valid (not revoked)");

    // Denied: the old credential must stay in place.
    let deny_home = TempDir::new().unwrap();
    login_with_token(&deny_home, &url, &device_seed.1, None).await;
    let before_deny = config_text(&deny_home);
    let deny_log = deny_home.path().join("device-deny.log");
    let child = StdCommand::new(ifg_bin())
        .args(["auth", "refresh", "--web", "--no-browser"])
        .env("XDG_CONFIG_HOME", deny_home.path())
        .env("HOME", deny_home.path())
        .env_remove("IRONFORGE_CONFIG_DIR")
        .env_remove("IRONFORGE_URL")
        .env_remove("IRONFORGE_PAT")
        .env_remove("IFG_NO_INPUT")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(
            std::fs::File::create(&deny_log).expect("deny log"),
        ))
        .spawn()
        .expect("spawn ifg auth refresh --web (deny)");
    let code = wait_for_device_code(&deny_log);
    with_token(&url, &device_jwt)
        .raw(
            Method::POST,
            "oauth/device/confirm",
            Some(&json!({"user_code": code, "approve": false})),
        )
        .await
        .expect("deny device code");
    let output = child.wait_with_output().expect("denied refresh result");
    let deny_text = std::fs::read_to_string(&deny_log).unwrap_or_default();
    assert_eq!(
        output.status.code(),
        Some(4),
        "denied refresh should exit 4: {deny_text}"
    );
    assert_eq!(config_text(&deny_home), before_deny);
    with_token(&url, &device_seed.1)
        .users()
        .me()
        .await
        .expect("credential stays usable after denied device authorization");

    // 6. offline host is reported as unreachable (status stays exit 0).
    let offline_home = TempDir::new().unwrap();
    std::fs::create_dir_all(offline_home.path().join("ironforge")).unwrap();
    let offline_file = offline_home.path().join("ironforge/hosts.toml");
    std::fs::write(
        &offline_file,
        "[hosts.\"127.0.0.1:9\"]\nurl = \"http://127.0.0.1:9\"\nuser = \"x\"\ntoken = \"ifp_offline_fixture\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&offline_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let out = ifg(&offline_home)
        .args(["auth", "status", "--json"])
        .assert()
        .success();
    let rows: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(rows[0]["credential_state"], "unreachable");

    // 7. legacy config without recorded metadata still gets live metadata in
    // status and can be refreshed when the token is still accepted.
    let legacy_home = TempDir::new().unwrap();
    std::fs::create_dir_all(legacy_home.path().join("ironforge")).unwrap();
    let legacy_file = legacy_home.path().join("ironforge/hosts.toml");
    let legacy_text = format!(
        "[hosts.\"{key}\"]\nurl = \"{url}\"\nuser = \"{owner}\"\ntoken = \"{}\"\n",
        pat_b.1
    );
    std::fs::write(&legacy_file, &legacy_text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&legacy_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let (legacy_rows, stdout, stderr) = status_json(&legacy_home, &[]);
    assert_no_secret(&format!("{stdout}{stderr}"), &[&pat_b.1]);
    assert_eq!(legacy_rows[0]["credential_state"], "active");
    assert_eq!(legacy_rows[0]["scope_status"], "known");
    assert_eq!(legacy_rows[0]["diagnosis"]["basis"], "server-metadata");
    let out = ifg(&legacy_home)
        .args(["auth", "refresh", "--with-token"])
        .write_stdin(format!("{}\n", pat_a.1))
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stdout).contains("Refreshed credential"));
    with_token(&url, &pat_b.1)
        .users()
        .me()
        .await
        .expect("replaced token remains valid");
}

fn token_from_config(text: &str) -> String {
    token_for_host(text, None).expect("token in config")
}

fn token_for_host(text: &str, host_key: Option<&str>) -> Option<String> {
    let mut in_host = host_key.is_none();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            match host_key {
                Some(key) => in_host = trimmed == format!("[hosts.\"{key}\"]"),
                None => in_host = true,
            }
            continue;
        }
        if in_host {
            if let Some(value) = trimmed.strip_prefix("token = \"") {
                if let Some(value) = value.strip_suffix('"') {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

fn wait_for_device_code(log: &Path) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(text) = std::fs::read_to_string(log) {
            if let Some(index) = text.find("Enter code ") {
                let rest = &text[index + "Enter code ".len()..];
                if let Some(code) = rest.split_whitespace().next() {
                    if !code.is_empty() {
                        return code.to_string();
                    }
                }
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for device code in {}: {}",
            log.display(),
            std::fs::read_to_string(log).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[tokio::test]
#[ignore = "needs two live IronForge instances (IFG_E2E_URL and IFG_E2E_URL_2)"]
async fn two_instances_keep_credentials_and_refresh_isolated() {
    let first = e2e_url();
    let Some(second) = e2e_url_2() else {
        eprintln!("IFG_E2E_URL_2 is not set; skipping two-instance isolation test");
        return;
    };
    wait_health(&first).await;
    wait_health(&second).await;
    let id = run_id();
    let user = format!("{id}-two");
    let (jwt1, _) = register(&first, &user).await;
    let (jwt2, _) = register(&second, &user).await;
    let pat1 = create_pat(
        &first,
        &jwt1,
        json!({"name": format!("{id}-one"), "scopes": "repo,user"}),
    )
    .await;
    let pat2 = create_pat(
        &second,
        &jwt2,
        json!({"name": format!("{id}-two"), "scopes": "repo,user"}),
    )
    .await;
    let pat1_new = create_pat(
        &first,
        &jwt1,
        json!({"name": format!("{id}-one-new"), "scopes": "repo,user"}),
    )
    .await;

    let home = TempDir::new().unwrap();
    login_with_token(&home, &first, &pat1.1, None).await;
    login_with_token(&home, &second, &pat2.1, None).await;

    let (rows, stdout, stderr) = status_json(&home, &[]);
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_no_secret(
        &format!("{stdout}{stderr}"),
        &[&pat1.1, &pat2.1, &pat1_new.1],
    );
    let first_key = first
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .to_string();
    let second_key = second
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .to_string();
    assert_eq!(org_row(&rows, &first_key)["user"], user.as_str());
    assert_eq!(org_row(&rows, &second_key)["user"], user.as_str());

    // Refresh the first instance by --host name; second stays untouched.
    ifg(&home)
        .args(["--host", &first_key, "auth", "refresh", "--with-token"])
        .write_stdin(format!("{}\n", pat1_new.1))
        .assert()
        .success();
    let config = config_text(&home);
    assert_eq!(
        token_for_host(&config, Some(&first_key)).as_deref(),
        Some(pat1_new.1.as_str())
    );
    assert_eq!(
        token_for_host(&config, Some(&second_key)).as_deref(),
        Some(pat2.1.as_str())
    );
    // The first token used against its own instance still works; a token from
    // instance two never validates against instance one and vice versa.
    with_token(&first, &pat1.1)
        .users()
        .me()
        .await
        .expect("old token valid on its instance");
    assert!(with_token(&first, &pat2.1).users().me().await.is_err());
    assert!(with_token(&second, &pat1_new.1).users().me().await.is_err());
}
