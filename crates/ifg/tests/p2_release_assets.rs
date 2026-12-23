//! P2 C group: release selection, create options, verified downloads and
//! release/asset verification (wiremock CLI regressions).

use std::path::Path;
use std::time::Duration;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

fn ifg(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["--no-input", "--no-color", "-R", "alice/demo"]);
    cmd
}

fn release(id: i64, tag: &str, created: &str, draft: bool, pre: bool) -> Value {
    json!({
        "id": id, "repo_id": 1, "tag_name": tag, "title": tag,
        "target_commitish": "0123456789abcdef0123456789abcdef01234567",
        "body": null, "is_draft": draft, "is_prerelease": pre,
        "author_id": 1, "created_at": created,
        "updated_at": created, "future_field": "kept"
    })
}

fn asset(id: i64, release_id: i64, name: &str, data: &[u8], digest: Option<String>) -> Value {
    json!({
        "id": id, "release_id": release_id, "filename": name,
        "size": data.len(), "content_type": "application/octet-stream",
        "download_count": 0, "sha256": digest, "created_at": "2026-12-01T00:00:00Z"
    })
}

fn page(value: Value, page_no: u64, total_pages: u64) -> Value {
    let has_next = page_no < total_pages;
    json!({
        "data": value,
        "pagination": {
            "page": page_no, "per_page": 100,
            "total": total_pages * 100, "total_pages": total_pages,
            "has_next": has_next, "has_prev": page_no > 1
        }
    })
}

async fn mount_release_list(server: &MockServer, items: Vec<Value>) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(json!(items), 1, 1)))
        .mount(server)
        .await;
}

async fn mount_tag_release(server: &MockServer, release_value: Value) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases/tags/v1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(release_value))
        .mount(server)
        .await;
}

async fn mount_assets(server: &MockServer, release_id: i64, assets: Value) {
    Mock::given(method("GET"))
        .and(path(format!(
            "/api/v1/repos/alice/demo/releases/{release_id}/assets"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(assets))
        .mount(server)
        .await;
}

async fn mount_asset_download(
    server: &MockServer,
    asset_id: i64,
    data: &[u8],
    header: Option<&str>,
) {
    let mut response = ResponseTemplate::new(200).set_body_bytes(data.to_vec());
    if let Some(sum) = header {
        response = response.insert_header("x-checksum-sha256", sum);
    }
    Mock::given(method("GET"))
        .and(path(format!(
            "/api/v1/repos/alice/demo/releases/assets/{asset_id}/download"
        )))
        .respond_with(response)
        .mount(server)
        .await;
}

#[tokio::test]
async fn latest_stable_skips_drafts_prereleases_and_scans_pages_with_tie_break() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let draft = release(30, "v3-draft", "2026-12-10T00:00:00Z", true, false);
    let pre = release(29, "v3-rc", "2026-12-09T00:00:00Z", false, true);
    let stable_low_id = release(10, "v2", "2026-12-08T00:00:00Z", false, false);
    let stable_high_id = release(11, "v2-tie", "2026-12-08T00:00:00Z", false, false);
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(json!([draft, pre]), 1, 2)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(
            json!([stable_low_id, stable_high_id]),
            2,
            2,
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases/11/assets"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(&server)
        .await;

    let output = ifg(&server, &home)
        .args(["--json", "release", "view"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["tag_name"], "v2-tie");
    assert_eq!(value["id"], 11);
    assert_eq!(value["future_field"], "kept");
}

#[tokio::test]
async fn no_stable_release_fails_and_explicit_tag_is_exact() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_release_list(
        &server,
        vec![
            release(2, "v2-rc", "2026-12-02T00:00:00Z", false, true),
            release(1, "v1-draft", "2026-12-01T00:00:00Z", true, false),
        ],
    )
    .await;
    let output = ifg(&server, &home)
        .args(["--json", "release", "view"])
        .assert()
        .code(8);
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("no published stable release"), "{stderr}");
    assert!(output.get_output().stdout.is_empty());

    // Explicit "v1" must not match "v10": tags route 404, listing has v10.
    let exact = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases/tags/v1"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "release with tag 'v1' not found"}
        })))
        .expect(1)
        .mount(&exact)
        .await;
    mount_release_list(
        &exact,
        vec![release(10, "v10", "2026-12-01T00:00:00Z", false, false)],
    )
    .await;
    let output = ifg(&exact, &home)
        .args(["release", "view", "v1"])
        .assert()
        .code(8);
    assert!(String::from_utf8_lossy(&output.get_output().stderr).contains("not found"));
}

