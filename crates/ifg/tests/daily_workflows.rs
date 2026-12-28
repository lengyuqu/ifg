//! Isolated profiles, real Git repositories and mock IronForge endpoints.
use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{header, method, path, query_param},
    Mock, MockServer, ResponseTemplate,
};

fn cli(tmp: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(tmp.path())
        .env("IRONFORGE_CONFIG_DIR", tmp.path().join("cfg"))
        .env("GIT_CONFIG_GLOBAL", tmp.path().join("gitconfig"))
        .env_remove("IRONFORGE_PAT")
        .env_remove("IRONFORGE_URL")
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY");
    cmd
}

fn git(tmp: &TempDir, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(tmp.path())
        .args(args)
        .env("GIT_CONFIG_GLOBAL", tmp.path().join("gitconfig"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[tokio::test]
async fn saved_accounts_switch_and_git_uses_the_active_identity() {
    let tmp = TempDir::new().unwrap();
    let server = MockServer::start().await;
    for user in ["alice", "bob"] {
        Mock::given(method("GET"))
            .and(path("/api/v1/users/me"))
            .and(header("Authorization", format!("Bearer fake-{user}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1,"username":user})))
            .mount(&server)
            .await;
        cli(&tmp)
            .args(["auth", "login", "--with-token", "--host", &server.uri()])
            .write_stdin(format!("fake-{user}"))
            .assert()
            .success();
    }
    cli(&tmp)
        .args(["auth", "switch", "--user", "alice"])
        .assert()
        .success();
    cli(&tmp)
        .args(["auth", "token"])
        .assert()
        .stdout("fake-alice\n")
        .success();
    cli(&tmp)
        .args(["auth", "switch", "-u", "missing"])
        .assert()
        .failure();
    for _ in 0..2 {
        cli(&tmp).args(["auth", "setup-git"]).assert().success();
    }
    let cfg = std::fs::read_to_string(tmp.path().join("gitconfig")).unwrap();
    let helper = if cfg!(windows) {
        "!ifg.exe auth git-credential"
    } else {
        "!ifg auth git-credential"
    };
    assert_eq!(cfg.matches(helper).count(), 1);
    assert!(!cfg.contains("fake-"));
    let result = cli(&tmp)
        .args(["auth", "git-credential", "get"])
        .write_stdin(format!("protocol=http\nhost={}\n\n", server.address()))
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&result.get_output().stdout)
        .contains("username=alice\npassword=fake-alice"));
    cli(&tmp)
        .args(["config", "set", "git_protocol", "ssh"])
        .assert()
        .success();
    cli(&tmp)
        .args(["config", "get", "git_protocol"])
        .assert()
        .stdout("ssh\n")
        .success();
    cli(&tmp)
        .args(["config", "get", "token"])
        .assert()
        .failure();
    cli(&tmp).args(["auth", "logout"]).assert().success();
    cli(&tmp)
        .args(["auth", "token"])
        .assert()
        .stdout("fake-bob\n")
        .success();
}

#[tokio::test]
async fn legacy_run_alias_is_preserved_until_it_conflicts_and_can_be_migrated() {
    let tmp = TempDir::new().unwrap();
    let server = MockServer::start().await;
    let url = server.uri();
    let config = tmp.path().join("cfg");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("hosts.toml"),
        "[aliases]\nrun = \"browse --no-browser --pr\"\n",
    )
    .unwrap();
    // Strict gh migration diagnostics must not override the legacy alias
    // guard, even with global options before or between the command words.
    cli(&tmp)
        .args(["--strict-gh", "-R", "a/demo", "--host", &url, "run", "17"])
        .assert()
        .success()
        .stdout(format!("{url}/a/demo/pulls/17\n"));
    let legacy = cli(&tmp)
        .args(["--host", &url, "run", "17", "-R", "a/demo"])
        .assert()
        .success()
        .stdout(format!("{url}/a/demo/pulls/17\n"));
    let warning = String::from_utf8_lossy(&legacy.get_output().stderr);
    assert!(warning.contains("alias delete run"), "{warning}");

    // Subcommand words can also be old alias arguments. Refuse before
    // either the alias or the new built-in has a chance to run.
    for args in [
        vec!["--host", &url, "-vR", "a/demo", "run", "cancel", "17"],
        vec![
            "--strict-gh",
            "run",
            "--host",
            &url,
            "--json",
            "-R",
            "a/demo",
            "delete",
            "17",
            "--yes",
        ],
        vec![
            "run", "--host", &url, "-R", "a/demo", "delete", "17", "--yes", "--json",
        ],
        vec!["--host", &url, "run", "ls", "--repo=a/demo"],
    ] {
        let conflict = cli(&tmp).args(&args).assert().code(2);
        assert!(conflict.get_output().stdout.is_empty());
        let error = String::from_utf8_lossy(&conflict.get_output().stderr);
        assert!(error.contains("matches both"), "{args:?}: {error}");
        assert!(error.contains("alias set <new-name>"), "{error}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    cli(&tmp).args(["run", "--help"]).assert().success();
    cli(&tmp)
        .args(["alias", "set", "run", "version"])
        .assert()
        .code(2);
    cli(&tmp)
        .args(["alias", "set", "old-run", "browse --no-browser --pr"])
        .assert()
        .success();
    cli(&tmp)
        .args(["alias", "delete", "run"])
        .assert()
        .success();
    cli(&tmp)
        .args(["--host", &url, "-R", "a/demo", "old-run", "17"])
        .assert()
        .success()
        .stdout(format!("{url}/a/demo/pulls/17\n"));
    for (args, hint) in [
        (vec!["run", "list", "--json", "id,status"], "--fields"),
        (vec!["run", "view", "17", "-q", ".status"], "--jq"),
        (
            vec![
                "issue",
                "view",
                &format!("{url}/a/demo/issues/7"),
                "-q",
                ".number",
            ],
            "--jq",
        ),
    ] {
        let rejected = cli(&tmp)
            .args(["--strict-gh", "--host", &url])
            .args(&args)
            .assert()
            .code(2);
        assert!(rejected.get_output().stdout.is_empty());
        let stderr = String::from_utf8_lossy(&rejected.get_output().stderr);
        assert!(stderr.contains(hint), "{args:?}: {stderr}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    let invalid = cli(&tmp).args(["run", "delete"]).assert().code(2);
    assert!(String::from_utf8_lossy(&invalid.get_output().stderr).contains("<ID>"));
}

#[test]
fn aliases_preserve_arguments_and_cannot_shadow_commands() {
    let tmp = TempDir::new().unwrap();
    git(&tmp, &["init", "-b", "main"]);
    let url = "https://forge.test";
    cli(&tmp)
        .args(["--host", url, "repo", "set-default", "a/demo"])
        .assert()
        .success();
    cli(&tmp)
        .args(["alias", "set", "go", "browse --no-browser --pr"])
        .assert()
        .success();
    cli(&tmp)
        .args(["--host", url, "go", "17"])
        .assert()
        .stdout("https://forge.test/a/demo/pulls/17\n")
        .success();
    for args in [
        ["alias", "set", "auth", "pr view"],
        ["alias", "set", "sh", "!echo x"],
    ] {
        cli(&tmp).args(args).assert().failure();
    }
    cli(&tmp).args(["alias", "delete", "go"]).assert().success();
    cli(&tmp).args(["go", "17"]).assert().code(2);
    cli(&tmp)
        .args(["repo", "set-default", "--unset"])
        .assert()
        .success();
    cli(&tmp)
        .args(["repo", "set-default", "--view"])
        .assert()
        .code(8);
}

#[tokio::test]
async fn browser_grant_never_prints_or_saves_the_device_secret() {
    let tmp = TempDir::new().unwrap();
    let server = MockServer::start().await;
    for (route, body) in [
        (
            "oauth/device/code",
            json!({"user_code":"ABCD-2345","device_code":"test-device-private","interval":1,"expires_in":10,"verification_uri":"https://wrong.invalid/"}),
        ),
        ("oauth/token", json!({"access_token":"test-issued"})),
    ] {
        Mock::given(method("POST"))
            .and(path(format!("/api/v1/{route}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .and(header("Authorization", "Bearer test-issued"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1,"username":"alice"})))
        .mount(&server)
        .await;
    cli(&tmp)
        .args([
            "--host",
            &server.uri(),
            "--no-input",
            "auth",
            "login",
            "--web",
        ])
        .assert()
        .code(2);
    let result = cli(&tmp)
        .args([
            "--host",
            &server.uri(),
            "auth",
            "login",
            "--web",
            "--no-browser",
        ])
        .assert()
        .success();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&result.get_output().stdout),
        String::from_utf8_lossy(&result.get_output().stderr)
    );
    assert!(text.contains("ABCD-2345") && text.contains("/settings/device"));
    for secret in ["test-device-private", "test-issued", "wrong.invalid"] {
        assert!(!text.contains(secret));
    }
    assert!(!std::fs::read_to_string(tmp.path().join("cfg/hosts.toml"))
        .unwrap()
        .contains("test-device-private"));
}

fn pull(n: i64) -> Value {
    json!({"id":n,"number":n,"repo_id":1,"head_sha":"a".repeat(40),"head_branch":"feature","base_branch":"main","state":"open","title":"Add tests","is_draft":false,"author_id":3,"labels":"[\"bug\"]"})
}

#[tokio::test]
async fn filters_apply_before_limit_and_ambiguous_merge_is_refused() {
    let tmp = TempDir::new().unwrap();
    let server = MockServer::start().await;
    git(&tmp, &["init", "-b", "feature"]);
    git(
        &tmp,
        &[
            "remote",
            "add",
            "origin",
            &format!("{}/git/a/r.git", server.uri()),
        ],
    );
    let mut other = pull(1);
    other["base_branch"] = json!("next");
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/a/r/pulls"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([other, pull(2)])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":3,"username":"alice"})))
        .mount(&server)
        .await;
    let out = cli(&tmp)
        .env("IRONFORGE_URL", server.uri())
        .args([
            "pr",
            "list",
            "-A",
            "@me",
            "--base",
            "main",
            "--draft=false",
            "--search",
            "TEST",
            "--head",
            "feature",
            "-l",
            "bug",
            "--limit",
            "1",
            "--json",
        ])
        .assert()
        .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap(),
        json!([pull(2)])
    );
    cli(&tmp)
        .env("IRONFORGE_URL", server.uri())
        .args(["pr", "merge"])
        .assert()
        .code(2);
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.method == "GET"));
}

#[tokio::test]
async fn cleanup_is_pinned_to_head_and_never_runs_on_failed_merge() {
    for success in [true, false] {
        let tmp = TempDir::new().unwrap();
        let server = MockServer::start().await;
        let sha = "a".repeat(40);
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/a/r/pulls/1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(pull(1)))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/repos/a/r/pulls/1/merge"))
            .and(wiremock::matchers::body_partial_json(
                json!({"expected_head_sha":sha}),
            ))
            .respond_with(
                ResponseTemplate::new(if success { 200 } else { 409 })
                    .set_body_json(json!({"merge_commit_sha":sha})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/api/v1/repos/a/r/branches/feature"))
            .and(query_param("expected_sha", &sha))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"sha":sha})))
            .expect(u64::from(success))
            .mount(&server)
            .await;
        cli(&tmp)
            .env("IRONFORGE_URL", server.uri())
            .env("IRONFORGE_PAT", "fake")
            .args(["-R", "a/r", "pr", "merge", "1", "--delete-branch", "--json"])
            .assert()
            .code(if success { 0 } else { 1 });
    }
}

