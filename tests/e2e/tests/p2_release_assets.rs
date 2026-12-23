//! P2 C group real E2E against a disposable IronForge instance:
//! stable vs newer pre-release, private drafts, tags with slashes, exact tag
//! lookup, verified downloads, source archives tied to the target commit,
//! downloaded bytes matching Git content, tamper detection and idempotent
//! retries. Run: cargo test -p ifg-e2e --test p2_release_assets --locked -- --ignored

use std::process::Command as StdCommand;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use assert_cmd::Command as IfgCommand;
use ifg_client::{Client, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

fn e2e_url() -> String {
    std::env::var("IFG_E2E_URL").unwrap_or_else(|_| "http://localhost:8080".into())
}

fn run_id() -> String {
    format!(
        "rel-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    )
}

fn anonymous() -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p2-release-e2e")
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

fn pat_client(pat: &str) -> Client {
    Client::builder(e2e_url())
        .user_agent("ifg-p2-release-e2e")
        .token(Secret::new(pat))
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

struct Harness {
    _home: TempDir,
    home_path: std::path::PathBuf,
    user: String,
    pat: String,
}

impl Harness {
    fn ifg(&self) -> IfgCommand {
        let mut ifg = IfgCommand::cargo_bin("ifg").unwrap();
        ifg.env("XDG_CONFIG_HOME", &self.home_path)
            .env("IRONFORGE_URL", e2e_url())
            .env("IRONFORGE_PAT", &self.pat)
            .env_remove("IFG_NO_INPUT")
            .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
            .timeout(Duration::from_secs(90));
        ifg
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let output = self.ifg().args(args).assert().success();
        String::from_utf8(output.get_output().stdout.clone()).expect("utf-8 stdout")
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run_ok(args)).expect("JSON stdout")
    }

    fn git(&self, dir: &std::path::Path, args: &[&str]) -> String {
        let output = StdCommand::new("git")
            .args(args)
            .current_dir(dir)
            .envs([
                ("GIT_AUTHOR_NAME", "ifg-e2e"),
                ("GIT_AUTHOR_EMAIL", "ifg-e2e@ifg.invalid"),
                ("GIT_COMMITTER_NAME", "ifg-e2e"),
                ("GIT_COMMITTER_EMAIL", "ifg-e2e@ifg.invalid"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_CONFIG_COUNT", "1"),
            ])
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}/git/.extraHeader", e2e_url().trim_end_matches('/')),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.pat),
            )
            .output()
            .expect("git is installed");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }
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
            let me = pat_client(&pat).users().me().await.expect("IFG_E2E_PAT");
            return (me.username, pat);
        }
    }
    let id = run_id();
    let username = format!("{id}-user");
    let password = "Zq7!Pass-release-e2e";
    let registered: Value = serde_json::from_slice(
        &client
            .raw(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username": username,
                    "email": format!("{username}@ifg.invalid"),
                    "password": password
                })),
            )
            .await
            .expect("register"),
    )
    .unwrap();
    let jwt = registered["token"]
        .as_str()
        .expect("register token")
        .to_string();
    let created: Value = serde_json::from_slice(
        &pat_client(&jwt)
            .raw(
                Method::POST,
                "users/tokens",
                Some(&json!({"name": format!("{id}-pat"), "scopes": "repo,user"})),
            )
            .await
            .expect("create PAT"),
    )
    .unwrap();
    let pat = created["token"].as_str().expect("PAT").to_string();
    (username, pat)
}

async fn harness() -> Harness {
    let (user, pat) = bootstrap().await;
    let home = TempDir::new().unwrap();
    Harness {
        home_path: home.path().to_path_buf(),
        _home: home,
        user,
        pat,
    }
}