#[tokio::test]
async fn list_filters_and_orders_before_limit() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_release_list(
        &server,
        vec![
            release(1, "old", "2026-12-01T00:00:00Z", false, false),
            release(2, "draft", "2026-12-04T00:00:00Z", true, false),
            release(3, "pre", "2026-12-03T00:00:00Z", false, true),
            release(4, "new", "2026-12-02T00:00:00Z", false, false),
        ],
    )
    .await;
    let output = ifg(&server, &home)
        .args([
            "--json",
            "release",
            "list",
            "--exclude-drafts",
            "--exclude-pre-releases",
            "--order",
            "asc",
            "--limit",
            "2",
        ])
        .assert()
        .success();
    let items: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    let tags: Vec<&str> = items
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["tag_name"].as_str().unwrap())
        .collect();
    assert_eq!(tags, vec!["old", "new"]);

    let desc = ifg(&server, &home)
        .args([
            "--json",
            "release",
            "list",
            "--exclude-drafts",
            "--exclude-pre-releases",
            "--order",
            "desc",
        ])
        .assert()
        .success();
    let items: Value = serde_json::from_slice(&desc.get_output().stdout).unwrap();
    assert_eq!(items[0]["tag_name"], "new");
    assert_eq!(items[1]["tag_name"], "old");
}

