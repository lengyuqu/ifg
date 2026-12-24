//! P2 group C CLI tests: credential metadata in `auth status`, `auth refresh`
//! and the read-only `auth status --org ORG` diagnostic.
//!
//! All servers are wiremock; tokens are fixtures that must never appear in
//! stdout, stderr or saved diagnostics.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const OLD: &str = "ifp_old_secret_token_value";
const NEW: &str = "ifp_new_secret_token_value";

fn rfc3339_at(offset_secs: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let secs = now + offset_secs;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

fn fingerprint(token: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    let digest = hasher.finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

fn host_key(server: &MockServer) -> String {
    server.uri().trim_start_matches("http://").to_string()
}

struct Credential {
    kind: &'static str,
    state: &'static str,
    token_id: Option<i64>,
    scopes: Option<Vec<&'static str>>,
    repos: Option<Vec<&'static str>>,
    refs: Option<Vec<&'static str>>,
    expires_at: Option<String>,
}

impl Credential {
    fn active(scopes: &[&'static str]) -> Self {
        Self {
            kind: "personal_access_token",
            state: "active",
            token_id: Some(1),
            scopes: Some(scopes.to_vec()),
            repos: None,
            refs: None,
            expires_at: Some("2099-01-01T00:00:00Z".into()),
        }
    }

    fn json(&self, username: &str) -> Value {
        let token = if self.kind == "personal_access_token" {
            json!({
                "id": self.token_id,
                "name": "fixture",
                "scopes": self.scopes.clone().unwrap_or_default(),
                "repos": self.repos.clone().map(|r| json!(r)),
                "refs": self.refs.clone().map(|r| json!(r)),
                "expires_at": self.expires_at,
                "created_at": "2026-01-01T00:00:00Z",
                "last_used_at": null,
            })
        } else {
            Value::Null
        };
        json!({
            "kind": self.kind,
            "state": self.state,
            "user_id": 1,
            "username": username,
            "token": token,
        })
    }
}

struct HostFile {
    url: String,
    user: &'static str,
    token: &'static str,
    validated_repo: Option<&'static str>,
    credential: Option<String>,
    extra: String,
}

impl HostFile {
    fn new(server: &MockServer, user: &'static str, token: &'static str) -> Self {
        Self {
            url: server.uri(),
            user,
            token,
            validated_repo: None,
            credential: None,
            extra: String::new(),
        }
    }

    fn with_credential(mut self, credential: &Credential, token: &str) -> Self {
        let mut lines = vec![
            format!("kind = \"{}\"", credential.kind),
            "user_id = 1".to_string(),
            format!("username = \"{}\"", self.user),
            "observed_at = \"2026-12-01T00:00:00Z\"".to_string(),
            format!("token_sha256 = \"{}\"", fingerprint(token)),
        ];
        if let Some(id) = credential.token_id {
            lines.push(format!("token_id = {id}"));
        }
        if let Some(scopes) = &credential.scopes {
            lines.push(format!(
                "scopes = [{}]",
                scopes
                    .iter()
                    .map(|scope| format!("\"{scope}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        lines.push(format!("repo_restricted = {}", credential.repos.is_some()));
        if let Some(repos) = &credential.repos {
            lines.push(format!(
                "repos = [{}]",
                repos
                    .iter()
                    .map(|repo| format!("\"{repo}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        lines.push(format!("ref_restricted = {}", credential.refs.is_some()));
        if let Some(refs) = &credential.refs {
            lines.push(format!(
                "refs = [{}]",
                refs.iter()
                    .map(|r| format!("\"{r}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        lines.push("expiry_known = true".into());
        if let Some(expires_at) = &credential.expires_at {
            lines.push(format!("expires_at = \"{expires_at}\""));
        }
        self.credential = Some(lines.join("\n"));
        self
    }

    fn render(&self) -> String {
        let key = self
            .url
            .trim_start_matches("http://")
            .trim_start_matches("https://");
        let mut out = format!(
            "[hosts.\"{key}\"]\nurl = \"{}\"\nuser = \"{}\"\ntoken = \"{}\"\n",
            self.url, self.user, self.token
        );
        if let Some(repo) = self.validated_repo {
            out.push_str(&format!("validated_repo = \"{repo}\"\n"));
        }
        if let Some(cred) = &self.credential {
            out.push_str(&format!("\n[hosts.\"{key}\".credential]\n{cred}\n"));
        }
        out.push_str(&self.extra);
        out
    }
}

fn write_config(dir: &Path, text: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let file = dir.join("hosts.toml");
    std::fs::write(&file, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    file
}

fn ifg(dir: &Path) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_CONFIG_DIR", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("HOME", dir)
        .env_remove("IRONFORGE_URL")
        .env_remove("IRONFORGE_PAT")
        .env_remove("IFG_NO_INPUT")
        .env("NO_COLOR", "1");
    cmd
}

async fn mount_server_basics(server: &MockServer, token: &str, username: &str) {
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .and(header("authorization", format!("Bearer {token}")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": 1, "username": username})),
        )
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/explore"))
        .and(header("authorization", format!("Bearer {token}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"version": "0.7.0"})))
        .mount(server)
        .await;
}

fn assert_no_token(text: &str, tokens: &[&str]) {
    for token in tokens {
        assert!(!text.contains(token), "token leaked in output: {text}");
    }
}

async fn mount_metadata(server: &MockServer, token: &str, info: Value) {
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me/credential"))
        .and(header("authorization", format!("Bearer {token}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(info))
        .mount(server)
        .await;
}

#[tokio::test]
async fn status_reports_restricted_token_scope_expiry_and_warnings() {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let expires = rfc3339_at(3 * 86_400);
    let mut credential = Credential::active(&["repo:read"]);
    credential.repos = Some(vec!["alice/demo"]);
    credential.expires_at = Some(expires.clone());
    let host = HostFile::new(&server, "alice", OLD).with_credential(&credential, OLD);
    write_config(dir.path(), &host.render());
    // A repository-restricted token cannot use /users/me/repos/explore;
    // metadata is still reachable and reports the restriction.
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .and(header("authorization", format!("Bearer {OLD}")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": 1, "username": "alice"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/explore"))
        .and(header("authorization", format!("Bearer {OLD}")))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"version": "0.7.0"})))
        .mount(&server)
        .await;
    mount_metadata(&server, OLD, credential.json("alice")).await;

    let result = ifg(dir.path())
        .args(["auth", "status", "--json"])
        .assert()
        .success();
    let stdout = String::from_utf8(result.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8(result.get_output().stderr.clone()).unwrap();
    assert_no_token(&stdout, &[OLD]);
    assert_no_token(&stderr, &[OLD]);
    let rows: Value = serde_json::from_str(&stdout).unwrap();
    let row = &rows[0];
    // Existing fields stay.
    assert_eq!(row["host"], host_key(&server));
    assert_eq!(row["user"], "alice");
    assert_eq!(row["repo_scope"], "denied"); // restricted token cannot list explore
    assert_eq!(row["user_scope"], "ok");
    assert_eq!(row["source"], "config-dir");
    // New fields.
    assert_eq!(row["credential_kind"], "personal_access_token");
    assert_eq!(row["credential_state"], "active");
    assert_eq!(row["scopes"], json!(["repo:read"]));
    assert_eq!(row["scope_status"], "known");
    assert_eq!(row["repo_restricted"], true);
    assert_eq!(row["repos"], json!(["alice/demo"]));
    assert_eq!(row["expiry_known"], true);
    assert_eq!(row["expired"], false);
    assert_eq!(row["expiring_soon"], true);
    assert_eq!(row["expires_at"], expires);
    assert!(row["expires_in_seconds"].as_i64().unwrap() > 0);
    assert_eq!(row["diagnosis"]["basis"], "server-metadata");
    assert!(row["diagnosis"]["reasons"]
        .to_string()
        .contains("limited to repositories"));

    // Text mode: original table plus a credential summary/warning on stderr.
    let text = ifg(dir.path()).args(["auth", "status"]).assert().success();
    let stdout = String::from_utf8(text.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8(text.get_output().stderr.clone()).unwrap();
    assert!(
        stdout.contains("HOST") && stdout.contains("USER-SCOPE"),
        "{stdout}"
    );
    assert!(stderr.contains("credential personal_access_token active (basis: server-metadata)"));
    assert!(stderr.contains("expires soon"));
    assert!(stderr.contains("warning: credential for"));
    assert_no_token(&format!("{stdout}{stderr}"), &[OLD]);
}

#[tokio::test]
async fn status_distinguishes_expiry_from_rejection_without_assuming_revocation() {
    // Expired: server says expired with metadata.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let mut credential = Credential::active(&["repo", "user"]);
    credential.state = "expired";
    credential.expires_at = Some(rfc3339_at(-3600));
    let host = HostFile::new(&server, "alice", OLD).with_credential(&credential, OLD);
    write_config(dir.path(), &host.render());
    mount_server_basics(&server, OLD, "alice").await;
    mount_metadata(&server, OLD, credential.json("alice")).await;
    let out = ifg(dir.path())
        .args(["auth", "status", "--json"])
        .assert()
        .success();
    let rows: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(rows[0]["credential_state"], "expired");
    assert_eq!(rows[0]["expired"], true);
    assert!(rows[0]["diagnosis"]["reasons"]
        .to_string()
        .contains("reports expired"));

    // Prior metadata does not establish why the server now rejects a token.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let revocable = Credential::active(&["repo", "user"]);
    let host = HostFile::new(&server, "alice", OLD).with_credential(&revocable, OLD);
    write_config(dir.path(), &host.render());
    for route in ["/api/v1/users/me", "/api/v1/repos/explore", "/health"] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(if route == "/health" {
                200
            } else {
                401
            }))
            .mount(&server)
            .await;
    }
    let out = ifg(dir.path())
        .args(["auth", "status", "--json"])
        .assert()
        .success();
    let rows: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(rows[0]["credential_state"], "rejected");
    assert!(rows[0]["diagnosis"]["basis"]
        .as_str()
        .unwrap()
        .contains("server-rejection"));
    assert!(rows[0]["diagnosis"]["reasons"]
        .to_string()
        .contains("did not confirm the reason"));

    // No recorded metadata and a 401: only "rejected" is provable.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let host = HostFile::new(&server, "alice", OLD);
    write_config(dir.path(), &host.render());
    for route in [
        "/api/v1/users/me",
        "/api/v1/repos/explore",
        "/api/v1/users/me/credential",
        "/health",
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(if route == "/health" {
                200
            } else {
                401
            }))
            .mount(&server)
            .await;
    }
    let out = ifg(dir.path())
        .args(["auth", "status", "--json"])
        .assert()
        .success();
    let rows: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(rows[0]["credential_state"], "rejected");
    assert_eq!(rows[0]["scopes"], Value::Null);
    assert_eq!(rows[0]["scope_status"], "unknown");
    assert_eq!(rows[0]["expiry_known"], false);
    assert!(rows[0]["diagnosis"]["reasons"]
        .to_string()
        .contains("cannot be distinguished"));
}

#[tokio::test]
async fn status_reports_old_server_unknown_and_env_credentials() {
    // Old server: metadata route absent (unmocked -> 404), probes succeed.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let host = HostFile::new(&server, "alice", OLD);
    write_config(dir.path(), &host.render());
    mount_server_basics(&server, OLD, "alice").await;
    let out = ifg(dir.path())
        .args(["auth", "status", "--json"])
        .assert()
        .success();
    let rows: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(rows[0]["credential_state"], "active");
    assert_eq!(rows[0]["credential_kind"], Value::Null);
    assert_eq!(rows[0]["scopes"], Value::Null);
    assert_eq!(rows[0]["scope_status"], "unknown");
    assert_eq!(rows[0]["repo_restricted"], Value::Null);
    assert_eq!(rows[0]["expiry_known"], false);
    assert_eq!(rows[0]["diagnosis"]["basis"], "http-probe");
    assert!(rows[0]["diagnosis"]["reasons"]
        .to_string()
        .contains("does not expose credential metadata"));

    // Environment credentials: source is env, metadata still comes from the
    // presented token when the server exposes it; never print the token.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let credential = Credential::active(&["repo", "user"]);
    mount_server_basics(&server, "ifp_env_token_value", "envuser").await;
    mount_metadata(&server, "ifp_env_token_value", credential.json("envuser")).await;
    let out = ifg(dir.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_env_token_value")
        .args(["auth", "status", "--json"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert_no_token(&stdout, &["ifp_env_token_value"]);
    let rows: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(rows[0]["source"], "env");
    assert_eq!(rows[0]["credential_source"], "env");
    assert_eq!(rows[0]["scopes"], json!(["repo", "user"]));
    assert_eq!(rows[0]["credential_state"], "active");

    // Unreachable host: credential state is unreachable, exit code stays 0.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let text = format!(
        "[hosts.\"127.0.0.1:9\"]\nurl = \"http://127.0.0.1:9\"\nuser = \"alice\"\ntoken = \"{OLD}\"\n"
    );
    write_config(dir.path(), &text);
    let _ = server;
    let out = ifg(dir.path())
        .args(["auth", "status", "--json"])
        .assert()
        .success();
    let rows: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(rows[0]["credential_state"], "unreachable");
    assert_eq!(rows[0]["repo_scope"], "unreachable");
    assert_eq!(rows[0]["diagnosis"]["basis"], "http-offline");
}

async fn mount_refresh_pair(server: &MockServer, old_info: Value, new_info: Value) {
    mount_metadata(server, OLD, old_info).await;
    mount_metadata(server, NEW, new_info).await;
}

fn read_config(dir: &Path) -> toml::Value {
    std::fs::read_to_string(dir.join("hosts.toml"))
        .unwrap()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn refresh_replaces_active_credential_atomically_and_never_revokes_old() {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let old_cred = Credential::active(&["repo", "user"]);
    let mut new_cred = Credential::active(&["repo", "user"]);
    new_cred.token_id = Some(2);
    new_cred.expires_at = Some("2099-02-01T00:00:00Z".into());
    let host = HostFile::new(&server, "alice", OLD).with_credential(&old_cred, OLD);
    let file = write_config(dir.path(), &host.render());
    mount_refresh_pair(&server, old_cred.json("alice"), new_cred.json("alice")).await;
    // Default must not revoke the old token server-side.
    Mock::given(method("DELETE"))
        .and(path("/api/v1/users/tokens/1"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&server)
        .await;

    let out = ifg(dir.path())
        .args(["--no-input", "-vv", "auth", "refresh", "--with-token"])
        .write_stdin(NEW)
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(
        stdout.contains("Refreshed credential for alice"),
        "{stdout}"
    );
    assert!(
        stdout.contains("previous token was NOT revoked"),
        "{stdout}"
    );
    assert!(stdout.contains("Settings"), "{stdout}");
    assert_no_token(&format!("{stdout}{stderr}"), &[OLD, NEW]);

    let config = read_config(dir.path());
    let key = host_key(&server);
    let entry = &config["hosts"][&key];
    assert_eq!(entry["token"].as_str(), Some(NEW));
    assert_eq!(entry["user"].as_str(), Some("alice"));
    assert_eq!(entry["credential"]["token_id"].as_integer(), Some(2));
    assert_eq!(
        entry["credential"]["token_sha256"].as_str(),
        Some(fingerprint(NEW).as_str())
    );
    assert_eq!(
        entry["credential"]["expires_at"].as_str(),
        Some("2099-02-01T00:00:00Z")
    );
    let stored = std::fs::read_to_string(&file).unwrap();
    assert!(!stored.contains(OLD), "old token remained in config");
    // Both metadata calls were authenticated with their own token.
    let requests = server.received_requests().await.unwrap();
    let auths: Vec<String> = requests
        .iter()
        .filter(|request| request.url.path() == "/api/v1/users/me/credential")
        .map(|request| {
            request
                .headers
                .get("authorization")
                .unwrap()
                .to_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert!(auths.contains(&format!("Bearer {OLD}")), "{auths:?}");
    assert!(auths.contains(&format!("Bearer {NEW}")), "{auths:?}");
}

#[tokio::test]
async fn refresh_uses_recorded_metadata_when_old_token_is_revoked_or_expired() {
    // Revoked old token: metadata 401, recorded metadata matches the token.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let old_cred = Credential::active(&["repo", "user"]);
    let new_cred = Credential::active(&["repo", "user"]);
    let host = HostFile::new(&server, "alice", OLD).with_credential(&old_cred, OLD);
    write_config(dir.path(), &host.render());
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me/credential"))
        .and(header("authorization", format!("Bearer {OLD}")))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    mount_metadata(&server, NEW, new_cred.json("alice")).await;
    let out = ifg(dir.path())
        .args(["auth", "refresh", "--no-input", "--with-token"])
        .write_stdin(NEW)
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stdout)
        .contains("Refreshed credential for alice"));

    // Expired old token: server returns expired metadata; refresh accepts it
    // as constraint evidence and validates the new token.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let mut expired = Credential::active(&["repo:read"]);
    expired.state = "expired";
    expired.repos = Some(vec!["alice/demo"]);
    let replacement = expired.clone_for_new();
    let host = HostFile::new(&server, "alice", OLD).with_credential(&expired, OLD);
    write_config(dir.path(), &host.render());
    mount_refresh_pair(&server, expired.json("alice"), replacement.json("alice")).await;
    let out = ifg(dir.path())
        .args(["auth", "refresh", "--with-token"])
        .write_stdin(NEW)
        .assert()
        .success();
    assert!(!String::from_utf8_lossy(&out.get_output().stdout).contains("remains valid"));
    assert!(String::from_utf8_lossy(&out.get_output().stdout)
        .contains("limited to repositories: alice/demo"));
}

#[tokio::test]
async fn refresh_refuses_account_scope_and_restriction_changes_without_writing() {
    // (name, old credential, new credential, extra setup flag)
    let cases: Vec<(&str, Credential, Credential, &str)> = vec![
        (
            "reused username",
            Credential::active(&["repo", "user"]),
            Credential::active(&["repo", "user"]),
            "reused",
        ),
        (
            "account switch",
            Credential::active(&["repo", "user"]),
            Credential::active(&["repo", "user"]),
            "bob",
        ),
        (
            "unrestricted widens restricted",
            {
                let mut old = Credential::active(&["repo:read"]);
                old.repos = Some(vec!["alice/demo"]);
                old
            },
            Credential::active(&["repo:read"]),
            "",
        ),
        (
            "repository list differs",
            {
                let mut old = Credential::active(&["repo:read"]);
                old.repos = Some(vec!["alice/demo"]);
                old
            },
            {
                let mut new = Credential::active(&["repo:read"]);
                new.repos = Some(vec!["alice/other"]);
                new
            },
            "",
        ),
        (
            "scope set differs",
            Credential::active(&["repo", "user"]),
            Credential::active(&["repo"]),
            "",
        ),
        (
            "validated repository denied",
            Credential::active(&["repo", "user"]),
            Credential::active(&["repo", "user"]),
            "deny-repo",
        ),
    ];
    for (name, old_cred, new_cred, mode) in cases {
        let server = MockServer::start().await;
        let dir = TempDir::new().unwrap();
        let mut host = HostFile::new(&server, "alice", OLD).with_credential(&old_cred, OLD);
        if mode == "deny-repo" {
            host.validated_repo = Some("alice/demo");
        }
        let file = write_config(dir.path(), &host.render());
        let before = std::fs::read(&file).unwrap();
        mount_metadata(&server, OLD, old_cred.json("alice")).await;
        let username = if mode == "bob" { "bob" } else { "alice" };
        let mut new_info = new_cred.json(username);
        if mode == "reused" {
            new_info["user_id"] = json!(99);
        }
        mount_metadata(&server, NEW, new_info).await;
        if mode == "deny-repo" {
            Mock::given(method("GET"))
                .and(path("/api/v1/repos/alice/demo/starred"))
                .and(header("authorization", format!("Bearer {NEW}")))
                .respond_with(ResponseTemplate::new(403))
                .mount(&server)
                .await;
        }
        let result = ifg(dir.path())
            .args(["auth", "refresh", "--with-token"])
            .write_stdin(NEW)
            .assert()
            .code(4);
        let stderr = String::from_utf8_lossy(&result.get_output().stderr).to_string();
        let stdout = String::from_utf8_lossy(&result.get_output().stdout).to_string();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            before,
            "{name}: config changed"
        );
        assert_eq!(result.get_output().stdout.len(), 0, "{name}: {stdout}");
        assert_no_token(&format!("{stdout}{stderr}"), &[OLD, NEW]);
        match name {
            "account switch" | "reused username" => assert!(
                stderr.contains("refusing to switch accounts"),
                "{name}: {stderr}"
            ),
            "unrestricted widens restricted" => {
                assert!(stderr.contains("repository-restricted"), "{name}: {stderr}")
            }
            "validated repository denied" => {
                assert!(
                    stderr.contains("originally validated repository"),
                    "{name}: {stderr}"
                )
            }
            _ => assert!(
                stderr.contains("does not match") || stderr.contains("scopes"),
                "{name}: {stderr}"
            ),
        }
    }
}

#[tokio::test]
async fn refresh_fails_closed_on_old_config_env_credentials_and_no_input() {
    // Legacy config with no metadata and an old server: cannot verify, no write.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let host = HostFile::new(&server, "alice", OLD);
    let file = write_config(dir.path(), &host.render());
    let before = std::fs::read(&file).unwrap();
    let result = ifg(dir.path())
        .args(["auth", "refresh", "--with-token"])
        .write_stdin(NEW)
        .assert()
        .code(4);
    let stderr = String::from_utf8_lossy(&result.get_output().stderr).to_string();
    assert!(
        stderr.contains("cannot verify the existing credential"),
        "{stderr}"
    );
    assert_eq!(std::fs::read(&file).unwrap(), before);
    let requests = server.received_requests().await.unwrap();
    assert!(
        !requests.iter().any(|request| request
            .headers
            .get("authorization")
            .is_some_and(|value| value.to_str().unwrap_or("").contains(NEW))),
        "new token was sent before old constraints were verified"
    );

    // Environment PAT: refuse before any network or config write.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let host = HostFile::new(&server, "alice", OLD);
    let file = write_config(dir.path(), &host.render());
    let before = std::fs::read(&file).unwrap();
    let out = ifg(dir.path())
        .env("IRONFORGE_PAT", "ifp_env_override")
        .args(["auth", "refresh", "--with-token"])
        .write_stdin(NEW)
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(stderr.contains("IRONFORGE_PAT"), "{stderr}");
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert!(server.received_requests().await.unwrap().is_empty());

    // Non-interactive without --with-token: refuses with exit 2, no hang.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let old_cred = Credential::active(&["repo", "user"]);
    let host = HostFile::new(&server, "alice", OLD).with_credential(&old_cred, OLD);
    let file = write_config(dir.path(), &host.render());
    let before = std::fs::read(&file).unwrap();
    mount_metadata(&server, OLD, old_cred.json("alice")).await;
    let out = ifg(dir.path())
        .args(["--no-input", "auth", "refresh"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(stderr.contains("with-token"), "{stderr}");
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[tokio::test]
async fn refresh_write_failure_leaves_the_old_credential_usable() {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let old_cred = Credential::active(&["repo", "user"]);
    let new_cred = Credential::active(&["repo", "user"]);
    let host = HostFile::new(&server, "alice", OLD).with_credential(&old_cred, OLD);
    let file = write_config(dir.path(), &host.render());
    let before = std::fs::read(&file).unwrap();
    mount_refresh_pair(&server, old_cred.json("alice"), new_cred.json("alice")).await;
    // Make the directory read-only so the atomic config write fails.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    }
    let result = ifg(dir.path())
        .args(["auth", "refresh", "--with-token"])
        .write_stdin(NEW)
        .assert()
        .failure();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let stderr = String::from_utf8_lossy(&result.get_output().stderr).to_string();
    assert!(
        stderr.contains("previous credential was left unchanged"),
        "{stderr}"
    );
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert_no_token(&stderr, &[OLD, NEW]);
    // The old credential still authenticates (metadata call would use OLD).
    let requests = server.received_requests().await.unwrap();
    assert!(requests.iter().any(|request| {
        request
            .headers
            .get("authorization")
            .is_some_and(|value| value.to_str().unwrap_or("") == format!("Bearer {OLD}"))
    }));
}

async fn mount_device_approval(
    server: &MockServer,
    token_response: ResponseTemplate,
    expires_in: u64,
) {
    Mock::given(method("POST"))
        .and(path("/api/v1/oauth/device/code"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_code": "device-secret-value",
            "user_code": "ABCD-2345",
            "verification_uri": "https://untrusted.invalid/device",
            "interval": 1,
            "expires_in": expires_in
        })))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/oauth/token"))
        .respond_with(token_response)
        .mount(server)
        .await;
}

#[tokio::test]
async fn refresh_browser_flow_success_denied_and_timeout_keep_old_on_failure() {
    // Success.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let old_cred = Credential::active(&["repo", "user"]);
    let new_cred = Credential::active(&["repo", "user"]);
    let host = HostFile::new(&server, "alice", OLD).with_credential(&old_cred, OLD);
    write_config(dir.path(), &host.render());
    mount_metadata(&server, OLD, old_cred.json("alice")).await;
    mount_metadata(&server, NEW, new_cred.json("alice")).await;
    mount_device_approval(
        &server,
        ResponseTemplate::new(200).set_body_json(json!({"access_token": NEW})),
        10,
    )
    .await;
    let out = ifg(dir.path())
        .args(["auth", "refresh", "--web", "--no-browser"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("ABCD-2345"), "{stderr}");
    assert!(stderr.contains("/settings/device"), "{stderr}");
    assert!(
        stdout.contains("Refreshed credential for alice"),
        "{stdout}"
    );
    assert_no_token(
        &format!("{stdout}{stderr}"),
        &[OLD, NEW, "device-secret-value"],
    );
    assert_eq!(
        read_config(dir.path())["hosts"][&host_key(&server)]["token"].as_str(),
        Some(NEW)
    );

    // Denied: old config unchanged.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let host = HostFile::new(&server, "alice", OLD).with_credential(&old_cred, OLD);
    let file = write_config(dir.path(), &host.render());
    let before = std::fs::read(&file).unwrap();
    mount_metadata(&server, OLD, old_cred.json("alice")).await;
    mount_device_approval(
        &server,
        ResponseTemplate::new(400).set_body_json(json!({"error": "access_denied"})),
        10,
    )
    .await;
    let out = ifg(dir.path())
        .args(["auth", "refresh", "--web", "--no-browser"])
        .assert()
        .code(4);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(stderr.contains("denied"), "{stderr}");
    assert_eq!(std::fs::read(&file).unwrap(), before);

    // Timeout: pending forever, expires quickly; old config unchanged.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let host = HostFile::new(&server, "alice", OLD).with_credential(&old_cred, OLD);
    let file = write_config(dir.path(), &host.render());
    let before = std::fs::read(&file).unwrap();
    mount_metadata(&server, OLD, old_cred.json("alice")).await;
    mount_device_approval(
        &server,
        ResponseTemplate::new(400).set_body_json(json!({"error": "authorization_pending"})),
        1,
    )
    .await;
    let out = ifg(dir.path())
        .args(["auth", "refresh", "--web", "--no-browser"])
        .assert()
        .code(4);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(stderr.contains("expired"), "{stderr}");
    assert_eq!(std::fs::read(&file).unwrap(), before);

    // Browser flow on a repository-restricted credential issues an unrestricted
    // device token: refused, old credential untouched.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let mut restricted = Credential::active(&["repo:read"]);
    restricted.repos = Some(vec!["alice/demo"]);
    let host = HostFile::new(&server, "alice", OLD).with_credential(&restricted, OLD);
    let file = write_config(dir.path(), &host.render());
    let before = std::fs::read(&file).unwrap();
    mount_metadata(&server, OLD, restricted.json("alice")).await;
    mount_metadata(
        &server,
        NEW,
        Credential::active(&["repo", "user"]).json("alice"),
    )
    .await;
    mount_device_approval(
        &server,
        ResponseTemplate::new(200).set_body_json(json!({"access_token": NEW})),
        10,
    )
    .await;
    let out = ifg(dir.path())
        .args(["auth", "refresh", "--web", "--no-browser"])
        .assert()
        .code(4);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(stderr.contains("scopes"), "{stderr}");
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[tokio::test]
async fn refresh_selects_instance_and_saved_account_without_touching_others() {
    let server1 = MockServer::start().await;
    let server2 = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let cred = Credential::active(&["repo", "user"]);
    let old_bob = "ifp_old_bob_token";
    let new_bob = "ifp_new_bob_token";
    let old_alice = "ifp_old_alice_token";
    let old_carol = "ifp_old_carol_token";
    let new_carol = "ifp_new_carol_token";
    let key1 = host_key(&server1);
    let key2 = host_key(&server2);
    let text = format!(
        "default_host = \"{key1}\"\n\n[hosts.\"{key1}\"]\nurl = \"{}\"\nuser = \"alice\"\ntoken = \"{old_alice}\"\n\n[hosts.\"{key1}\".credential]\n{cred1}\n\n[accounts.\"{key1}\".bob]\nurl = \"{}\"\nuser = \"bob\"\ntoken = \"{old_bob}\"\n\n[accounts.\"{key1}\".bob.credential]\n{cred_bob}\n\n[hosts.\"{key2}\"]\nurl = \"{}\"\nuser = \"carol\"\ntoken = \"{old_carol}\"\n\n[hosts.\"{key2}\".credential]\n{cred2}\n",
        server1.uri(),
        server1.uri(),
        server2.uri(),
        cred1 = credential_toml(&cred, "alice", old_alice),
        cred_bob = credential_toml(&cred, "bob", old_bob),
        cred2 = credential_toml(&cred, "carol", old_carol),
    );
    write_config(dir.path(), &text);
    mount_metadata(&server1, old_bob, cred.json("bob")).await;
    mount_metadata(&server1, new_bob, cred.json("bob")).await;
    mount_metadata(&server2, old_carol, cred.json("carol")).await;
    mount_metadata(&server2, new_carol, cred.json("carol")).await;

    let out = ifg(dir.path())
        .args([
            "--host",
            &key1,
            "auth",
            "refresh",
            "--user",
            "bob",
            "--with-token",
        ])
        .write_stdin(new_bob)
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("Updated saved account 'bob'"), "{stdout}");
    let config = read_config(dir.path());
    assert_eq!(config["hosts"][&key1]["token"].as_str(), Some(old_alice));
    assert_eq!(
        config["accounts"][&key1]["bob"]["token"].as_str(),
        Some(new_bob)
    );
    assert_eq!(config["hosts"][&key2]["token"].as_str(), Some(old_carol));

    // Refresh the second instance, selected by URL; host1 stays untouched.
    ifg(dir.path())
        .args([
            "--host",
            &server2.uri(),
            "auth",
            "refresh",
            "-u",
            "carol",
            "--with-token",
        ])
        .write_stdin(new_carol)
        .assert()
        .success();
    let config = read_config(dir.path());
    assert_eq!(
        config["accounts"][&key1]["bob"]["token"].as_str(),
        Some(new_bob)
    );
    assert_eq!(config["hosts"][&key1]["token"].as_str(), Some(old_alice));
    assert_eq!(config["hosts"][&key2]["token"].as_str(), Some(new_carol));

    // Unknown saved account fails without changes.
    let before = std::fs::read(dir.path().join("hosts.toml")).unwrap();
    let out = ifg(dir.path())
        .args([
            "--host",
            &key1,
            "auth",
            "refresh",
            "--user",
            "nobody",
            "--with-token",
        ])
        .write_stdin(NEW)
        .assert()
        .code(4);
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("unknown saved account"));
    assert_eq!(
        std::fs::read(dir.path().join("hosts.toml")).unwrap(),
        before
    );
}

fn credential_toml(cred: &Credential, username: &str, token: &str) -> String {
    let mut lines = vec![
        format!("kind = \"{}\"", cred.kind),
        "user_id = 1".to_string(),
        format!("username = \"{username}\""),
        "observed_at = \"2026-12-01T00:00:00Z\"".into(),
        format!("token_sha256 = \"{}\"", fingerprint(token)),
    ];
    if let Some(id) = cred.token_id {
        lines.push(format!("token_id = {id}"));
    }
    if let Some(scopes) = &cred.scopes {
        lines.push(format!(
            "scopes = [{}]",
            scopes
                .iter()
                .map(|s| format!("\"{s}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    lines.push("repo_restricted = false".into());
    lines.push("ref_restricted = false".into());
    lines.push("expiry_known = true".into());
    if let Some(expires_at) = &cred.expires_at {
        lines.push(format!("expires_at = \"{expires_at}\""));
    }
    lines.join("\n")
}

impl Credential {
    fn clone_for_new(&self) -> Self {
        let mut copy = Self {
            kind: self.kind,
            state: "active",
            token_id: Some(2),
            scopes: self.scopes.clone(),
            repos: self.repos.clone(),
            refs: self.refs.clone(),
            expires_at: self.expires_at.clone(),
        };
        copy.token_id = Some(2);
        copy
    }
}

fn org_access_body(is_member: bool, role: Option<&str>, can_admin: bool) -> Value {
    json!({
        "organization": {"name": "acme", "visibility": "public"},
        "request": {
            "authorized": true,
            "required_scope": "repo:read",
            "credential": "personal_access_token",
            "scopes": ["repo", "user"],
            "repo_restricted": false,
            "repos": null
        },
        "membership": {"is_member": is_member, "role": role},
        "access": {"can_read_org": true, "can_admin_org": can_admin},
        "repositories": [
            {
                "name": "demo",
                "full_name": "acme/demo",
                "visibility": "public",
                "archived": false,
                "can_read": true,
                "can_write": can_admin,
                "can_admin": can_admin
            }
        ]
    })
}

#[tokio::test]
async fn org_status_reports_request_membership_and_repositories_separately() {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let credential = Credential::active(&["repo", "user"]);
    let host = HostFile::new(&server, "alice", OLD).with_credential(&credential, OLD);
    write_config(dir.path(), &host.render());
    mount_metadata(&server, OLD, credential.json("alice")).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/acme/access"))
        .and(header("authorization", format!("Bearer {OLD}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(org_access_body(
            true,
            Some("owner"),
            true,
        )))
        .mount(&server)
        .await;

    let out = ifg(dir.path())
        .args(["-vv", "auth", "status", "--org", "acme", "--json"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert_no_token(&format!("{stdout}{stderr}"), &[OLD]);
    let value: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(value["host"], host_key(&server));
    assert_eq!(value["org"], "acme");
    assert_eq!(value["status"], "ok");
    assert_eq!(value["request_authorized"], true);
    assert_eq!(value["credential"]["kind"], "personal_access_token");
    assert_eq!(value["credential"]["scopes"], json!(["repo", "user"]));
    assert_eq!(value["organization"]["name"], "acme");
    assert_eq!(value["request"]["required_scope"], "repo:read");
    assert_eq!(value["membership"]["is_member"], true);
    assert_eq!(value["membership"]["role"], "owner");
    assert_eq!(value["access"]["can_admin_org"], true);
    assert_eq!(value["repositories"][0]["full_name"], "acme/demo");
    assert_eq!(value["repositories"][0]["can_write"], true);
    assert!(value["diagnosis"].to_string().contains("per repository"));

    let text = ifg(dir.path())
        .args(["auth", "status", "--org", "acme"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&text.get_output().stdout).to_string();
    let stderr = String::from_utf8_lossy(&text.get_output().stderr).to_string();
    assert!(stdout.contains("status: ok"), "{stdout}");
    assert!(stdout.contains("membership: member (owner)"), "{stdout}");
    assert!(stdout.contains("acme/demo [read/write/admin]"), "{stdout}");
    assert!(stdout.contains("diagnosis:"), "{stdout}");
    assert_no_token(&format!("{stdout}{stderr}"), &[OLD]);
}

#[tokio::test]
async fn org_status_explains_scope_restriction_and_rejected_credentials() {
    // Repository-restricted token: 403 from the PAT layer, explained from metadata.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let mut restricted = Credential::active(&["repo:read"]);
    restricted.repos = Some(vec!["alice/demo"]);
    let host = HostFile::new(&server, "alice", OLD).with_credential(&restricted, OLD);
    write_config(dir.path(), &host.render());
    mount_metadata(&server, OLD, restricted.json("alice")).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/acme/access"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let out = ifg(dir.path())
        .args(["auth", "status", "--org", "acme", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["status"], "denied");
    assert_eq!(value["request_authorized"], false);
    assert_eq!(value["membership"], Value::Null);
    assert_eq!(value["repositories"], Value::Null);
    let diagnosis = value["diagnosis"].to_string();
    assert!(diagnosis.contains("limited to repositories"), "{diagnosis}");
    assert!(diagnosis.contains("alice/demo"), "{diagnosis}");

    // User-only token lacks repo:read.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let user_only = Credential::active(&["user"]);
    let host = HostFile::new(&server, "alice", OLD).with_credential(&user_only, OLD);
    write_config(dir.path(), &host.render());
    mount_metadata(&server, OLD, user_only.json("alice")).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/acme/access"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let out = ifg(dir.path())
        .args(["auth", "status", "--org", "acme", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["status"], "denied");
    assert!(value["diagnosis"]
        .to_string()
        .contains("do not grant repo:read"));

    // Expired credential: access returns 401; reported as rejected with state.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let mut expired = Credential::active(&["repo", "user"]);
    expired.state = "expired";
    expired.expires_at = Some(rfc3339_at(-60));
    let host = HostFile::new(&server, "alice", OLD).with_credential(&expired, OLD);
    write_config(dir.path(), &host.render());
    mount_metadata(&server, OLD, expired.json("alice")).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/acme/access"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let out = ifg(dir.path())
        .args(["auth", "status", "--org", "acme", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["status"], "rejected");
    assert_eq!(value["request_authorized"], false);
    assert_eq!(value["credential"]["state"], "expired");
}

#[tokio::test]
async fn org_status_handles_old_servers_and_hidden_organizations() {
    // Old server: access route missing, organization profile readable.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let host = HostFile::new(&server, "alice", OLD);
    write_config(dir.path(), &host.render());
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/acme"))
        .and(header("authorization", format!("Bearer {OLD}")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"name": "acme", "visibility": "public"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/acme/access"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let out = ifg(dir.path())
        .args(["auth", "status", "--org", "acme", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["status"], "unsupported");
    assert_eq!(value["request_authorized"], true);
    assert_eq!(value["organization"]["name"], "acme");
    assert_eq!(value["membership"], Value::Null);
    assert_eq!(value["repositories"], Value::Null);
    let diagnosis = value["diagnosis"].to_string();
    assert!(diagnosis.contains("older IronForge"), "{diagnosis}");
    assert!(diagnosis.contains("unknown"), "{diagnosis}");

    // Old server where the organization is missing/hidden too.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let host = HostFile::new(&server, "alice", OLD);
    write_config(dir.path(), &host.render());
    for route in ["/api/v1/orgs/acme/access", "/api/v1/orgs/acme"] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
    }
    let out = ifg(dir.path())
        .args(["auth", "status", "--org", "acme", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["status"], "not_found");
    assert_eq!(value["request_authorized"], true);
    assert_eq!(value["organization"], Value::Null);
    assert!(value["diagnosis"]
        .to_string()
        .contains("missing or private"));

    // New server (metadata route present): 404 means missing or hidden org.
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let credential = Credential::active(&["repo", "user"]);
    let host = HostFile::new(&server, "alice", OLD).with_credential(&credential, OLD);
    write_config(dir.path(), &host.render());
    mount_metadata(&server, OLD, credential.json("alice")).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/private-org/access"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let out = ifg(dir.path())
        .args(["auth", "status", "--org", "private-org", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["status"], "not_found");
    assert_eq!(value["request_authorized"], true);
    assert_eq!(value["organization"], Value::Null);
    assert!(value["diagnosis"].to_string().contains("not visible"));
}

#[tokio::test]
async fn org_status_handles_offline_hosts_and_host_selection() {
    let dir = TempDir::new().unwrap();
    let text = format!(
        "[hosts.\"127.0.0.1:9\"]\nurl = \"http://127.0.0.1:9\"\nuser = \"alice\"\ntoken = \"{OLD}\"\n"
    );
    write_config(dir.path(), &text);
    let out = ifg(dir.path())
        .args(["auth", "status", "--org", "acme", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["status"], "unreachable");
    assert_eq!(value["request_authorized"], Value::Null);
    assert_eq!(value["credential"]["state"], "unreachable");

    // No token for the selected host: auth error (exit 4).
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let key = host_key(&server);
    write_config(
        dir.path(),
        &format!(
            "[hosts.\"{key}\"]\nurl = \"{}\"\nuser = \"alice\"\n",
            server.uri()
        ),
    );
    let out = ifg(dir.path())
        .args(["auth", "status", "--org", "acme", "--json"])
        .assert()
        .code(4);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(stderr.contains("no token"), "{stderr}");

    // Several hosts without --host: usage error; --host selects the second.
    let server1 = MockServer::start().await;
    let server2 = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let key1 = host_key(&server1);
    let key2 = host_key(&server2);
    let credential = Credential::active(&["repo", "user"]);
    let text = format!(
        "[hosts.\"{key1}\"]\nurl = \"{}\"\nuser = \"alice\"\ntoken = \"{OLD}\"\n\n[hosts.\"{key2}\"]\nurl = \"{}\"\nuser = \"bob\"\ntoken = \"ifp_bob_token\"\n",
        server1.uri(),
        server2.uri()
    );
    write_config(dir.path(), &text);
    let out = ifg(dir.path())
        .args(["auth", "status", "--org", "acme", "--json"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(stderr.contains("--host"), "{stderr}");

    mount_metadata(&server2, "ifp_bob_token", credential.json("bob")).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/orgs/acme/access"))
        .and(header("authorization", "Bearer ifp_bob_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(org_access_body(false, None, false)))
        .mount(&server2)
        .await;
    let out = ifg(dir.path())
        .args(["--host", &key2, "auth", "status", "--org", "acme", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["status"], "ok");
    assert_eq!(value["host"], key2);
    assert_eq!(value["membership"]["is_member"], false);
    assert!(server1.received_requests().await.unwrap().is_empty());
}