async fn register_outsider() -> (String, String) {
    let id = run_id();
    let username = format!("{id}-out");
    let client = anonymous();
    let registered: Value = serde_json::from_slice(
        &client
            .raw(
                Method::POST,
                "users/register",
                Some(&json!({
                    "username": username,
                    "email": format!("{username}@ifg.invalid"),
                    "password": "Zq7!Pass-outsider"
                })),
            )
            .await
            .expect("register outsider"),
    )
    .unwrap();
    let jwt = registered["token"].as_str().unwrap().to_string();
    let created: Value = serde_json::from_slice(
        &pat_client(&jwt)
            .raw(
                Method::POST,
                "users/tokens",
                Some(&json!({"name": format!("{id}-pat"), "scopes": "repo,user"})),
            )
            .await
            .expect("outsider PAT"),
    )
    .unwrap();
    (username, created["token"].as_str().unwrap().to_string())
}

fn write_file(path: &std::path::Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

#[tokio::test]
#[ignore = "needs a disposable IronForge (scripts/e2e-docker.sh --release-assets)"]
async fn release_assets_latest_stable_download_verify_and_idempotent_retry() {
    let h = harness().await;
    let id = run_id();
    let name = format!("{id}-repo");
    let repo = format!("{}/{}", h.user, name);
    h.run_ok(&["repo", "create", &name, "--init"]);

    // Prepare a clone and push commits + annotated tags (one with a slash).
    let work = TempDir::new().unwrap();
    let remote = format!("{}/git/{repo}.git", e2e_url().trim_end_matches('/'));
    h.git(work.path(), &["clone", &remote, "clone"]);
    let clone = work.path().join("clone");
    write_file(&clone.join("app.txt"), b"stable content\n");
    write_file(&clone.join("empty.txt"), b"");
    h.git(&clone, &["add", "-A"]);
    h.git(&clone, &["commit", "-m", "stable A"]);
    let sha_a = h.git(&clone, &["rev-parse", "HEAD"]);
    h.git(&clone, &["tag", "-a", "train/v1", "-m", "Stable v1 notes"]);
    h.git(&clone, &["push", "origin", "main"]);
    h.git(&clone, &["push", "origin", "refs/tags/train/v1"]);

    write_file(&clone.join("preview.txt"), b"preview content\n");
    h.git(&clone, &["add", "-A"]);
    h.git(&clone, &["commit", "-m", "preview B"]);
    let sha_b = h.git(&clone, &["rev-parse", "HEAD"]);
    h.git(&clone, &["tag", "-a", "train/v2-rc", "-m", "RC v2 notes"]);
    h.git(
        &clone,
        &["tag", "-a", "train/notes", "-m", "Annotated notes body"],
    );
    h.git(&clone, &["push", "origin", "main"]);
    h.git(
        &clone,
        &[
            "push",
            "origin",
            "refs/tags/train/v2-rc",
            "refs/tags/train/notes",
        ],
    );

    let assets = TempDir::new().unwrap();
    let app_asset = assets.path().join("app.txt");
    let empty_asset = assets.path().join("empty.bin");
    write_file(&app_asset, b"stable content\n");
    write_file(&empty_asset, b"");
    let rc_asset = assets.path().join("rc.txt");
    write_file(&rc_asset, b"preview content\n");

    // main has moved to sha_b. Verify and publish the annotated tag at sha_a
    // without an explicit --target, then check its archive and manifest below.
    let stable = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "create",
        "train/v1",
        "-t",
        "Stable v1",
        "-n",
        "Stable notes",
        "--verify-tag",
        app_asset.to_str().unwrap(),
        empty_asset.to_str().unwrap(),
    ]);
    assert_eq!(stable["tag_name"], "train/v1");
    assert_eq!(stable["target_commitish"], sha_a);
    assert_eq!(stable["assets"].as_array().unwrap().len(), 2);

    let prerelease = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "create",
        "train/v2-rc",
        "-n",
        "RC notes",
        "--target",
        &sha_b,
        "--prerelease",
        "--verify-tag",
        rc_asset.to_str().unwrap(),
    ]);
    assert_eq!(prerelease["is_prerelease"], true);
    assert_eq!(prerelease["target_commitish"], sha_b);

    let draft = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "create",
        "train/draft",
        "-n",
        "Draft notes",
        "--target",
        &sha_b,
        "--draft",
    ]);
    assert_eq!(draft["is_draft"], true);

    // Latest stable skips the newer pre-release and draft.
    let latest = h.json(&["--json", "-R", &repo, "release", "view"]);
    assert_eq!(latest["tag_name"], "train/v1");
    assert_eq!(latest["assets"].as_array().unwrap().len(), 2);
    let listed = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "list",
        "--exclude-drafts",
        "--exclude-pre-releases",
        "--order",
        "desc",
    ]);
    let tags: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["tag_name"].as_str().unwrap())
        .collect();
    assert_eq!(tags, vec!["train/v1"]);

    // Explicit tags match exactly (slashes work; missing tag is exit 8).
    let explicit_rc = h.json(&["--json", "-R", &repo, "release", "view", "train/v2-rc"]);
    assert_eq!(explicit_rc["tag_name"], "train/v2-rc");
    h.ifg()
        .args(["-R", &repo, "release", "view", "v1"])
        .assert()
        .code(8);

    // Download the latest stable with --dir and compare to Git content.
    let dl = TempDir::new().unwrap();
    let latest_dir = dl.path().join("latest");
    h.run_ok(&[
        "-R",
        &repo,
        "release",
        "download",
        "--dir",
        latest_dir.to_str().unwrap(),
        "--pattern",
        "app*",
    ]);
    assert_eq!(
        std::fs::read(latest_dir.join("app.txt")).unwrap(),
        b"stable content\n"
    );
    // Confirm the downloaded bytes equal the Git blob at the tagged commit.
    assert_eq!(
        h.git(&clone, &["show", &format!("{sha_a}:app.txt")]),
        "stable content"
    );

    // Explicit pre-release with slash and empty asset.
    let rc_dir = dl.path().join("rc");
    h.run_ok(&[
        "-R",
        &repo,
        "release",
        "download",
        "train/v2-rc",
        "--dir",
        rc_dir.to_str().unwrap(),
    ]);
    assert_eq!(
        std::fs::read(rc_dir.join("rc.txt")).unwrap(),
        b"preview content\n"
    );

    let empty_dir = dl.path().join("empty");
    h.run_ok(&[
        "-R",
        &repo,
        "release",
        "download",
        "train/v1",
        "-p",
        "empty.bin",
        "--dir",
        empty_dir.to_str().unwrap(),
    ]);
    let empty_bytes = std::fs::read(empty_dir.join("empty.bin")).unwrap();
    assert!(empty_bytes.is_empty());

    // --skip-existing is idempotent; existing file stays; clobber replaces.
    write_file(&latest_dir.join("app.txt"), b"old local");
    let skipped = h.run_ok(&[
        "-R",
        &repo,
        "release",
        "download",
        "--dir",
        latest_dir.to_str().unwrap(),
        "--skip-existing",
    ]);
    assert!(skipped.contains("Skipped"), "{skipped}");
    assert_eq!(
        std::fs::read(latest_dir.join("app.txt")).unwrap(),
        b"old local"
    );
    assert!(latest_dir.join("empty.bin").exists());
    h.run_ok(&[
        "-R",
        &repo,
        "release",
        "download",
        "--dir",
        latest_dir.to_str().unwrap(),
        "--clobber",
    ]);
    assert_eq!(
        std::fs::read(latest_dir.join("app.txt")).unwrap(),
        b"stable content\n"
    );

    // Source archive of the release target commit (sha_a), even though main moved.
    let archive_dir = dl.path().join("archive");
    h.run_ok(&[
        "-R",
        &repo,
        "release",
        "download",
        "train/v1",
        "--archive",
        "tar.gz",
        "--dir",
        archive_dir.to_str().unwrap(),
    ]);
    let entries: Vec<_> = std::fs::read_dir(&archive_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let archive_bytes = std::fs::read(&entries[0]).unwrap();
    let raw_a = h
        .ifg()
        .args(["api", &format!("repos/{repo}/archive/{sha_a}.tar.gz")])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let raw_b = h
        .ifg()
        .args(["api", &format!("repos/{repo}/archive/{sha_b}.tar.gz")])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(archive_bytes, raw_a);
    assert_ne!(archive_bytes, raw_b);

    // verify: manifest + tag source, explicit trust boundary.
    let verified = h.json(&["--json", "-R", &repo, "release", "verify", "train/v1"]);
    assert_eq!(verified["status"], "ok", "{verified}");
    assert_eq!(verified["manifest"]["status"], "ok");
    assert_eq!(verified["tag_source"]["status"], "verified");
    assert_eq!(verified["tag_source"]["tag_commit_sha"], sha_a);
    assert_eq!(verified["attestation"]["status"], "unsupported");
    assert_eq!(verified["publisher_trust"], "unverified");

    // Tampered local copy fails verify-asset; batch reports both outcomes.
    let tampered_dir = dl.path().join("tampered");
    write_file(&tampered_dir.join("app.txt"), b"tampered local");
    let failed = h
        .ifg()
        .args([
            "--json",
            "-R",
            &repo,
            "release",
            "verify-asset",
            "train/v1",
            latest_dir.join("app.txt").to_str().unwrap(),
            tampered_dir.join("app.txt").to_str().unwrap(),
        ])
        .assert()
        .failure();
    let report: Value = serde_json::from_slice(&failed.get_output().stdout).unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["verified"], 1);
    assert_eq!(report["failed"], 1);
    assert_eq!(report["files"][1]["status"], "digest_mismatch");

    // Idempotent retry: fetching again repairs the file and verification passes.
    h.run_ok(&[
        "-R",
        &repo,
        "release",
        "download",
        "train/v1",
        "--dir",
        latest_dir.to_str().unwrap(),
        "--clobber",
    ]);
    let ok = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "verify-asset",
        "train/v1",
        latest_dir.join("app.txt").to_str().unwrap(),
    ]);
    assert_eq!(ok["status"], "ok");
    assert_eq!(ok["verified"], 1);

    // --notes-from-tag uses the annotated tag message (pre-release so latest
    // stable stays train/v1).
    let from_tag = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "create",
        "train/notes",
        "--target",
        &sha_b,
        "--prerelease",
        "--notes-from-tag",
        "--verify-tag",
    ]);
    assert_eq!(from_tag["body"], "Annotated notes body");

    // --fail-on-no-commits refuses when the target has no new commits since
    // the previous published release; nothing is created.
    let refused = h
        .ifg()
        .args([
            "-R",
            &repo,
            "release",
            "create",
            "train/v8",
            "--target",
            &sha_a,
            "--prerelease",
            "--fail-on-no-commits",
        ])
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&refused.get_output().stderr).contains("no new commits"),
        "{}",
        String::from_utf8_lossy(&refused.get_output().stderr)
    );
    h.ifg()
        .args(["-R", &repo, "release", "view", "train/v8"])
        .assert()
        .code(8);

    // A new commit lets the same command succeed.
    write_file(&clone.join("third.txt"), b"third\n");
    h.git(&clone, &["add", "-A"]);
    h.git(&clone, &["commit", "-m", "third C"]);
    let sha_c = h.git(&clone, &["rev-parse", "HEAD"]);
    h.git(&clone, &["push", "origin", "main"]);
    let created = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "create",
        "train/v8",
        "--target",
        &sha_c,
        "--prerelease",
        "--fail-on-no-commits",
    ]);
    assert_eq!(created["tag_name"], "train/v8");
    assert_eq!(created["target_commitish"], sha_c);

    // Private repository with only a draft: owners can read the draft by tag,
    // anonymous requests get 401 and outsiders 403; latest stable is absent.
    let private_name = format!("{id}-private");
    let private_repo = format!("{}/{}", h.user, private_name);
    h.run_ok(&["repo", "create", &private_name, "--private", "--init"]);
    let private_draft = h.json(&[
        "--json",
        "-R",
        &private_repo,
        "release",
        "create",
        "private/draft",
        "--draft",
    ]);
    assert_eq!(private_draft["is_draft"], true);
    let owner_view = h.json(&[
        "--json",
        "-R",
        &private_repo,
        "release",
        "view",
        "private/draft",
    ]);
    assert_eq!(owner_view["is_draft"], true);
    h.ifg()
        .args(["-R", &private_repo, "release", "view"])
        .assert()
        .code(8);
    let (outsider, outsider_pat) = register_outsider().await;
    let anon = anonymous()
        .raw(Method::GET, &format!("repos/{private_repo}/releases"), None)
        .await;
    assert!(anon.is_err(), "anonymous private listing must fail");
    let outsider_client = pat_client(&outsider_pat);
    let denied = outsider_client
        .raw(Method::GET, &format!("repos/{private_repo}/releases"), None)
        .await;
    assert!(denied.is_err(), "outsider listing must fail");
    let _ = outsider;
}