#[tokio::test]
async fn create_supports_target_and_notes_from_tag_without_writing_on_failure() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/git/tags/v1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tag": "v1", "object_sha": "obj", "commit_sha": "abc",
            "annotated": true, "message": "Annotated notes"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .and(body_json(json!({
            "tag_name": "v1",
            "title": "v1",
            "body": "Annotated notes",
            "target_commitish": "feature/x",
            "is_draft": false,
            "is_prerelease": false
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(release(
            7,
            "v1",
            "2026-12-01T00:00:00Z",
            false,
            false,
        )))
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home)
        .args([
            "release",
            "create",
            "v1",
            "--target",
            "feature/x",
            "--notes-from-tag",
        ])
        .assert()
        .success();

    // Old server without tag source route: explicit failure, no create.
    let old = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/git/tags/v1"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&old)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&old)
        .await;
    let out = ifg(&old, &home)
        .args(["release", "create", "v1", "--notes-from-tag"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("does not support"), "{stderr}");

    // Conflicting notes flags are usage errors before any request.
    let empty = MockServer::start().await;
    let out = ifg(&empty, &home)
        .args([
            "release",
            "create",
            "v1",
            "--notes-from-tag",
            "-n",
            "manual",
        ])
        .assert()
        .code(2);
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("mutually exclusive"));
    assert!(empty.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn fail_on_no_commits_refuses_before_create_and_first_release_is_allowed() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_release_list(
        &server,
        vec![release(1, "v1", "2026-12-01T00:00:00Z", false, false)],
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases/generate-notes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tag_name": "v2", "name": "v2", "body": "No changes since v1.",
            "previous_tag_name": "v1", "commit_count": 0
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .respond_with(ResponseTemplate::new(201).set_body_json(release(
            2,
            "v2",
            "2026-12-02T00:00:00Z",
            false,
            false,
        )))
        .expect(0)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .args(["release", "create", "v2", "--fail-on-no-commits"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("no new commits"), "{stderr}");

    // First release: flag has no effect and needs no generate-notes request.
    let first = MockServer::start().await;
    mount_release_list(&first, vec![]).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases"))
        .respond_with(ResponseTemplate::new(201).set_body_json(release(
            1,
            "v1",
            "2026-12-01T00:00:00Z",
            false,
            false,
        )))
        .expect(1)
        .mount(&first)
        .await;
    ifg(&first, &home)
        .args(["release", "create", "v1", "--fail-on-no-commits"])
        .assert()
        .success();
    assert!(first
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| !req.url.path().ends_with("/generate-notes")));
}

#[tokio::test]
async fn download_supports_dir_output_skip_existing_and_stdout_binary() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let data = b"release payload bytes";
    let digest = sha256_hex(data);
    mount_tag_release(
        &server,
        release(7, "v1", "2026-12-01T00:00:00Z", false, false),
    )
    .await;
    mount_assets(
        &server,
        7,
        json!([asset(9, 7, "pkg.bin", data, Some(digest.clone()))]),
    )
    .await;
    mount_asset_download(&server, 9, data, Some(&digest)).await;

    // --dir creates the directory and writes there.
    let target_dir = work.path().join("nested/downloads");
    ifg(&server, &home)
        .current_dir(work.path())
        .args([
            "release",
            "download",
            "v1",
            "--dir",
            target_dir.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(std::fs::read(target_dir.join("pkg.bin")).unwrap(), data);

    // --skip-existing keeps the existing file and exits 0; --clobber conflicts.
    std::fs::write(target_dir.join("pkg.bin"), b"keep").unwrap();
    let skipped = ifg(&server, &home)
        .current_dir(work.path())
        .args([
            "release",
            "download",
            "v1",
            "--dir",
            target_dir.to_str().unwrap(),
            "--skip-existing",
        ])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&skipped.get_output().stdout).contains("Skipped"));
    assert_eq!(std::fs::read(target_dir.join("pkg.bin")).unwrap(), b"keep");
    let conflict = ifg(&server, &home)
        .current_dir(work.path())
        .args(["release", "download", "v1", "--skip-existing", "--clobber"])
        .assert()
        .code(2);
    assert!(String::from_utf8_lossy(&conflict.get_output().stderr).contains("mutually exclusive"));

    // --output writes the chosen path.
    let out_path = work.path().join("single.out");
    ifg(&server, &home)
        .current_dir(work.path())
        .args([
            "release",
            "download",
            "v1",
            "--output",
            out_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(std::fs::read(&out_path).unwrap(), data);

    // --output - writes raw bytes to stdout, diagnostics to stderr.
    let binary = ifg(&server, &home)
        .current_dir(work.path())
        .args(["release", "download", "v1", "--output", "-"])
        .assert()
        .success();
    assert_eq!(binary.get_output().stdout, data);
    assert!(String::from_utf8_lossy(&binary.get_output().stderr).contains("stdout"));
}

#[tokio::test]
async fn download_rejects_duplicate_names_unsafe_names_empty_match_and_symlinks() {
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();

    // Duplicate selected asset names: fail before any download request.
    let dup = MockServer::start().await;
    mount_tag_release(&dup, release(7, "v1", "2026-12-01T00:00:00Z", false, false)).await;
    mount_assets(
        &dup,
        7,
        json!([
            asset(1, 7, "same.bin", b"a", Some(sha256_hex(b"a"))),
            asset(2, 7, "same.bin", b"b", Some(sha256_hex(b"b")))
        ]),
    )
    .await;
    let out = ifg(&dup, &home)
        .current_dir(work.path())
        .args(["release", "download", "v1"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("same filename"));
    assert!(dup
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| !req.url.path().contains("/download")));

    // Unsafe names: traversal, absolute, Windows reserved.
    for bad in ["../escape.bin", "/etc/passwd", "CON", "aux.txt", "COM1"] {
        let server = MockServer::start().await;
        mount_tag_release(
            &server,
            release(7, "v1", "2026-12-01T00:00:00Z", false, false),
        )
        .await;
        mount_assets(
            &server,
            7,
            json!([asset(3, 7, bad, b"x", Some(sha256_hex(b"x")))]),
        )
        .await;
        let out = ifg(&server, &home)
            .current_dir(work.path())
            .args(["release", "download", "v1"])
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&out.get_output().stderr);
        assert!(stderr.contains("unsafe filename"), "{bad}: {stderr}");
        assert!(!work.path().join("escape.bin").exists());
    }

    // Empty pattern match.
    let empty = MockServer::start().await;
    mount_tag_release(
        &empty,
        release(7, "v1", "2026-12-01T00:00:00Z", false, false),
    )
    .await;
    mount_assets(
        &empty,
        7,
        json!([asset(4, 7, "pkg.bin", b"x", Some(sha256_hex(b"x")))]),
    )
    .await;
    let out = ifg(&empty, &home)
        .current_dir(work.path())
        .args(["release", "download", "v1", "-p", "*.deb"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("no assets matching"));

    // Symlink target is refused even with --clobber.
    #[cfg(unix)]
    {
        let server = MockServer::start().await;
        let data = b"new bytes";
        mount_tag_release(
            &server,
            release(7, "v1", "2026-12-01T00:00:00Z", false, false),
        )
        .await;
        mount_assets(
            &server,
            7,
            json!([asset(5, 7, "pkg.bin", data, Some(sha256_hex(data)))]),
        )
        .await;
        let victim = work.path().join("victim.txt");
        std::fs::write(&victim, b"original").unwrap();
        let link = work.path().join("pkg.bin");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        let out = ifg(&server, &home)
            .current_dir(work.path())
            .args(["release", "download", "v1", "--clobber"])
            .assert()
            .failure();
        assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("symlink"));
        assert_eq!(std::fs::read(&victim).unwrap(), b"original");
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        std::fs::remove_file(&link).unwrap();
    }
}

#[tokio::test]
async fn download_partial_failure_keeps_success_and_cleans_only_failed_residue() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let good = b"good payload";
    let bad = b"tampered payload";
    mount_tag_release(
        &server,
        release(7, "v1", "2026-12-01T00:00:00Z", false, false),
    )
    .await;
    mount_assets(
        &server,
        7,
        json!([
            asset(1, 7, "good.bin", good, Some(sha256_hex(good))),
            asset(2, 7, "bad.bin", bad, Some(sha256_hex(b"expected")))
        ]),
    )
    .await;
    mount_asset_download(&server, 1, good, Some(&sha256_hex(good))).await;
    mount_asset_download(&server, 2, bad, Some(&sha256_hex(b"expected"))).await;
    let out = ifg(&server, &home)
        .current_dir(work.path())
        .args(["release", "download", "v1"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("1 of 2 downloads failed"), "{stderr}");
    assert!(stderr.contains("SHA-256 mismatch"), "{stderr}");
    assert_eq!(std::fs::read(work.path().join("good.bin")).unwrap(), good);
    assert!(!work.path().join("bad.bin").exists());
    let names: Vec<String> = std::fs::read_dir(work.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["good.bin".to_string()]);
}

#[tokio::test]
async fn download_timeout_cleans_up_without_leaving_files() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let data = b"slow payload";
    mount_tag_release(
        &server,
        release(7, "v1", "2026-12-01T00:00:00Z", false, false),
    )
    .await;
    mount_assets(
        &server,
        7,
        json!([asset(1, 7, "slow.bin", data, Some(sha256_hex(data)))]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/releases/assets/1/download"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(4))
                .set_body_bytes(data.to_vec())
                .insert_header("x-checksum-sha256", sha256_hex(data)),
        )
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .current_dir(work.path())
        .args(["release", "download", "v1", "--timeout", "1"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(stderr.contains("timed out"), "{stderr}");
    assert!(std::fs::read_dir(work.path()).unwrap().next().is_none());
}

#[tokio::test]
async fn archive_download_uses_resolved_commit_header_and_rejects_missing_header() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let commit = "0123456789abcdef0123456789abcdef01234567";
    mount_tag_release(
        &server,
        release(7, "v1", "2026-12-01T00:00:00Z", false, false),
    )
    .await;
    let archive = b"PK\x03\x04fake-zip-bytes";
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/demo/releases/7/archive/source.zip",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(archive.to_vec())
                .insert_header("x-commit-sha", commit)
                .insert_header(
                    "content-disposition",
                    "attachment; filename=\"demo-0123456.zip\"",
                ),
        )
        .expect(2)
        .mount(&server)
        .await;
    ifg(&server, &home)
        .current_dir(work.path())
        .args(["release", "download", "v1", "--archive", "zip"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read(work.path().join("demo-0123456.zip")).unwrap(),
        archive
    );

    // A bare --output must stage in the destination directory even when
    // the system temporary directory is unavailable or on another volume.
    let missing = work.path().join("missing-temp");
    ifg(&server, &home)
        .current_dir(work.path())
        .env("TMPDIR", &missing)
        .env("TMP", &missing)
        .env("TEMP", &missing)
        .args([
            "release",
            "download",
            "v1",
            "--archive",
            "zip",
            "--output",
            "source.zip",
        ])
        .assert()
        .success();
    assert_eq!(
        std::fs::read(work.path().join("source.zip")).unwrap(),
        archive
    );

    // Missing x-commit-sha: refuse and leave nothing.
    let no_header = MockServer::start().await;
    mount_tag_release(
        &no_header,
        release(7, "v1", "2026-12-01T00:00:00Z", false, false),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/demo/releases/7/archive/source.zip",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(archive.to_vec()))
        .mount(&no_header)
        .await;
    let dir2 = work.path().join("nohdr");
    std::fs::create_dir_all(&dir2).unwrap();
    let out = ifg(&no_header, &home)
        .args([
            "release",
            "download",
            "v1",
            "--archive",
            "zip",
            "--dir",
            dir2.to_str().unwrap(),
        ])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("x-commit-sha"));
    assert!(std::fs::read_dir(&dir2).unwrap().next().is_none());

    // Old server without release archive route: explicit 404 message.
    let old = MockServer::start().await;
    mount_tag_release(&old, release(7, "v1", "2026-12-01T00:00:00Z", false, false)).await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/demo/releases/7/archive/source.zip",
        ))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "not found"}
        })))
        .mount(&old)
        .await;
    let out = ifg(&old, &home)
        .args([
            "release",
            "download",
            "v1",
            "--archive",
            "zip",
            "--dir",
            dir2.to_str().unwrap(),
        ])
        .assert()
        .code(8);
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("404"));
}

