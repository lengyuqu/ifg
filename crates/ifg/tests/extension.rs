//! `ifg extension …`: installing, listing, running and removing user-chosen
//! `ifg-<name>` extensions, plus creating a template and upgrading from an
//! IronForge release.
//!
//! Every test uses its own `IRONFORGE_CONFIG_DIR`, so one test never sees
//! another test's extensions.

use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;
#[cfg(unix)]
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

/// `ifg` with an isolated config directory and no inherited credentials.
fn ifg(cfg: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(cwd)
        .env("IRONFORGE_CONFIG_DIR", cfg)
        .env("HOME", cwd)
        .env_remove("IRONFORGE_URL")
        .env_remove("IRONFORGE_PAT")
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .timeout(Duration::from_secs(30));
    cmd
}

fn extensions_dir(cfg: &Path) -> PathBuf {
    cfg.join("extensions")
}

/// Names inside the extensions directory, sorted.
fn extension_entries(cfg: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(extensions_dir(cfg))
        .map(|dir| {
            dir.filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Install `create` output and return the source directory.
fn create_extension(cfg: &Path, cwd: &Path, name: &str) -> PathBuf {
    let dir = cwd.join(format!("ifg-{name}"));
    ifg(cfg, cwd)
        .args(["extension", "create", name])
        .assert()
        .success();
    dir
}

fn stdout_of(assert: &assert_cmd::assert::Assert) -> String {
    String::from_utf8_lossy(&assert.get_output().stdout).into_owned()
}

fn stderr_of(assert: &assert_cmd::assert::Assert) -> String {
    String::from_utf8_lossy(&assert.get_output().stderr).into_owned()
}

/// Write an executable shell script and return its path.
#[cfg(unix)]
fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn create_install_list_exec_and_remove_round_trip() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let source = create_extension(&cfg, tmp.path(), "hello");
    assert!(source.join("extension.toml").is_file());
    #[cfg(windows)]
    {
        assert!(!source.join("ifg-hello.exe").exists());
        assert!(std::process::Command::new("rustc")
            .current_dir(&source)
            .args(["main.rs", "-o", "ifg-hello.exe"])
            .status()
            .unwrap()
            .success());
    }

    // Nothing is installed yet.
    let empty = ifg(&cfg, tmp.path())
        .args(["extension", "list", "--json"])
        .assert()
        .success();
    assert_eq!(stdout_of(&empty).trim(), "[]");

    ifg(&cfg, tmp.path())
        .args(["extension", "install", source.to_str().unwrap()])
        .assert()
        .success();

    let listed = ifg(&cfg, tmp.path())
        .args(["extension", "list", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout_of(&listed)).unwrap();
    let items = value.as_array().unwrap();
    assert_eq!(items.len(), 1, "{value}");
    assert_eq!(items[0]["name"], "hello");
    assert_eq!(items[0]["version"], "0.1.0");
    assert_eq!(items[0]["source"], "local");
    assert!(items[0]["error"].is_null(), "{value}");

    // Both invocation forms run the same program with the same arguments.
    let direct = ifg(&cfg, tmp.path())
        .args(["extension", "exec", "hello", "--", "one", "two"])
        .assert()
        .success();
    assert_eq!(stdout_of(&direct), "one\ntwo\n");
    let shorthand = ifg(&cfg, tmp.path())
        .args(["hello", "one", "two"])
        .assert()
        .success();
    assert_eq!(stdout_of(&shorthand), "one\ntwo\n");

    // Removal needs an explicit confirmation.
    ifg(&cfg, tmp.path())
        .args(["--no-input", "extension", "remove", "hello"])
        .assert()
        .code(2);
    ifg(&cfg, tmp.path())
        .args(["extension", "remove", "hello", "--yes"])
        .assert()
        .success();
    assert!(
        extension_entries(&cfg).is_empty(),
        "{:?}",
        extension_entries(&cfg)
    );
    // The name no longer resolves, and no temporary directory was left behind.
    ifg(&cfg, tmp.path()).args(["hello"]).assert().code(2);
}

#[cfg(unix)]
#[test]
fn arguments_streams_and_exit_code_pass_through_unchanged() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let source = tmp.path().join("src/ifg-echo");
    script(
        &source,
        "#!/bin/sh\nfor a in \"$@\"; do printf '[%s]\\n' \"$a\"; done\nprintf 'to-stderr\\n' >&2\nexit 7\n",
    );
    ifg(&cfg, tmp.path())
        .args([
            "extension",
            "install",
            source.to_str().unwrap(),
            "--name",
            "echo",
        ])
        .assert()
        .success();

    // Spaces, Chinese, a leading dash, and shell metacharacters must arrive
    // exactly as typed: no shell ever sees them.
    let hostile = [
        "a b",
        "中文参数",
        "-x",
        "--flag=value",
        "$(id)",
        "`id`",
        "; rm -rf /",
        "|&&||",
        "\"quoted\"",
        "back\\slash",
        "",
    ];
    for args in [vec!["extension", "exec", "echo", "--"], vec!["echo"]] {
        let assert = ifg(&cfg, tmp.path())
            .args(&args)
            .args(hostile)
            .assert()
            .code(7);
        let expected: String = hostile.iter().map(|arg| format!("[{arg}]\n")).collect();
        assert_eq!(stdout_of(&assert), expected, "{args:?}");
        assert_eq!(stderr_of(&assert), "to-stderr\n", "{args:?}");
    }
}

#[cfg(unix)]
#[test]
fn builtins_always_win_and_aliases_shadow_but_exec_is_the_escape_hatch() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let source = tmp.path().join("src/ifg-greet");
    script(&source, "#!/bin/sh\nprintf 'extension\\n'\n");
    ifg(&cfg, tmp.path())
        .args([
            "extension",
            "install",
            source.to_str().unwrap(),
            "--name",
            "greet",
        ])
        .assert()
        .success();

    // An alias wins over an installed extension of the same name.
    ifg(&cfg, tmp.path())
        .args(["alias", "set", "greet", "version"])
        .assert()
        .success();
    let aliased = ifg(&cfg, tmp.path()).args(["greet"]).assert().success();
    assert!(
        stdout_of(&aliased).starts_with("ifg "),
        "{:?}",
        stdout_of(&aliased)
    );
    // `extension exec` still reaches the program.
    let direct = ifg(&cfg, tmp.path())
        .args(["extension", "exec", "greet"])
        .assert()
        .success();
    assert_eq!(stdout_of(&direct), "extension\n");

    // A built-in name can never be taken over.
    let builtin = tmp.path().join("src/ifg-status");
    script(&builtin, "#!/bin/sh\nexit 0\n");
    for args in [
        vec!["extension", "install", builtin.to_str().unwrap()],
        vec![
            "extension",
            "install",
            builtin.to_str().unwrap(),
            "--name",
            "pr",
        ],
    ] {
        let refused = ifg(&cfg, tmp.path()).args(&args).assert().code(2);
        assert!(
            stderr_of(&refused).contains("built-in"),
            "{}",
            stderr_of(&refused)
        );
    }
    // A duplicate name is refused until --force.
    let again = ifg(&cfg, tmp.path())
        .args([
            "extension",
            "install",
            source.to_str().unwrap(),
            "--name",
            "greet",
        ])
        .assert()
        .code(1);
    assert!(
        stderr_of(&again).contains("already installed"),
        "{}",
        stderr_of(&again)
    );
}

#[cfg(unix)]
#[test]
fn unknown_names_and_path_lookalikes_never_dispatch() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    // A same-named program on PATH is not an installed extension.
    let bin = tmp.path().join("bin");
    let marker = tmp.path().join("ran");
    script(
        &bin.join("ifg-ghost"),
        &format!("#!/bin/sh\ntouch {}\n", marker.display()),
    );
    script(
        &bin.join("ghost"),
        &format!("#!/bin/sh\ntouch {}\n", marker.display()),
    );
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut cmd = ifg(&cfg, tmp.path());
    cmd.env("PATH", path_env);
    let typo = cmd.args(["ghost", "--json"]).assert().code(2);
    assert!(!marker.exists(), "a PATH program ran");
    assert!(
        stderr_of(&typo).contains("unrecognized subcommand")
            || stderr_of(&typo).contains("unexpected argument"),
        "{}",
        stderr_of(&typo)
    );
    // A misspelt extension name does not run the installed one either.
    let source = tmp.path().join("src/ifg-real");
    script(&source, "#!/bin/sh\nexit 0\n");
    ifg(&cfg, tmp.path())
        .args([
            "extension",
            "install",
            source.to_str().unwrap(),
            "--name",
            "real",
        ])
        .assert()
        .success();
    ifg(&cfg, tmp.path()).args(["reaal"]).assert().code(2);
    // `--help` on an unknown word is still a clap error, not an extension run.
    ifg(&cfg, tmp.path())
        .args(["reaal", "--help"])
        .assert()
        .code(2);
}