#[test]
fn browse_repository_pages_and_blame_preserve_the_selected_host() {
    let home = TempDir::new().unwrap();
    let base = [
        "--host",
        "https://forge.example.test",
        "-R",
        "alice/demo",
        "browse",
        "--no-browser",
    ];
    for (flag, route) in [
        ("--settings", "settings"),
        ("--wiki", "wiki"),
        ("--actions", "pipelines"),
    ] {
        cli(&home)
            .args(base)
            .arg(flag)
            .assert()
            .success()
            .stdout(format!("https://forge.example.test/alice/demo/{route}\n"));
        cli(&home)
            .args(base)
            .args([flag, "--ref", "feature"])
            .assert()
            .code(2);
        cli(&home)
            .args(base)
            .args([flag, "--pr", "1"])
            .assert()
            .code(2);
    }
    cli(&home)
        .args(base)
        .args(["--file", "src/a b.rs", "--ref", "feature/a", "--blame"])
        .assert()
        .success()
        .stdout(
            "https://forge.example.test/alice/demo/blob/src/a%20b.rs?ref=feature%2Fa&blame=1\n",
        );
    cli(&home).args(base).arg("--blame").assert().code(2);
    cli(&home)
        .args(base)
        .args(["--blame", "--file", "file.txt", "--lines", "2"])
        .assert()
        .code(2);
}