fn verify_release() -> Value {
    release(7, "v1", "2026-12-01T00:00:00Z", false, false)
}

async fn mount_tag_source(server: &MockServer, commit_sha: &str) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/git/tags/v1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tag": "v1", "object_sha": commit_sha, "commit_sha": commit_sha,
            "annotated": true, "message": "notes"
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn verify_reports_manifest_tag_source_attestation_and_failures() {
    let home = TempDir::new().unwrap();
    let data = b"artifact";
    let commit = "0123456789abcdef0123456789abcdef01234567";

    // Healthy release: integrity ok, but publisher trust stays unverified.
    let ok = MockServer::start().await;
    mount_tag_release(&ok, verify_release()).await;
    mount_assets(
        &ok,
        7,
        json!([asset(1, 7, "a.bin", data, Some(sha256_hex(data)))]),
    )
    .await;
    mount_tag_source(&ok, commit).await;
    let out = ifg(&ok, &home)
        .args(["--json", "release", "verify", "v1"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["status"], "ok");
    assert_eq!(value["manifest"]["status"], "ok");
    assert_eq!(value["remote_content"]["status"], "not_checked");
    assert_eq!(value["tag_source"]["status"], "verified");
    assert_eq!(value["attestation"]["status"], "unsupported");
    assert_eq!(value["publisher_trust"], "unverified");
    assert_eq!(value["digest_source"]["source"], "release_asset_record");

    // Missing digest: report on stdout and exit nonzero.
    let missing = MockServer::start().await;
    mount_tag_release(&missing, verify_release()).await;
    mount_assets(&missing, 7, json!([asset(1, 7, "a.bin", data, None)])).await;
    mount_tag_source(&missing, commit).await;
    let out = ifg(&missing, &home)
        .args(["--json", "release", "verify", "v1"])
        .assert()
        .failure();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["status"], "failed");
    assert_eq!(value["failures"][0]["kind"], "missing_digest");
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("verification failed"));

    // Duplicate filename conflict.
    let dup = MockServer::start().await;
    mount_tag_release(&dup, verify_release()).await;
    mount_assets(
        &dup,
        7,
        json!([
            asset(1, 7, "dup.bin", data, Some(sha256_hex(data))),
            asset(2, 7, "dup.bin", data, Some(sha256_hex(data)))
        ]),
    )
    .await;
    mount_tag_source(&dup, commit).await;
    let out = ifg(&dup, &home)
        .args(["--json", "release", "verify", "v1"])
        .assert()
        .failure();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert!(value["failures"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["kind"] == "duplicate_filename"));

    // Tag points to a different commit than the release target.
    let mismatch = MockServer::start().await;
    mount_tag_release(&mismatch, verify_release()).await;
    mount_assets(
        &mismatch,
        7,
        json!([asset(1, 7, "a.bin", data, Some(sha256_hex(data)))]),
    )
    .await;
    mount_tag_source(&mismatch, "ffffffffffffffffffffffffffffffffffffffff").await;
    let out = ifg(&mismatch, &home)
        .args(["--json", "release", "verify", "v1"])
        .assert()
        .failure();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["tag_source"]["status"], "mismatch");
    assert!(value["failures"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["kind"] == "tag_target_mismatch"));

    // Tag missing from the repository.
    let absent = MockServer::start().await;
    mount_tag_release(&absent, verify_release()).await;
    mount_assets(
        &absent,
        7,
        json!([asset(1, 7, "a.bin", data, Some(sha256_hex(data)))]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/git/tags/v1"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "tag 'v1' not found in repository"}
        })))
        .mount(&absent)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!(["other"])))
        .mount(&absent)
        .await;
    let out = ifg(&absent, &home)
        .args(["--json", "release", "verify", "v1"])
        .assert()
        .failure();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["tag_source"]["status"], "missing");

    // Old server: tag route 404 but the tag exists in /tags -> explicit
    // unsupported source, still no publisher trust claim.
    let old = MockServer::start().await;
    mount_tag_release(&old, verify_release()).await;
    mount_assets(
        &old,
        7,
        json!([asset(1, 7, "a.bin", data, Some(sha256_hex(data)))]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/git/tags/v1"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&old)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!(["v1"])))
        .mount(&old)
        .await;
    let out = ifg(&old, &home)
        .args(["--json", "release", "verify", "v1"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["tag_source"]["status"], "unsupported");
    assert_eq!(value["publisher_trust"], "unverified");
}

#[tokio::test]
async fn verify_asset_batches_files_and_reports_tamper_and_missing() {
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let data = b"artifact bytes";
    let digest = sha256_hex(data);
    let server = MockServer::start().await;
    mount_tag_release(&server, verify_release()).await;
    mount_assets(
        &server,
        7,
        json!([
            asset(1, 7, "good.bin", data, Some(digest.clone())),
            asset(2, 7, "nodigest.bin", data, None),
            asset(3, 7, "dup.bin", data, Some(digest.clone())),
            asset(4, 7, "dup.bin", data, Some(digest.clone()))
        ]),
    )
    .await;
    let good = work.path().join("good.bin");
    std::fs::write(&good, data).unwrap();
    let bad = work.path().join("good-copy.bin");
    // Name must match an asset: create a separate manifest for tamper below.
    let tampered = work.path().join("tampered");
    std::fs::create_dir_all(&tampered).unwrap();
    let tampered_good = tampered.join("good.bin");
    std::fs::write(&tampered_good, b"tampered").unwrap();
    let missing = work.path().join("gone.bin");
    let nodigest = work.path().join("nodigest.bin");
    std::fs::write(&nodigest, data).unwrap();
    let dup = work.path().join("dup.bin");
    std::fs::write(&dup, data).unwrap();
    let _ = bad;

    // Batch: one verified + one tampered -> exit failure with both entries.
    let out = ifg(&server, &home)
        .args([
            "--json",
            "release",
            "verify-asset",
            "v1",
            good.to_str().unwrap(),
            tampered_good.to_str().unwrap(),
        ])
        .assert()
        .failure();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["status"], "failed");
    assert_eq!(value["verified"], 1);
    assert_eq!(value["failed"], 1);
    assert_eq!(value["files"][0]["status"], "verified");
    assert_eq!(value["files"][1]["status"], "digest_mismatch");
    assert_eq!(value["publisher_trust"], "unverified");
    assert!(value["failures"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["kind"] == "digest_mismatch"));

    // Single good file: explicit --tag form and positional form both work.
    for args in [
        vec![
            "--json".to_string(),
            "release".into(),
            "verify-asset".into(),
            "v1".into(),
            good.to_str().unwrap().into(),
        ],
        vec![
            "--json".to_string(),
            "release".into(),
            "verify-asset".into(),
            "--tag".into(),
            "v1".into(),
            good.to_str().unwrap().into(),
        ],
    ] {
        let out = ifg(&server, &home).args(&args).assert().success();
        let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(value["status"], "ok");
        assert_eq!(value["verified"], 1);
    }

    // Missing local file / asset / digest / duplicate name failures.
    for (path_arg, expected_kind, expected_status) in [
        (
            missing.to_str().unwrap().to_string(),
            "file_not_found",
            "file_not_found",
        ),
        (
            work.path()
                .join("unknown.bin")
                .to_str()
                .unwrap()
                .to_string(),
            "asset_not_found",
            "asset_not_found",
        ),
        (
            nodigest.to_str().unwrap().to_string(),
            "missing_digest",
            "missing_digest",
        ),
        (
            dup.to_str().unwrap().to_string(),
            "duplicate_asset",
            "duplicate_asset",
        ),
    ] {
        let candidate = work.path().join("unknown.bin");
        if expected_kind == "asset_not_found" {
            std::fs::write(&candidate, b"x").unwrap();
        }
        let out = ifg(&server, &home)
            .args(["--json", "release", "verify-asset", "v1", &path_arg])
            .assert()
            .failure();
        let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(value["status"], "failed", "{path_arg}");
        assert_eq!(value["files"][0]["status"], expected_status, "{path_arg}");
        assert!(
            value["failures"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["kind"] == expected_kind),
            "{path_arg}: {value}"
        );
    }

    // Human output includes the failure detail and trust boundary.
    let out = ifg(&server, &home)
        .args([
            "release",
            "verify-asset",
            "v1",
            tampered_good.to_str().unwrap(),
        ])
        .assert()
        .failure();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout);
    assert!(stdout.contains("digest_mismatch"), "{stdout}");
    assert!(stdout.contains("Publisher trust: unverified"), "{stdout}");
}

