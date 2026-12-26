//! `ifg ci artifacts`, `ifg ci download` and `ifg ci artifact delete`.
//! Artifacts are resolved from the target pipeline's own list, downloads
//! stream through an exclusive temp file, and failures leave no partial file.

use std::time::Duration;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

fn command(server: &MockServer, home: &TempDir, work: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .current_dir(work.path())
        .timeout(Duration::from_secs(20))
        .args(["-R", "alice/demo"]);
    cmd
}

fn artifact(id: i64, name: &str, size: i64) -> Value {
    json!({
        "id": id,
        "job_id": 3,
        "name": name,
        "file_path": format!("artifacts/jobs/3/{id}-{name}"),
        "size": size,
        "created_at": "2026-01-01T00:00:00Z",
        "expires_at": null
    })
}

async fn mount_list(server: &MockServer, items: Value, times: u64) {
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/artifacts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(items))
        .expect(times)
        .mount(server)
        .await;
}

#[tokio::test]
async fn lists_artifacts_as_json_and_table() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let items = json!([artifact(9, "report.txt", 5)]);
    mount_list(&server, items.clone(), 2).await;

    let json_out = command(&server, &home, &work)
        .args(["ci", "artifacts", "7", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&json_out.get_output().stdout).unwrap();
    assert_eq!(value, items);

    let table = command(&server, &home, &work)
        .args(["ci", "artifacts", "7"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&table.get_output().stdout).into_owned();
    assert!(stdout.contains("report.txt"), "{stdout}");
    assert!(stdout.contains("9"), "{stdout}");
}

#[tokio::test]
async fn downloads_by_name_or_id_and_creates_target_directory_without_leftovers() {
    let payload = b"hello artifact";
    for selector in ["report.txt", "9"] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        mount_list(
            &server,
            json!([artifact(9, "report.txt", payload.len() as i64)]),
            1,
        )
        .await;
        mock_download_body(&server, 9, payload, 1).await;

        let result = command(&server, &home, &work)
            .args([
                "ci",
                "download",
                "7",
                selector,
                "--dir",
                "nested/out",
                "--json",
            ])
            .assert()
            .success();
        let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(value["id"], 9);
        assert_eq!(value["name"], "report.txt");
        assert_eq!(value["size"], payload.len());
        assert_eq!(value["pipeline_id"], 7);
        let out_dir = work.path().join("nested/out");
        let reported = work.path().join(value["path"].as_str().unwrap());
        assert_eq!(reported, out_dir.join("report.txt"));
        assert_eq!(std::fs::read(reported).unwrap(), payload);
        let names: Vec<String> = std::fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["report.txt"], "leftover files: {names:?}");
    }
}

async fn mock_download_body(server: &MockServer, id: i64, body: &[u8], times: u64) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/artifacts/{id}/download")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body.to_vec()))
        .expect(times)
        .mount(server)
        .await;
}