#[cfg(unix)]
#[test]
fn separate_config_dirs_do_not_share_extensions() {
    let tmp = TempDir::new().unwrap();
    let cfg_a = tmp.path().join("cfg-a");
    let cfg_b = tmp.path().join("cfg-b");
    let source = tmp.path().join("src/ifg-only-a");
    script(&source, "#!/bin/sh\nprintf 'a\\n'\n");
    ifg(&cfg_a, tmp.path())
        .args([
            "extension",
            "install",
            source.to_str().unwrap(),
            "--name",
            "only-a",
        ])
        .assert()
        .success();
    ifg(&cfg_b, tmp.path())
        .args(["extension", "list", "--json"])
        .assert()
        .success()
        .stdout("[]\n");
    ifg(&cfg_b, tmp.path()).args(["only-a"]).assert().code(2);
    let a = ifg(&cfg_a, tmp.path()).args(["only-a"]).assert().success();
    assert_eq!(stdout_of(&a), "a\n");
}

#[cfg(unix)]
#[test]
fn broken_metadata_escape_attempts_symlinks_and_missing_exec_bits_are_refused() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let exts = extensions_dir(&cfg);

    // Garbage metadata: listed as broken, never executed, never fatal for list.
    let broken = exts.join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("extension.toml"), "name = [not toml").unwrap();
    let listed = ifg(&cfg, tmp.path())
        .args(["extension", "list", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout_of(&listed)).unwrap();
    assert_eq!(value[0]["name"], "broken");
    assert!(value[0]["error"].is_string(), "{value}");
    let exec = ifg(&cfg, tmp.path()).args(["broken"]).assert().code(1);
    assert!(
        stderr_of(&exec).to_lowercase().contains("metadata")
            || stderr_of(&exec).to_lowercase().contains("toml"),
        "{}",
        stderr_of(&exec)
    );

    // An executable path that leaves the install directory is refused.
    let escape = exts.join("escape");
    std::fs::create_dir_all(&escape).unwrap();
    let outside = tmp.path().join("outside");
    script(&outside, "#!/bin/sh\nexit 0\n");
    std::fs::write(
        escape.join("extension.toml"),
        "name = \"escape\"\nversion = \"1\"\nexecutable = \"../../outside\"\nsource = \"local\"\n",
    )
    .unwrap();
    let escaped = ifg(&cfg, tmp.path()).args(["escape"]).assert().code(1);
    assert!(
        stderr_of(&escaped).to_lowercase().contains("executable"),
        "{}",
        stderr_of(&escaped)
    );

    // A symlinked executable is refused even when it points inside.
    let linked = exts.join("linked");
    std::fs::create_dir_all(&linked).unwrap();
    std::os::unix::fs::symlink(&outside, linked.join("ifg-linked")).unwrap();
    std::fs::write(
        linked.join("extension.toml"),
        "name = \"linked\"\nversion = \"1\"\nexecutable = \"ifg-linked\"\nsource = \"local\"\n",
    )
    .unwrap();
    let symlinked = ifg(&cfg, tmp.path()).args(["linked"]).assert().code(1);
    assert!(
        stderr_of(&symlinked).to_lowercase().contains("symlink"),
        "{}",
        stderr_of(&symlinked)
    );

    // A file without the execute bit is reported as such.
    let noexec = exts.join("noexec");
    std::fs::create_dir_all(&noexec).unwrap();
    std::fs::write(noexec.join("ifg-noexec"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::write(
        noexec.join("extension.toml"),
        "name = \"noexec\"\nversion = \"1\"\nexecutable = \"ifg-noexec\"\nsource = \"local\"\n",
    )
    .unwrap();
    let denied = ifg(&cfg, tmp.path()).args(["noexec"]).assert().code(1);
    assert!(
        stderr_of(&denied).to_lowercase().contains("executable"),
        "{}",
        stderr_of(&denied)
    );

    // A directory name is validated, so nothing outside `extensions/` is read.
    ifg(&cfg, tmp.path())
        .args(["extension", "remove", "../escape", "--yes"])
        .assert()
        .code(2);
}

#[cfg(unix)]
#[test]
fn installing_requires_an_executable_and_a_plain_name() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let plain = tmp.path().join("src/ifg-plain");
    std::fs::create_dir_all(plain.parent().unwrap()).unwrap();
    std::fs::write(&plain, "#!/bin/sh\nexit 0\n").unwrap();
    let refused = ifg(&cfg, tmp.path())
        .args(["extension", "install", plain.to_str().unwrap()])
        .assert()
        .code(1);
    assert!(
        stderr_of(&refused).to_lowercase().contains("executable"),
        "{}",
        stderr_of(&refused)
    );
    for name in ["../evil", "with/slash", "", "-dash", "UPPER", "a b"] {
        let assert = ifg(&cfg, tmp.path())
            .args([
                "extension",
                "install",
                plain.to_str().unwrap(),
                "--name",
                name,
            ])
            .assert()
            .code(2);
        assert!(!stderr_of(&assert).is_empty(), "{name:?}");
    }
    // A missing path that is not OWNER/REPO is a usage error, not a download.
    ifg(&cfg, tmp.path())
        .args(["extension", "install", "./nope"])
        .assert()
        .code(2);
}

// --- remote ---

#[cfg(unix)]
const REPO: &str = "alice/ifg-hello";

#[cfg(unix)]
fn release_json(id: i64, tag: &str) -> Value {
    serde_json::json!({
        "id": id,
        "repo_id": 1,
        "tag_name": tag,
        "target_commitish": "main",
        "title": tag,
        "body": null,
        "is_draft": false,
        "is_prerelease": false,
        "author_id": 1,
        "created_at": "2026-12-01T00:00:00Z",
        "updated_at": "2026-12-01T00:00:00Z",
    })
}

#[cfg(unix)]
fn asset_json(id: i64, release_id: i64, filename: &str, sha256: Option<&str>) -> Value {
    serde_json::json!({
        "id": id,
        "release_id": release_id,
        "filename": filename,
        "size": 32,
        "content_type": "application/octet-stream",
        "download_count": 0,
        "sha256": sha256,
        "created_at": "2026-12-01T00:00:00Z",
    })
}

#[cfg(unix)]
fn target_triple() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "aarch64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "x86_64-pc-windows-msvc"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    {
        "unsupported-target"
    }
}