#[tokio::test]
async fn verify_supports_old_server_and_rejects_explicit_missing_tag() {
    let home = TempDir::new().unwrap();
    let server = MockServer::start().await;
    mount_release_list(
        &server,
        vec![
            release(2, "v2-rc", "2026-12-02T00:00:00Z", false, true),
            release(1, "v1", "2026-12-01T00:00:00Z", false, false),
        ],
    )
    .await;
    mount_assets(
        &server,
        1,
        json!([asset(1, 1, "a.bin", b"a", Some(sha256_hex(b"a")))]),
    )
    .await;
    mount_tag_source(&server, "0123456789abcdef0123456789abcdef01234567").await;
    let out = ifg(&server, &home)
        .args(["--json", "release", "verify"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["tag"], "v1");
    assert_eq!(value["status"], "ok");

    // Explicit tag not found propagates as exit 8 before assets.
    let out = ifg(&server, &home)
        .args(["--json", "release", "verify", "nope"])
        .assert()
        .code(8);
    assert!(Path::new(".").exists());
    let _ = out;
}

#[tokio::test]
async fn archive_rejects_a_different_commit_before_touching_output() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    mount_tag_release(
        &server,
        release(7, "v1", "2026-12-01T00:00:00Z", false, false),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/demo/releases/7/archive/source.zip",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-commit-sha", "a".repeat(40))
                .set_body_bytes(b"wrong source".to_vec()),
        )
        .mount(&server)
        .await;
    let dest = work.path().join("source.zip");
    std::fs::write(&dest, b"keep me").unwrap();
    for output in ["source.zip", "-"] {
        let out = ifg(&server, &home)
            .current_dir(work.path())
            .args([
                "release",
                "download",
                "v1",
                "--archive",
                "zip",
                "--output",
                output,
                "--clobber",
            ])
            .assert()
            .failure()
            .stdout("");
        assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("commit mismatch"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"keep me");
    }
}

