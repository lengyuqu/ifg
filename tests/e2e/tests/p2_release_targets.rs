//! Real release target and cleanup acceptance against an isolated IronForge.
//! Requires IFG_E2E_URL, IFG_E2E_BUILD_COMMIT, and CARGO_BIN_EXE_ifg.

use assert_cmd::Command as Ifg;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::TempDir;

struct Harness {
    root: TempDir,
    url: String,
    repo: String,
    pat: String,
    binary: PathBuf,
    client: Client,
}

fn client(url: &str, token: Option<&str>) -> Client {
    let mut builder = Client::builder(url).timeout(Duration::from_secs(20));
    if let Some(token) = token {
        builder = builder.token(Secret::new(token));
    }
    builder.build().unwrap()
}

impl Harness {
    async fn new() -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("explicit isolated server required");
        assert!(url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|port| port.parse::<u16>().ok())
            .is_some_and(|port| port != 0));
        assert!(
            std::env::var_os("IFG_E2E_PAT").is_none(),
            "clear IFG_E2E_PAT"
        );
        let binary =
            PathBuf::from(std::env::var_os("CARGO_BIN_EXE_ifg").expect("built ifg required"));
        assert!(binary.is_absolute() && binary.is_file());
        let expected = std::env::var("IFG_E2E_BUILD_COMMIT").expect("clean server commit required");
        assert!(expected.len() == 40 && expected.bytes().all(|byte| byte.is_ascii_hexdigit()));

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let user = format!("refs-{}", stamp % 100_000_000_000);
        let anon = client(&url, None);
        let registration: Value = anon
            .send(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username":user, "email":format!("{user}@example.invalid"),
                    "password":format!("Fixture-9!{stamp}"),
                })),
            )
            .await
            .expect("register temporary user");
        let session = client(&url, registration["token"].as_str());
        let build = session.capabilities().await.unwrap();
        assert_eq!(build["build_commit"], expected);
        assert_eq!(build["build_dirty"], false);
        eprintln!("isolated server build_commit={expected} build_dirty=false");
        let token: Value = session
            .send(
                Method::POST,
                "users/tokens",
                Some(&json!({
                    "name":"release-target-e2e", "scopes":"repo,user",
                })),
            )
            .await
            .unwrap();
        let pat = token["token"].as_str().unwrap().to_owned();
        let root = TempDir::new().unwrap();
        let harness = Self {
            root,
            repo: format!("{user}/release-refs"),
            pat: pat.clone(),
            binary,
            client: client(&url, Some(&pat)),
            url,
        };
        harness
            .ifg()
            .args(["repo", "create", "release-refs", "--private"])
            .assert()
            .success();
        harness.git(&["init", "-b", "main"]);
        harness.git(&[
            "remote",
            "add",
            "origin",
            &format!("{}/git/{}.git", harness.url, harness.repo),
        ]);
        harness
    }

    fn ifg(&self) -> Ifg {
        let mut command = Ifg::new(&self.binary);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", &self.pat)
            .env("XDG_CONFIG_HOME", self.root.path().join("config"))
            .current_dir(self.root.path())
            .args(["--no-input", "--no-color"])
            .timeout(Duration::from_secs(60));
        command
    }

    fn release(&self) -> Ifg {
        let mut command = self.ifg();
        command.args(["-R", &self.repo, "release"]);
        command
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.release().args(args).arg("--json").assert().success();
        serde_json::from_slice(&output.get_output().stdout).unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .env_clear()
            .args(args)
            .current_dir(self.root.path())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "ifg-e2e")
            .env("GIT_COMMITTER_NAME", "ifg-e2e")
            .env("GIT_AUTHOR_EMAIL", "ifg@example.invalid")
            .env("GIT_COMMITTER_EMAIL", "ifg@example.invalid")
            .env("GIT_CONFIG_COUNT", "1")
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
            String::from_utf8_lossy(&output.stderr).replace(&self.pat, "[redacted]")
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn commit(&self, message: &str) -> String {
        self.git(&["commit", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn tag(&self, name: &str, commit: &str, annotated: bool) -> String {
        let mut args = vec!["tag"];
        if annotated {
            args.extend(["-a", "-m", "temporary annotated tag"]);
        }
        args.extend([name, commit]);
        self.git(&args);
        self.git(&["push", "origin", &format!("refs/tags/{name}")]);
        self.read_tag(name)
    }

    fn read_tag(&self, name: &str) -> String {
        self.git(&[
            "ls-remote",
            "--refs",
            "origin",
            &format!("refs/tags/{name}"),
        ])
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_owned()
    }

    fn create(&self, tag: &str, commit: &str, draft: bool) -> i64 {
        let mut args = vec!["create", tag, "--target", commit];
        if draft {
            args.push("--draft");
        }
        self.json(&args)["id"].as_i64().unwrap()
    }
}

#[tokio::test]
#[ignore = "requires a disposable IronForge built from the release-targets branch"]
async fn edit_target_pins_commits_and_preserves_the_real_annotated_tag() {
    let h = Harness::new().await;
    let first = h.commit("first");
    let second = h.commit("second");
    h.git(&["push", "origin", "main"]);
    h.git(&["push", "origin", "HEAD:refs/heads/next"]);
    h.create("draft", &first, true);

    let edited = h.json(&[
        "edit",
        "draft",
        "--target",
        "refs/heads/next",
        "--title",
        "Draft for next",
    ]);
    assert_eq!(edited["target_commitish"], second);
    assert_eq!(edited["title"], "Draft for next");
    assert!(h.read_tag("draft").is_empty());

    let release = h.create("historical", &second, true);
    let annotation = h.tag("historical", &first, true);
    assert_ne!(annotation, first);
    h.release()
        .args([
            "edit",
            "historical",
            "--target",
            &second,
            "--title",
            "must not write",
        ])
        .assert()
        .code(1);
    assert_eq!(h.json(&["view", "historical"])["title"], "historical");

    let edited = h.json(&[
        "edit",
        "historical",
        "--target",
        &first,
        "--draft=false",
        "--latest",
    ]);
    assert_eq!(edited["target_commitish"], first);
    assert_eq!(edited["is_latest"], true);
    assert_eq!(edited["id"], release);
    assert_eq!(h.read_tag("historical"), annotation);
    let peeled = h.git(&["ls-remote", "origin", "refs/tags/historical^{}"]);
    assert_eq!(peeled.split_whitespace().next(), Some(first.as_str()));

    h.release()
        .args(["edit", "historical", "--target", "main"])
        .assert()
        .code(1);
    assert_eq!(h.json(&["view", "historical"])["target_commitish"], first);
}

#[tokio::test]
#[ignore = "requires a disposable IronForge built from the release-targets branch"]
async fn cleanup_only_deletes_the_expected_tag_and_default_delete_retains_it() {
    let h = Harness::new().await;
    let first = h.commit("first");
    let second = h.commit("second");
    h.git(&["push", "origin", "main"]);
    let annotation = h.tag("ann", &first, true);
    h.create("ann", &first, false);
    h.release()
        .args(["delete", "ann", "--cleanup-tag"])
        .assert()
        .code(2);
    assert_eq!(h.read_tag("ann"), annotation);
    let removed = h.json(&["delete", "ann", "--cleanup-tag", "--yes"]);
    assert_eq!(removed["release_deleted"], true);
    assert_eq!(removed["tag_status"], "deleted");
    assert_eq!(removed["expected_tag_object_sha"], annotation);
    assert!(h.read_tag("ann").is_empty());

    assert_eq!(h.tag("light", &first, false), first);
    h.create("light", &first, false);
    assert_eq!(
        h.json(&["delete", "light", "--cleanup-tag", "--yes"])["tag_status"],
        "deleted"
    );
    assert!(h.read_tag("light").is_empty());

    let kept = h.tag("kept", &first, false);
    h.create("kept", &first, false);
    assert_eq!(
        h.json(&["delete", "kept", "--yes"])["tag_status"],
        "retained"
    );
    assert_eq!(h.read_tag("kept"), kept);

    h.create("absent", &second, true);
    assert_eq!(
        h.json(&["delete", "absent", "--cleanup-tag", "--yes"])["tag_status"],
        "absent"
    );

    let id = h.create("race", &second, false);
    let (owner, repo) = h.repo.split_once('/').unwrap();
    let releases = h.client.releases(owner, repo);
    let expected = releases.preview_cleanup_raw(id).await.unwrap();
    let new_object = h.tag("race", &second, true);
    let error = releases
        .delete_and_cleanup_raw(id, &expected)
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(409));
    assert_eq!(releases.get(id).await.unwrap().id, id);
    assert_eq!(h.read_tag("race"), new_object);
}