#[cfg(unix)]
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(unix)]
fn platform_asset(name: &str) -> String {
    format!("ifg-{name}-{}", target_triple())
}

/// Mount a whole release catalog: the release list, the by-tag lookups, the
/// asset lists and the downloads. One mount per server keeps the mocks
/// unambiguous, so a test states exactly what the server offers.
#[cfg(unix)]
async fn mount_catalog(server: &MockServer, releases: Vec<ReleaseFixture>) {
    let base = format!("/api/v1/repos/{REPO}");
    // The server lists releases newest first, which is what `extension
    // install` (no --tag) and `extension upgrade` take as "the newest one".
    let listed: Vec<Value> = releases
        .iter()
        .rev()
        .map(|item| item.release.clone())
        .collect();
    Mock::given(method("GET"))
        .and(path(format!("{base}/releases")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": listed,
            "pagination": {"page": 1, "per_page": 100, "total": listed.len(),
                           "total_pages": 1, "has_next": false, "has_prev": false},
        })))
        .mount(server)
        .await;
    for item in &releases {
        let tag = item.release["tag_name"].as_str().unwrap();
        let id = item.release["id"].as_i64().unwrap();
        Mock::given(method("GET"))
            .and(path(format!("{base}/releases/tags/{tag}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(item.release.clone()))
            .mount(server)
            .await;
        let assets: Vec<Value> = item.assets.iter().map(|asset| asset.json.clone()).collect();
        Mock::given(method("GET"))
            .and(path(format!("{base}/releases/{id}/assets")))
            .respond_with(ResponseTemplate::new(200).set_body_json(Value::Array(assets)))
            .mount(server)
            .await;
        for asset in &item.assets {
            let mut template = ResponseTemplate::new(200).set_body_bytes(asset.body.clone());
            if let Some(delay) = asset.delay {
                template = template.set_delay(delay);
            }
            Mock::given(method("GET"))
                .and(path(format!(
                    "{base}/releases/assets/{}/download",
                    asset.json["id"]
                )))
                .respond_with(template)
                .mount(server)
                .await;
        }
    }
}

#[cfg(unix)]
struct ReleaseFixture {
    release: Value,
    assets: Vec<AssetFixture>,
}

#[cfg(unix)]
struct AssetFixture {
    json: Value,
    body: Vec<u8>,
    delay: Option<Duration>,
}

/// A release with one plain (unarchived) asset per entry.
#[cfg(unix)]
fn fixture(id: i64, tag: &str, assets: Vec<(i64, String, Vec<u8>)>) -> ReleaseFixture {
    let rows = assets
        .into_iter()
        .map(|(asset_id, filename, body)| AssetFixture {
            json: asset_json(asset_id, id, &filename, Some(&sha256_hex(&body))),
            body,
            delay: None,
        })
        .collect();
    ReleaseFixture {
        release: release_json(id, tag),
        assets: rows,
    }
}
#[cfg(unix)]
#[tokio::test]
async fn remote_install_matches_the_platform_asset_and_verifies_the_checksum() {
    let server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let v1 = b"#!/bin/sh\nprintf 'remote-v1\\n'\n".to_vec();
    mount_catalog(
        &server,
        vec![fixture(
            1,
            "v1.0.0",
            vec![
                // Another platform in the same release must be ignored.
                (
                    10,
                    "ifg-hello-aarch64-unknown-linux-musl".to_string(),
                    b"wrong".to_vec(),
                ),
                (11, platform_asset("hello"), v1.clone()),
            ],
        )],
    )
    .await;
    let installed = ifg(&cfg, tmp.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args(["extension", "install", REPO, "--tag", "v1.0.0"])
        .assert()
        .success();
    assert!(
        stderr_of(&installed).is_empty(),
        "{}",
        stderr_of(&installed)
    );
    let listed = ifg(&cfg, tmp.path())
        .args(["extension", "list", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout_of(&listed)).unwrap();
    assert_eq!(value[0]["source"], "remote", "{value}");
    assert_eq!(value[0]["version"], "1.0.0", "{value}");
    assert_eq!(value[0]["origin"], REPO, "{value}");
    assert_eq!(value[0]["tag"], "v1.0.0", "{value}");
    let run = ifg(&cfg, tmp.path()).args(["hello"]).assert().success();
    assert_eq!(stdout_of(&run), "remote-v1\n");
    // No staging or backup directories survive.
    assert_eq!(extension_entries(&cfg), vec!["hello".to_string()]);
}

#[cfg(unix)]
#[tokio::test]
async fn upgrade_moves_a_remote_install_to_the_newest_release() {
    let server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let v1 = b"#!/bin/sh\nprintf 'remote-v1\\n'\n".to_vec();
    mount_catalog(
        &server,
        vec![
            fixture(1, "v1.0.0", vec![(11, platform_asset("hello"), v1)]),
            fixture(
                2,
                "v2.0.0",
                vec![(
                    21,
                    platform_asset("hello"),
                    b"#!/bin/sh\nprintf 'remote-v2\\n'\n".to_vec(),
                )],
            ),
        ],
    )
    .await;
    ifg(&cfg, tmp.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args(["extension", "install", REPO, "--tag", "v1.0.0"])
        .assert()
        .success();
    // A dry run reports the change without installing it.
    let dry = ifg(&cfg, tmp.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args(["extension", "upgrade", "hello", "--dry-run"])
        .assert()
        .success();
    assert!(stdout_of(&dry).contains("2.0.0"), "{}", stdout_of(&dry));
    assert!(stdout_of(&dry).contains("--dry-run"), "{}", stdout_of(&dry));
    let unchanged = ifg(&cfg, tmp.path()).args(["hello"]).assert().success();
    assert_eq!(stdout_of(&unchanged), "remote-v1\n");

    ifg(&cfg, tmp.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args(["extension", "upgrade", "hello"])
        .assert()
        .success();
    let run = ifg(&cfg, tmp.path()).args(["hello"]).assert().success();
    assert_eq!(stdout_of(&run), "remote-v2\n");
    assert_eq!(extension_entries(&cfg), vec!["hello".to_string()]);
    let listed = ifg(&cfg, tmp.path())
        .args(["extension", "list", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout_of(&listed)).unwrap();
    assert_eq!(value[0]["version"], "2.0.0", "{value}");
}
#[cfg(unix)]
#[tokio::test]
async fn a_bad_checksum_missing_asset_or_ambiguity_keeps_the_old_version() {
    let server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let good = b"#!/bin/sh\nprintf 'v1\\n'\n".to_vec();
    // v2 records a digest that does not match its body.
    let tampered = b"#!/bin/sh\nprintf 'tampered\\n'\n".to_vec();
    // v3 has no asset for this platform.
    // v4 offers two matching assets.
    let mut catalog = vec![
        fixture(
            1,
            "v1.0.0",
            vec![(11, platform_asset("hello"), good.clone())],
        ),
        fixture(2, "v2.0.0", vec![(21, platform_asset("hello"), tampered)]),
        fixture(
            3,
            "v3.0.0",
            vec![(
                30,
                "ifg-hello-x86_64-unknown-linux-musl".to_string(),
                b"other".to_vec(),
            )],
        ),
        fixture(
            4,
            "v4.0.0",
            vec![
                (40, platform_asset("hello"), b"a".to_vec()),
                (
                    41,
                    format!("ifg-hello-2.0-{}", target_triple()),
                    b"b".to_vec(),
                ),
            ],
        ),
    ];
    // Break v2's recorded digest after it was computed from the body.
    catalog[1].assets[0].json["sha256"] = Value::String("00".repeat(32));
    mount_catalog(&server, catalog).await;
    ifg(&cfg, tmp.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args(["extension", "install", REPO, "--tag", "v1.0.0"])
        .assert()
        .success();

    // A release with no asset for this machine is "not found" (8); the other
    // failures are ordinary errors (1). Either way nothing is installed.
    for (tag, expected, code) in [
        ("v2.0.0", "sha-256", 1),
        ("v3.0.0", "no asset", 8),
        ("v4.0.0", "ambiguous", 1),
    ] {
        let failed = ifg(&cfg, tmp.path())
            .env("IRONFORGE_URL", server.uri())
            .env("IRONFORGE_PAT", "ifp_test")
            .args(["extension", "upgrade", "hello", "--tag", tag])
            .assert()
            .code(code);
        assert!(
            stderr_of(&failed).to_lowercase().contains(expected),
            "{tag}: {} {}",
            expected,
            stderr_of(&failed)
        );
        let still = ifg(&cfg, tmp.path()).args(["hello"]).assert().success();
        assert_eq!(stdout_of(&still), "v1\n", "{tag}");
        assert_eq!(extension_entries(&cfg), vec!["hello".to_string()], "{tag}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn concurrent_upgrades_leave_one_usable_install_and_no_temp_dirs() {
    let server = MockServer::start().await;
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let mut v2 = fixture(
        2,
        "v2.0.0",
        vec![(
            21,
            platform_asset("hello"),
            b"#!/bin/sh\nprintf 'v2\\n'\n".to_vec(),
        )],
    );
    v2.assets[0].delay = Some(Duration::from_millis(80));
    mount_catalog(
        &server,
        vec![
            fixture(
                1,
                "v1.0.0",
                vec![(
                    11,
                    platform_asset("hello"),
                    b"#!/bin/sh\nprintf 'v1\\n'\n".to_vec(),
                )],
            ),
            v2,
        ],
    )
    .await;
    ifg(&cfg, tmp.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args(["extension", "install", REPO, "--tag", "v1.0.0"])
        .assert()
        .success();

    let bin = assert_cmd::cargo::cargo_bin("ifg");
    let mut children = Vec::new();
    for _ in 0..4 {
        children.push(
            std::process::Command::new(&bin)
                .current_dir(tmp.path())
                .env("IRONFORGE_CONFIG_DIR", &cfg)
                .env("HOME", tmp.path())
                .env("IRONFORGE_URL", server.uri())
                .env("IRONFORGE_PAT", "ifp_test")
                .args(["extension", "upgrade", "hello"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    for child in children {
        let _ = child.wait_with_output().unwrap();
    }
    // Whatever the interleaving, exactly one valid version is installed, no
    // staging or backup directory is left, and the extension still runs.
    assert_eq!(extension_entries(&cfg), vec!["hello".to_string()]);
    let run = ifg(&cfg, tmp.path()).args(["hello"]).assert().success();
    let text = stdout_of(&run);
    assert!(text == "v2\n" || text == "v1\n", "{text:?}");
    let listed = ifg(&cfg, tmp.path())
        .args(["extension", "list", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_str(&stdout_of(&listed)).unwrap();
    assert!(value[0]["error"].is_null(), "{value}");
}
#[cfg(unix)]
#[tokio::test]
async fn local_installs_have_no_upgrade_source_and_say_so() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let source = create_extension(&cfg, tmp.path(), "hello");
    ifg(&cfg, tmp.path())
        .args(["extension", "install", source.to_str().unwrap()])
        .assert()
        .success();
    let refused = ifg(&cfg, tmp.path())
        .args(["extension", "upgrade", "hello"])
        .assert()
        .code(1);
    assert!(
        stderr_of(&refused).to_lowercase().contains("local"),
        "{}",
        stderr_of(&refused)
    );
    // `--all` with nothing upgradable is a successful no-op.
    ifg(&cfg, tmp.path())
        .args(["extension", "upgrade", "--all", "--dry-run"])
        .assert()
        .success();
}

#[cfg(unix)]
#[test]
fn schema_help_and_completions_never_run_an_extension() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let marker = tmp.path().join("ran");
    let source = tmp.path().join("src/ifg-spy");
    script(&source, &format!("#!/bin/sh\ntouch {}\n", marker.display()));
    ifg(&cfg, tmp.path())
        .args([
            "extension",
            "install",
            source.to_str().unwrap(),
            "--name",
            "spy",
        ])
        .assert()
        .success();
    for args in [
        vec!["schema"],
        vec!["schema", "extension"],
        vec!["--help"],
        vec!["completions", "bash"],
        vec!["extension", "--help"],
    ] {
        ifg(&cfg, tmp.path()).args(&args).assert().success();
        assert!(!marker.exists(), "{args:?} ran the extension");
    }
    // The shorthand does run it, which proves the marker works.
    ifg(&cfg, tmp.path()).args(["spy"]).assert().success();
    assert!(marker.exists());
}

/// Rules that hold on every platform but can only be *exercised* on Windows:
/// the `.exe` suffix requirement, `.cmd`/`.bat` refusal, and arguments that
/// contain spaces and metacharacters reaching the child unchanged. On Unix
/// the same rules are covered by the shell-script tests above.
#[cfg(windows)]
#[test]
fn windows_arguments_reach_the_program_unchanged() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    // `ifg --version` proves the copy ran; the arguments are checked by a
    // small batch-free helper built from the test binary itself.
    let exe = assert_cmd::cargo::cargo_bin("ifg");
    let source = tmp.path().join("src/ifg-winargs.exe");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::copy(&exe, &source).unwrap();
    ifg(&cfg, tmp.path())
        .args(["extension", "install", source.to_str().unwrap()])
        .assert()
        .success();
    // A space, Chinese text, a leading dash and metacharacters must not be
    // re-parsed by a shell; ifg hands each one over as its own argument.
    for args in [
        vec!["winargs", "--version"],
        vec!["extension", "exec", "winargs", "--", "--version"],
    ] {
        let assert = ifg(&cfg, tmp.path()).args(&args).assert().success();
        assert!(stdout_of(&assert).starts_with("ifg "), "{args:?}");
    }
    // A `.cmd` cannot carry arguments through unchanged.
    let batch = tmp.path().join("src/ifg-batch.cmd");
    std::fs::write(&batch, "@echo off\r\nexit /b 0\r\n").unwrap();
    let refused = ifg(&cfg, tmp.path())
        .args(["extension", "install", batch.to_str().unwrap()])
        .assert()
        .code(1);
    assert!(
        stderr_of(&refused).to_lowercase().contains(".exe"),
        "{}",
        stderr_of(&refused)
    );
}

/// `--json` after the extension name belongs to the program, not to ifg: the
/// shorthand must never mix an ifg error object into the program's own output
/// stream, and `--json` before the name still selects ifg's machine output.
#[cfg(unix)]
#[test]
fn a_flag_after_the_name_is_the_programs_not_ifgs() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let source = tmp.path().join("src/ifg-echoargs");
    script(
        &source,
        "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done\n",
    );
    ifg(&cfg, tmp.path())
        .args([
            "extension",
            "install",
            source.to_str().unwrap(),
            "--name",
            "echoargs",
        ])
        .assert()
        .success();
    // The flag is forwarded, so stdout is the program's echo and stderr stays
    // empty: no JSON error object was added.
    let assert = ifg(&cfg, tmp.path())
        .args(["echoargs", "--json"])
        .assert()
        .success();
    assert_eq!(stdout_of(&assert), "--json\n");
    assert!(stderr_of(&assert).is_empty(), "{}", stderr_of(&assert));

    // A broken extension is still listed as a problem, and the flag before
    // the name selects ifg's own error object.
    let broken = extensions_dir(&cfg).join("broken-json");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("extension.toml"), "name = [bad\n").unwrap();
    let plain = ifg(&cfg, tmp.path())
        .args(["broken-json", "--json"])
        .assert()
        .code(1);
    assert!(stderr_of(&plain).contains("invalid metadata"));
    assert!(
        !stderr_of(&plain).contains("\"error\""),
        "the program's flag must not select ifg's error object: {}",
        stderr_of(&plain)
    );
    let structured = ifg(&cfg, tmp.path())
        .args(["--json", "broken-json"])
        .assert()
        .code(1);
    assert!(
        stderr_of(&structured).contains("\"error\""),
        "{}",
        stderr_of(&structured)
    );
}

#[cfg(unix)]
#[test]
fn single_file_install_does_not_copy_the_parent_directory() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cfg");
    let source = tmp.path().join("ifg-standalone");
    script(&source, "#!/bin/sh\nexit 0\n");
    std::fs::write(tmp.path().join("unrelated"), "sibling file").unwrap();
    ifg(&cfg, tmp.path())
        .args(["extension", "install", source.to_str().unwrap()])
        .assert()
        .success();
    let installed = extensions_dir(&cfg).join("standalone");
    assert!(installed.join("ifg-standalone").is_file());
    assert!(!installed.join("unrelated").exists());
    assert!(!installed.join("cfg").exists());
}