#[tokio::test]
async fn stable_selection_compares_instants_before_ids() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    mount_release_list(
        &server,
        vec![
            release(9, "whole", "2026-12-01T10:00:00Z", false, false),
            release(8, "earlier", "2026-12-01T18:00:00.100+08:00", false, false),
            release(7, "tie", "2026-12-01T11:00:00.2+01:00", false, false),
            release(10, "new", "2026-12-01T10:00:00.200Z", false, false),
        ],
    )
    .await;
    let out = ifg(&server, &home)
        .args(["--json", "release", "list"])
        .assert()
        .success();
    let list: Vec<Value> = serde_json::from_slice(&out.get_output().stdout).unwrap();
    let tags: Vec<_> = list
        .iter()
        .map(|row| row["tag_name"].as_str().unwrap())
        .collect();
    assert_eq!(tags, ["new", "tie", "earlier", "whole"]);
    mount_assets(&server, 10, json!([])).await;
    let out = ifg(&server, &home)
        .args(["--json", "release", "view"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["tag_name"], "new");
}

#[tokio::test]
async fn inferred_release_target_uses_one_exact_tag_commit_for_notes_and_create() {
    let home = TempDir::new().unwrap();
    let sha = "0123456789abcdef0123456789abcdef01234567";
    for generate in [true, false] {
        let server = MockServer::start().await;
        mount_tag_source(&server, sha).await;
        if generate {
            Mock::given(method("GET"))
                .and(path("/api/v1/repos/alice/demo/tags"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!(["v1"])))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/api/v1/repos/alice/demo/releases/generate-notes"))
                .and(body_json(json!({"tag_name":"v1","target_commitish":sha})))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    json!({"tag_name":"v1","name":"v1","body":"notes","commit_count":1}),
                ))
                .expect(1)
                .mount(&server)
                .await;
        }
        Mock::given(method("POST")).and(path("/api/v1/repos/alice/demo/releases"))
            .and(body_json(json!({"tag_name":"v1","title":"v1","body":"notes","target_commitish":sha,"is_draft":false,"is_prerelease":false})))
            .respond_with(ResponseTemplate::new(201).set_body_json(release(7,"v1","2026-12-01T00:00:00Z",false,false)))
            .expect(1).mount(&server).await;
        let mut cmd = ifg(&server, &home);
        cmd.args(["release", "create", "v1"]);
        if generate {
            cmd.args(["--generate-notes", "--verify-tag"]);
        } else {
            cmd.arg("--notes-from-tag");
        }
        cmd.assert().success();
    }
}