#[tokio::test]
#[ignore = "requires a disposable IronForge with conditional release asset PUT and content verification"]
async fn release_asset_retries_replacement_and_rename_preserve_the_right_bytes() {
    let h = harness().await;
    let name = format!("{}-assets", run_id());
    let repo = format!("{}/{}", h.user, name);
    h.run_ok(&["repo", "create", &name, "--init"]);
    let work = TempDir::new().unwrap();
    let file = work.path().join("data.bin");
    let path = file.to_str().unwrap();
    write_file(&file, b"old");
    let client = pat_client(&h.pat);
    client
        .raw(
            Method::POST,
            &format!("repos/{repo}/refs/tags"),
            Some(&json!({"name":"v1","source":"refs/heads/main"})),
        )
        .await
        .unwrap();
    let before = h.json(&[
        "--json",
        "-R",
        &repo,
        "release",
        "create",
        "v1",
        "--verify-tag",
        path,
    ]);
    let old = before["assets"][0]["id"].as_i64().unwrap();
    h.run_ok(&["-R", &repo, "release", "upload", "v1", path]);
    let listed = h.json(&["--json", "-R", &repo, "release", "view", "v1"]);
    assert_eq!(listed["assets"].as_array().unwrap().len(), 1);
    assert_eq!(listed["assets"][0]["id"], old);
    write_file(&file, b"new");
    h.ifg()
        .args(["-R", &repo, "release", "upload", "v1", path])
        .assert()
        .failure();
    h.run_ok(&["-R", &repo, "release", "upload", "v1", path, "--clobber"]);
    let renamed = format!("{name}-renamed");
    h.run_ok(&["-R", &repo, "repo", "rename", &renamed, "--yes"]);
    let repo = format!("{}/{}", h.user, renamed);
    let verified = h.json(&["--json", "-R", &repo, "release", "verify", "v1", "--remote"]);
    assert_eq!(verified["remote_content"]["status"], "verified");
    let listed = h.json(&["--json", "-R", &repo, "release", "view", "v1"]);
    let asset = &listed["assets"][0];
    assert_eq!(asset["download_count"], 0);
    assert_ne!(asset["id"], old);
    let id = asset["id"].as_i64().unwrap().to_string();
    let out = work.path().join("copy.bin");
    h.run_ok(&[
        "-R",
        &repo,
        "release",
        "download",
        "v1",
        "--asset-id",
        &id,
        "-O",
        out.to_str().unwrap(),
    ]);
    assert_eq!(std::fs::read(&out).unwrap(), b"new");
    h.run_ok(&[
        "-R",
        &repo,
        "release",
        "verify-asset",
        "--tag",
        "v1",
        "--asset-id",
        &id,
        out.to_str().unwrap(),
    ]);
    h.run_ok(&[
        "-R",
        &repo,
        "release",
        "delete-asset",
        "v1",
        "--asset-id",
        &id,
        "--yes",
    ]);
    let empty = h.json(&["--json", "-R", &repo, "release", "view", "v1"]);
    assert!(empty["assets"].as_array().unwrap().is_empty());
}