#[tokio::test]
async fn selector_must_belong_to_the_pipeline_and_duplicate_names_need_an_id() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();

    // Artifact 10 exists on the server but not in this pipeline's list.
    mount_list(&server, json!([artifact(9, "report.txt", 5)]), 1).await;
    let denied = command(&server, &home, &work)
        .args(["ci", "download", "7", "10", "--dir", "out"])
        .assert()
        .code(8);
    let stderr = String::from_utf8_lossy(&denied.get_output().stderr).into_owned();
    assert!(stderr.contains("no artifact '10'"), "{stderr}");
    assert!(!work.path().join("out").exists());

    // Two artifacts share a name: selecting by name is refused, by id works.
    let server = MockServer::start().await;
    mount_list(
        &server,
        json!([artifact(9, "report.txt", 5), artifact(11, "report.txt", 5)]),
        2,
    )
    .await;
    mock_download_body(&server, 11, b"hello", 1).await;
    let duplicate = command(&server, &home, &work)
        .args(["ci", "download", "7", "report.txt", "--dir", "out"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&duplicate.get_output().stderr).into_owned();
    assert!(stderr.contains("9, 11"), "{stderr}");
    assert!(!work.path().join("out/report.txt").exists());

    command(&server, &home, &work)
        .args(["ci", "download", "7", "11", "--dir", "out"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read(work.path().join("out/report.txt")).unwrap(),
        b"hello"
    );
}

#[tokio::test]
async fn size_mismatch_and_unsafe_names_leave_no_file() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    mount_list(&server, json!([artifact(9, "report.txt", 999)]), 1).await;
    mock_download_body(&server, 9, b"short", 1).await;
    let failed = command(&server, &home, &work)
        .args(["ci", "download", "7", "report.txt", "--dir", "out"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&failed.get_output().stderr).into_owned();
    assert!(stderr.contains("size mismatch"), "{stderr}");
    assert!(!work.path().join("out/report.txt").exists());
    if work.path().join("out").exists() {
        assert_eq!(
            std::fs::read_dir(work.path().join("out")).unwrap().count(),
            0
        );
    }

    // A traversal name from the server is refused before anything is written.
    let server = MockServer::start().await;
    mount_list(&server, json!([artifact(12, "../escape.txt", 4)]), 1).await;
    command(&server, &home, &work)
        .args(["ci", "download", "7", "../escape.txt", "--dir", "out"])
        .assert()
        .failure();
    assert!(!work.path().join("escape.txt").exists());
    assert!(!work.path().join("out/escape.txt").exists());
}

#[tokio::test]
async fn existing_file_needs_clobber_and_planted_part_symlink_is_not_used() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    std::fs::write(work.path().join("report.txt"), "old").unwrap();
    mount_list(&server, json!([artifact(9, "report.txt", 5)]), 2).await;
    mock_download_body(&server, 9, b"hello", 1).await;

    let refused = command(&server, &home, &work)
        .args(["ci", "download", "7", "report.txt", "--dir", "."])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    assert!(stderr.contains("--clobber"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(work.path().join("report.txt")).unwrap(),
        "old"
    );

    #[cfg(unix)]
    {
        let victim = work.path().join("victim.txt");
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, work.path().join("report.txt.part")).unwrap();
    }
    command(&server, &home, &work)
        .args(["ci", "download", "7", "report.txt", "--clobber"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read(work.path().join("report.txt")).unwrap(),
        b"hello"
    );
    #[cfg(unix)]
    assert_eq!(
        std::fs::read_to_string(work.path().join("victim.txt")).unwrap(),
        "keep"
    );
}

#[tokio::test]
async fn artifact_delete_confirms_non_interactively_and_deletes_by_pipeline_member() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    mount_list(&server, json!([artifact(9, "report.txt", 5)]), 3).await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/artifacts/9"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    for flag in [vec!["--no-input"], vec![]] {
        let refused = command(&server, &home, &work)
            .env_remove("IFG_NO_INPUT")
            .args(flag)
            .args(["ci", "artifact", "delete", "7", "report.txt"])
            .write_stdin("n\n")
            .assert()
            .code(2);
        let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
        assert!(stderr.contains("--yes"), "{stderr}");
    }

    let deleted = command(&server, &home, &work)
        .args(["ci", "artifact", "delete", "7", "9", "--yes", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&deleted.get_output().stdout).unwrap();
    assert_eq!(value["deleted"], true);
    assert_eq!(value["id"], 9);
    assert_eq!(value["pipeline_id"], 7);
}

#[tokio::test]
async fn old_server_404_is_reported_as_not_found_with_a_capability_hint() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/pipelines/7/artifacts"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "NOT_FOUND", "message": "pipeline not found"}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let result = command(&server, &home, &work)
        .args(["ci", "artifacts", "7"])
        .assert()
        .code(8);
    let stderr = String::from_utf8_lossy(&result.get_output().stderr).into_owned();
    assert!(stderr.contains("predate"), "{stderr}");
}

#[tokio::test]
async fn download_name_picks_a_literal_numeric_name_even_if_an_id_matches() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    mount_list(
        &server,
        json!([artifact(9, "other", 3), artifact(11, "9", 3)]),
        1,
    )
    .await;
    mock_download_body(&server, 11, b"abc", 1).await;
    command(&server, &home, &work)
        .args(["ci", "download", "7", "--name", "9"])
        .assert()
        .success();
    assert_eq!(std::fs::read(work.path().join("9")).unwrap(), b"abc");
    assert!(!work.path().join("other").exists());
    for extra in [vec!["9"], vec!["--pattern", "*"]] {
        command(&server, &home, &work)
            .args(["ci", "download", "7", "--name", "9"])
            .args(extra)
            .assert()
            .code(2);
    }
}