#[tokio::test]
async fn invalid_tag_source_and_missing_notes_range_fail_before_publication() {
    let home = TempDir::new().unwrap();
    let server = MockServer::start().await;
    mount_tag_source(&server, "main").await;
    ifg(&server, &home)
        .args(["release", "create", "v1", "--notes-from-tag"])
        .assert()
        .failure();
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/releases/generate-notes"))
        .respond_with(ResponseTemplate::new(404).set_body_json(
            json!({"error":{"code":"NOT_FOUND","message":"ref 'refs/tags/lost' not found"}}),
        ))
        .mount(&server)
        .await;
    for explicit in [true, false] {
        let mut cmd = ifg(&server, &home);
        cmd.args(["release", "create", "v1", "--generate-notes"]);
        if explicit {
            cmd.args(["--notes-start-tag", "lost"]);
        }
        let result = cmd.assert().code(8);
        let msg = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(!msg.contains("upgrade IronForge"), "{msg}");
        assert!(
            msg.contains(if explicit {
                "--notes-start-tag"
            } else {
                "notes range"
            }),
            "{msg}"
        );
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn stdout_streams_large_downloads_only_after_validating_the_manifest() {
    let home = TempDir::new().unwrap();
    let data: Vec<u8> = (0..=255).cycle().take(2 * 1024 * 1024 + 37).collect();
    for size in [json!(data.len()), json!(-1), Value::Null] {
        let server = MockServer::start().await;
        mount_tag_release(
            &server,
            release(7, "v1", "2026-12-01T00:00:00Z", false, false),
        )
        .await;
        let mut record = asset(9, 7, "app.bin", &data, Some(sha256_hex(&data)));
        record["size"] = size.clone();
        mount_assets(&server, 7, json!([record])).await;
        mount_asset_download(&server, 9, &data, None).await;
        let out = ifg(&server, &home)
            .args(["release", "download", "v1", "--output", "-"])
            .assert();
        if size.is_u64() {
            let out = out.success();
            assert_eq!(sha256_hex(&out.get_output().stdout), sha256_hex(&data));
        } else {
            out.failure().stdout("");
            assert_eq!(server.received_requests().await.unwrap().len(), 2);
        }
    }
}

#[tokio::test]
async fn upload_preflight_checks_all_files_before_posting_and_reports_partial_failures() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    std::fs::create_dir(work.path().join("other")).unwrap();
    for f in ["one", "two", "three", "other/one"] {
        std::fs::write(work.path().join(f), f).unwrap();
    }
    for cmd in ["create", "upload"] {
        for bad in ["missing", "other/one"] {
            ifg(&server, &home)
                .current_dir(work.path())
                .args(["release", cmd, "v1", "one", bad])
                .assert()
                .failure();
        }
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    mount_tag_release(&server, verify_release()).await;
    mount_assets(&server, 7, json!([])).await;
    let path_assets = "/api/v1/repos/alice/demo/releases/7/assets";
    Mock::given(method("POST"))
        .and(path(path_assets))
        .and(wiremock::matchers::header("x-asset-filename", "one"))
        .respond_with(ResponseTemplate::new(201).set_body_json(asset(
            1,
            7,
            "one",
            b"one",
            Some(sha256_hex(b"one")),
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(path_assets))
        .and(wiremock::matchers::header("x-asset-filename", "two"))
        .respond_with(ResponseTemplate::new(409))
        .expect(1)
        .mount(&server)
        .await;
    let out = ifg(&server, &home)
        .current_dir(work.path())
        .args(["release", "upload", "v1", "one", "two", "three"])
        .assert()
        .failure();
    let msg = String::from_utf8_lossy(&out.get_output().stderr);
    for word in ["one", "two", "three", "not attempted"] {
        assert!(msg.contains(word), "{msg}");
    }
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|req| req.method.as_str() == "POST")
            .count(),
        2
    );
}

#[tokio::test]
async fn duplicate_recovery_selects_only_ids_belonging_to_the_release() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    mount_tag_release(&server, verify_release()).await;
    mount_assets(
        &server,
        7,
        json!([
            asset(1, 7, "same", b"x", Some(sha256_hex(b"x"))),
            asset(2, 7, "same", b"y", Some(sha256_hex(b"y"))),
            asset(3, 8, "foreign", b"z", Some(sha256_hex(b"z")))
        ]),
    )
    .await;
    mount_asset_download(&server, 2, b"y", None).await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/repos/alice/demo/releases/assets/2"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let invoke = |args: &[&str]| {
        let mut cmd = ifg(&server, &home);
        cmd.current_dir(work.path()).arg("release").args(args);
        cmd
    };
    invoke(&["download", "v1", "--asset-id", "2", "--output", "copy"])
        .assert()
        .success();
    assert_eq!(std::fs::read(work.path().join("copy")).unwrap(), b"y");
    invoke(&["verify-asset", "--tag", "v1", "--asset-id", "2", "copy"])
        .assert()
        .success();
    invoke(&["verify-asset", "--tag", "v1", "--asset-id", "1", "copy"])
        .assert()
        .failure();
    invoke(&["delete-asset", "v1", "--asset-id", "2", "--yes"])
        .assert()
        .success();
    invoke(&["delete-asset", "v1", "--asset-id", "2", "same", "--yes"])
        .assert()
        .code(2);
    invoke(&["download", "v1", "--asset-id", "2", "--pattern", "same"])
        .assert()
        .code(2);
    for id in ["3", "42"] {
        invoke(&["download", "v1", "--asset-id", id])
            .assert()
            .code(8);
        invoke(&["delete-asset", "v1", "--asset-id", id, "--yes"])
            .assert()
            .code(8);
        invoke(&["verify-asset", "--tag", "v1", "--asset-id", id, "copy"])
            .assert()
            .code(8);
    }
    assert!(!server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .any(|r| r.url.path().contains("assets/3")));
}

