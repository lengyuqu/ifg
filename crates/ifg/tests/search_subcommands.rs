//! `ifg search`: the legacy combined form, the per-type subcommands, the
//! `--` escape for queries spelled like a subcommand, and the filters each
//! subcommand sends.

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path, query_param},
    Mock, MockServer, ResponseTemplate,
};

fn ifg(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .current_dir(home.path());
    cmd
}

fn empty_page() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "results": [],
        "total": 0,
        "page": 1,
        "per_page": 30
    }))
}

#[tokio::test]
async fn the_legacy_form_still_searches_the_combined_scope() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("q", "demo"))
        .and(query_param("type", "all"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{"id": 1, "result_type": "repo", "title": "demo", "url": "/alice/demo"}],
            "total": 1,
            "page": 1,
            "per_page": 30
        })))
        .expect(1)
        .mount(&server)
        .await;

    let result = ifg(&server, &home)
        .args(["search", "demo", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(value["total"], 1);
    assert_eq!(value["results"][0]["url"], "/alice/demo");
}

#[tokio::test]
async fn the_legacy_type_flag_still_narrows_the_search() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("q", "demo"))
        .and(query_param("type", "issues"))
        .respond_with(empty_page())
        .expect(1)
        .mount(&server)
        .await;

    ifg(&server, &home)
        .args(["search", "demo", "--type", "issues", "--json"])
        .assert()
        .success();
}

#[tokio::test]
async fn a_query_spelled_like_a_subcommand_needs_the_escape() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("q", "code"))
        .respond_with(empty_page())
        .expect(1)
        .mount(&server)
        .await;

    // `ifg search code` means "search code"; the word needs the escape.
    ifg(&server, &home)
        .args(["search", "--json", "--", "code"])
        .assert()
        .success();
}

#[tokio::test]
async fn the_escape_composes_with_the_legacy_flags() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("q", "prs"))
        .and(query_param("type", "repos"))
        .respond_with(empty_page())
        .expect(1)
        .mount(&server)
        .await;

    ifg(&server, &home)
        .args(["search", "--type", "repos", "--json", "--", "prs"])
        .assert()
        .success();
}

#[tokio::test]
async fn a_subcommand_sends_its_own_type_and_filters() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 10, "username": "alice", "email": null, "display_name": null,
            "avatar_url": null, "is_admin": false, "created_at": "2026-01-01T00:00:00Z"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("type", "issues"))
        .and(query_param("q", "bug"))
        .and(query_param("repo", "alice/demo"))
        .and(query_param("author", "alice"))
        .and(query_param("state", "open"))
        .and(query_param("label", "bug"))
        .respond_with(empty_page())
        .expect(1)
        .mount(&server)
        .await;

    ifg(&server, &home)
        .args([
            "search",
            "issues",
            "bug",
            "--repo",
            "alice/demo",
            "--author",
            "@me",
            "--state",
            "open",
            "--label",
            "bug",
            "--json",
        ])
        .assert()
        .success();
}

#[tokio::test]
async fn pull_request_search_can_ask_for_merged_only() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("type", "prs"))
        .and(query_param("state", "merged"))
        .respond_with(empty_page())
        .expect(1)
        .mount(&server)
        .await;

    ifg(&server, &home)
        .args(["search", "prs", "fix", "--state", "merged", "--json"])
        .assert()
        .success();
}

#[tokio::test]
async fn the_combined_scope_does_not_gain_pull_requests_or_code() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    // `all` must keep meaning repositories, issues and wiki: adding a type
    // would change every existing caller's result set.
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("type", "all"))
        .respond_with(empty_page())
        .expect(1)
        .mount(&server)
        .await;

    ifg(&server, &home)
        .args(["search", "needle", "--json"])
        .assert()
        .success();
}

