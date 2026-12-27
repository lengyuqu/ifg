//! CLI compatibility and all-or-nothing list query output.

use assert_cmd::Command;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;
use wiremock::{
    matchers::{path, query_param},
    Mock, MockServer, ResponseTemplate,
};

fn cli(server: &MockServer, home: &TempDir, args: &[&str]) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(home.path())
        .env("IRONFORGE_CONFIG_DIR", home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .args(args);
    cmd
}

fn acknowledged(data: Value) -> Value {
    json!({
        "data": [data],
        "repository_id": 12,
        "applied_filters": ["advanced_query_v1"],
        "pagination": {"page":1, "per_page":30, "total":1, "total_pages":1, "has_next":false, "has_prev":false}
    })
}

#[tokio::test]
async fn issue_list_query_refuses_legacy_server_and_keeps_literal_search() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let row = json!({"repo_id":12, "id":1, "number":1, "unknown":23});
    let body = json!({
        "data": [row],
        "pagination": {"page":1, "per_page":30, "total":1, "total_pages":1, "has_next":false, "has_prev":false}
    });
    for key in ["q", "query"] {
        Mock::given(path("/api/v1/repos/owner/repo/issues"))
            .and(query_param(key, "is:open"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .expect(1)
            .mount(&server)
            .await;
    }
    let literal = cli(
        &server,
        &home,
        &[
            "issue",
            "list",
            "-R",
            "owner/repo",
            "-S",
            "is:open",
            "--json",
        ],
    )
    .assert()
    .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&literal.get_output().stdout).unwrap(),
        json!([row])
    );
    let unsupported = cli(
        &server,
        &home,
        &[
            "issue",
            "list",
            "-R",
            "owner/repo",
            "--query",
            "is:open",
            "--json",
        ],
    )
    .assert()
    .failure()
    .stdout("");
    assert!(String::from_utf8_lossy(&unsupported.get_output().stderr)
        .contains("server did not confirm"));
}

#[tokio::test]
async fn pr_list_rechecks_when_access_is_revoked_or_search_times_out() {
    for status in [403, 503] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        let page = acknowledged(json!({"repo_id":12,"id":1,"number":1,"custom":"private"}));
        let calls = AtomicUsize::new(0);
        Mock::given(path("/api/v1/repos/owner/private/pulls"))
            .and(query_param("query", "is:open"))
            .respond_with(move |_: &wiremock::Request| {
                if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                    ResponseTemplate::new(200).set_body_json(&page)
                } else {
                    ResponseTemplate::new(status)
                }
            })
            .mount(&server)
            .await;
        cli(
            &server,
            &home,
            &[
                "pr",
                "list",
                "-R",
                "owner/private",
                "--query",
                "is:open",
                "--json",
            ],
        )
        .assert()
        .failure()
        .stdout("");
    }
}

#[tokio::test]
async fn issue_mention_preserves_raw_array_and_search_requires_mixed_confirmation() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let row = json!({"repo_id":12,"id":1,"number":1,"unknown":23});
    Mock::given(path("/api/v1/repos/owner/repo/issues"))
        .and(query_param("mention", "@me"))
        .and(query_param("state", "open"))
        .respond_with(ResponseTemplate::new(200).set_body_json(acknowledged(row.clone())))
        .expect(2)
        .mount(&server)
        .await;

    let output = cli(
        &server,
        &home,
        &[
            "issue",
            "list",
            "-R",
            "owner/repo",
            "--mention",
            "@me",
            "--json",
        ],
    )
    .assert()
    .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.get_output().stdout).unwrap(),
        json!([row])
    );

    Mock::given(path("/api/v1/search"))
        .and(query_param("include_prs", "true"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"results":[],"total":0,"page":1,"per_page":30})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let unsupported = cli(
        &server,
        &home,
        &["search", "issues", "is:open", "--include-prs", "--json"],
    )
    .assert()
    .failure()
    .stdout("");
    assert!(String::from_utf8_lossy(&unsupported.get_output().stderr).contains("include-prs"));
}