#[tokio::test]
async fn remote_verification_requires_evidence_and_never_falls_back_to_downloads() {
    let home = TempDir::new().unwrap();
    let sha = sha256_hex(b"y");
    for (status, body, ok) in [
        (
            200,
            json!({"content_sha256":sha,"content_size":1,"id":2,"release_id":7,"filename":"same"}),
            true,
        ),
        (
            200,
            json!({"content_sha256":sha,"content_size":2,"id":2,"release_id":7,"filename":"same"}),
            false,
        ),
        (
            200,
            json!({"content_sha256":sha256_hex(b"z"),"content_size":1,"id":2,"release_id":7,"filename":"same"}),
            false,
        ),
        (200, asset(2, 7, "same", b"y", Some(sha.clone())), false),
        (404, json!({"message":"missing"}), false),
    ] {
        let server = MockServer::start().await;
        mount_tag_release(&server, verify_release()).await;
        mount_assets(
            &server,
            7,
            json!([asset(2, 7, "same", b"y", Some(sha.clone()))]),
        )
        .await;
        mount_tag_source(&server, "0123456789abcdef0123456789abcdef01234567").await;
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/alice/demo/releases/assets/2"))
            .and(query_param("verify", "true"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
        let out = ifg(&server, &home)
            .args(["--json", "release", "verify", "v1", "--remote"])
            .assert();
        let out = if ok { out.success() } else { out.failure() };
        let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(
            v["remote_content"]["status"],
            if ok { "verified" } else { "failed" }
        );
        assert_eq!(v["manifest"]["status"], "ok");
        assert_eq!(v["publisher_trust"], "unverified");
        assert!(!server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .any(|r| r.url.path().ends_with("/download")));
    }
}

#[tokio::test]
async fn clobber_uses_conditional_put_without_delete_or_post_fallback() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    std::fs::write(work.path().join("same"), b"new").unwrap();
    mount_tag_release(&server, verify_release()).await;
    mount_assets(
        &server,
        7,
        json!([asset(2, 7, "same", b"old", Some(sha256_hex(b"old")))]),
    )
    .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/repos/alice/demo/releases/7/assets"))
        .and(wiremock::matchers::header("x-expected-asset-id", "2"))
        .respond_with(ResponseTemplate::new(405))
        .expect(1)
        .mount(&server)
        .await;
    for flags in [vec![], vec!["--clobber"]] {
        ifg(&server, &home)
            .current_dir(work.path())
            .args(["release", "upload", "v1", "same"])
            .args(flags)
            .assert()
            .failure();
    }
    assert!(!server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .any(|r| matches!(r.method.as_str(), "DELETE" | "POST")));
}
