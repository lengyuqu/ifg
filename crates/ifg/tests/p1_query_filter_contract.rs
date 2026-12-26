//! Compatibility and paging failures suppress results for advanced filters.

use assert_cmd::Command;
use serde_json::json;
use tempfile::TempDir;
use wiremock::{
    matchers::{path, query_param},
    Mock, MockServer, ResponseTemplate,
};

fn cli(server: &MockServer, temp: &TempDir, args: &[&str]) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .current_dir(temp.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "fixture-token")
        .env("IRONFORGE_CONFIG_DIR", temp.path())
        .args(args);
    command
}

#[tokio::test]
async fn an_old_server_cannot_silently_ignore_new_filters() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(path("/api/v1/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results":[{"id":1,"title":"Unexpected"}],"total":1,"page":1,"per_page":30,
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/users/me/work-items"))
        .and(query_param("exclude", "alice/demo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data":[{"owner":"alice","repo":"demo"}],"pagination":{"total":1,"has_next":false},
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/users/me/work"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/ai/repos/alice/demo/search/code"))
        .and(query_param("extension", "rs"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-code-search-source", "git")
                .set_body_json(json!([{"file_path":"not-rust.py"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/repos/alice/demo/search/commits"))
        .and(query_param("author_email", "owner@example.invalid"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"commits":[],"total":0})))
        .expect(1)
        .mount(&server)
        .await;

    for (args, flag) in [
        (
            &["search", "issues", "--locked=false", "--json"][..],
            "--locked",
        ),
        (&["search", "repos", "--size", "10", "--json"][..], "--size"),
        (
            &["status", "--exclude", "alice/demo", "--json"][..],
            "--exclude",
        ),
        (
            &[
                "-R",
                "alice/demo",
                "search",
                "code",
                "needle",
                "--extension",
                "rs",
                "--json",
            ][..],
            "--extension",
        ),
        (
            &[
                "-R",
                "alice/demo",
                "search",
                "commits",
                "--author-email",
                "owner@example.invalid",
                "--json",
            ][..],
            "--author-email",
        ),
    ] {
        let output = cli(&server, &home, args).output().unwrap();
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains(flag) && error.contains("upgrade IronForge"),
            "{args:?}: {error}"
        );
    }
}

#[tokio::test]
async fn project_search_rechecks_all_pages_and_refuses_changed_access() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let requests = AtomicUsize::new(0);
    Mock::given(path("/api/v1/search"))
        .and(query_param("q", "project:42"))
        .respond_with(move |request: &wiremock::Request| {
            let index = requests.fetch_add(1, Ordering::SeqCst);
            let page = request
                .url
                .query_pairs()
                .find(|(key, _)| key == "page")
                .unwrap()
                .1;
            let hit = |id| json!({"id":id,"title":"Visible before revocation"});
            let rows = match (index, page.as_ref()) {
                (0, "1") => (1..=100).map(hit).collect::<Vec<_>>(),
                (1, "2") => vec![hit(101)],
                (2, "1") => {
                    return ResponseTemplate::new(403).set_body_json(
                        json!({"error":{"code":"FORBIDDEN","message":"Grant revoked"}}),
                    );
                }
                _ => panic!("unexpected page request"),
            };
            ResponseTemplate::new(200).set_body_json(json!({
                "results":rows,"total":101,"page":page,"per_page":100,"applied_filters":["project"],
            }))
        })
        .expect(3)
        .mount(&server)
        .await;
    let output = cli(
        &server,
        &home,
        &[
            "search",
            "issues",
            "project:42",
            "--limit",
            "101",
            "--jsonl",
            "--items",
        ],
    )
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(4));
    assert!(output.stdout.is_empty());
}