#[tokio::test]
async fn commit_search_hits_the_repository_scoped_endpoint() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/search/commits"))
        .and(query_param("q", "fix"))
        .and(query_param("ref", "main"))
        .and(query_param("limit", "10"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ref": "main",
            "commit_sha": "a".repeat(40),
            "commits": [{
                "sha": "b".repeat(40),
                "message": "fix the thing",
                "author": "Alice",
                "author_email": "alice@example.com",
                "date": "2026-12-21T00:00:00+00:00",
                "parents": []
            }],
            "total": 1,
            "limit": 10,
            "offset": 0,
            "truncated": false
        })))
        .expect(1)
        .mount(&server)
        .await;

    let result = ifg(&server, &home)
        .args([
            "-R",
            "alice/demo",
            "search",
            "commits",
            "fix",
            "--ref",
            "main",
            "--limit",
            "10",
            "--json",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(value["total"], 1);
    assert_eq!(value["commits"][0]["message"], "fix the thing");
}

#[tokio::test]
async fn code_search_hits_the_repository_scoped_endpoint() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/ai/repos/alice/demo/search/code"))
        .and(query_param("q", "needle"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-total-count", "1")
                .set_body_json(json!([{
                    "repo_id": 1,
                    "file_path": "src/lib.rs",
                    "file_name": "lib.rs",
                    "language": "Rust",
                    "snippet": "let needle = 1;"
                }])),
        )
        .expect(1)
        .mount(&server)
        .await;

    let result = ifg(&server, &home)
        .args(["-R", "alice/demo", "search", "code", "needle", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(value[0]["file_path"], "src/lib.rs");
}

#[tokio::test]
async fn code_search_without_a_repository_fails_before_any_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    // No mock is mounted: any request would surface as a transport error.
    let result = ifg(&server, &home)
        .args(["search", "code", "needle"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&result.get_output().stderr).to_string();
    assert!(
        stderr.contains("repository") || stderr.contains("IronForge host"),
        "{stderr}"
    );
}

#[tokio::test]
async fn a_limit_above_one_page_keeps_paging() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for page in [1, 2] {
        let count = if page == 1 { 100 } else { 50 };
        let hits: Vec<Value> = (0..count)
            .map(|n| json!({"id": (page - 1) * 100 + n, "result_type": "repo", "title": "demo"}))
            .collect();
        Mock::given(method("GET"))
            .and(path("/api/v1/search"))
            .and(query_param("page", page.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": hits,
                "total": 150,
                "page": page,
                "per_page": 100
            })))
            .expect(1)
            .mount(&server)
            .await;
    }

    let result = ifg(&server, &home)
        .args(["search", "demo", "--limit", "150", "--json"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(value["results"].as_array().unwrap().len(), 150);
    assert_eq!(value["total"], 150);
}

#[tokio::test]
async fn a_subcommand_rejects_a_filter_its_type_does_not_have() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    // `--label` belongs to issues and pull requests, not repositories.
    let result = ifg(&server, &home)
        .args(["search", "repos", "demo", "--label", "bug"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&result.get_output().stderr).to_string();
    assert!(stderr.contains("--label"), "{stderr}");
}

#[tokio::test]
async fn file_filters_and_git_tree_are_separate_from_the_query() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for (source, extra) in [("git", vec!["--ref", "feature/a"]), ("index", vec![])] {
        Mock::given(method("GET"))
            .and(path("/api/v1/ai/repos/alice/demo/search/code"))
            .and(query_param("q", "needle"))
            .and(query_param("source", source))
            .and(query_param("path", "src dir"))
            .and(query_param("language", "rust"))
            .and(query_param("filename", "lib.rs"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-code-search-source", source)
                    .set_body_json(json!([])),
            )
            .expect(1)
            .mount(&server)
            .await;
        ifg(&server, &home)
            .args([
                "-R",
                "alice/demo",
                "search",
                "code",
                "needle",
                "--path",
                "src dir",
                "--filename",
                "lib.rs",
                "--language",
                "rust",
                "--json",
            ])
            .args(extra)
            .assert()
            .success();
    }
}

#[tokio::test]
async fn old_servers_cannot_silently_drop_code_filters() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    ifg(&server, &home)
        .args([
            "-R",
            "alice/demo",
            "search",
            "code",
            "needle",
            "--path",
            "src",
        ])
        .assert()
        .failure();
}

#[tokio::test]
async fn global_repository_flag_works_before_or_after_search_commands() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(path("/api/v1/search"))
        .and(query_param("repo", "alice/demo"))
        .respond_with(empty_page())
        .expect(3)
        .mount(&server)
        .await;
    for args in [
        ["-R", "alice/demo", "search", "issues", "needle"],
        ["search", "issues", "needle", "-R", "alice/demo"],
        ["search", "--repo", "alice/demo", "issues", "needle"],
    ] {
        ifg(&server, &home).args(args).assert().success();
    }
    Mock::given(path("/api/v1/ai/repos/alice/demo/search/code"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(&server)
        .await;
    ifg(&server, &home)
        .args(["search", "code", "needle", "-R", "alice/demo"])
        .assert()
        .success();
}

#[tokio::test]
async fn exact_commit_filters_require_individual_acknowledgement_even_for_no_hits() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let hash = "a".repeat(40);
    let tree = "b".repeat(40);
    let flags = [
        "hash",
        "tree",
        "author_name",
        "committer_name",
        "committer_email",
    ];
    for (i, q) in ["confirmed", "ignored"].iter().enumerate() {
        Mock::given(method("GET"))
            .and(path("/api/v1/repos/alice/demo/search/commits"))
            .and(query_param("q", *q))
            .and(query_param("hash", hash.as_str()))
            .and(query_param("tree", tree.as_str()))
            .and(query_param("author_name", "Jane Doe"))
            .and(query_param("committer_name", "Anne & Bob"))
            .and(query_param("committer_email", "dev+bot@example.invalid"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "commits": [], "total": 0, "applied_filters": &flags[..5-i]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let output = ifg(&server, &home)
            .args([
                "-R",
                "alice/demo",
                "search",
                "commits",
                q,
                "--hash",
                &hash,
                "--tree",
                &tree,
                "--author-name",
                "Jane Doe",
                "--committer-name",
                "Anne & Bob",
                "--committer-email",
                "dev+bot@example.invalid",
                "--json",
            ])
            .output()
            .unwrap();
        if i == 0 {
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let page: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(page["total"], 0);
        } else {
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            assert!(String::from_utf8_lossy(&output.stderr).contains("--committer-email"));
        }
    }
}
