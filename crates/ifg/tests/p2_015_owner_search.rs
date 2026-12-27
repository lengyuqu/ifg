use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path, path_regex, query_param},
    Mock, MockServer, Request, Respond, ResponseTemplate,
};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn cli(server: &MockServer, home: &TempDir, args: &[&str]) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_fixture")
        .env("XDG_CONFIG_HOME", home.path())
        .timeout(Duration::from_secs(70))
        .args(args);
    cmd
}

fn identity(id: i64, name: &str) -> Value {
    json!({"id":id, "result_type":"repo", "repo_owner":"alice", "repo_name":name})
}

fn listing(page: u64, total: u64, results: Vec<Value>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "applied_filters":["owner"], "page":page, "per_page":100,
        "total":total, "results":results,
    }))
}

fn repo_response(id: i64, name: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id":id, "owner_id":1, "name":name, "is_private":true,
        "default_branch":"main", "stars_count":0,"forks_count":0,
    }))
}

fn code(id: i64, total: u64) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("x-total-count", total.to_string())
        .insert_header("x-code-search-commit", SHA)
        .insert_header("x-code-search-repo-id", id.to_string())
        .insert_header("x-code-search-scoped", "true")
        .insert_header("x-code-search-source", "git")
        .insert_header("x-code-search-filters", "extension")
        .set_body_json(if total > 0 {
            json!([{"file_path":"src/main.rs","repo_id":id,"snippet":"private fixture"}])
        } else {
            json!([])
        })
}

fn owner_page(page: u64, response: impl Respond + 'static) -> Mock {
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("type", "repos"))
        .and(query_param("owner", "alice"))
        .and(query_param("per_page", "100"))
        .and(query_param("page", page.to_string()))
        .respond_with(response)
}

#[tokio::test]
async fn multi_page_owner_scope_uses_the_global_order_and_exact_prefix() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for page in [1, 2] {
        let rows = if page == 1 {
            (1..=100)
                .map(|id| identity(id, &format!("repo-{id}")))
                .collect()
        } else {
            vec![identity(101, "first")]
        };
        owner_page(page, listing(page, 101, rows))
            .expect(2)
            .mount(&server)
            .await;
    }

    fn repo_id(name: &str) -> i64 {
        if name == "first" {
            101
        } else {
            name.trim_start_matches("repo-").parse().unwrap()
        }
    }
    Mock::given(path_regex(r"^/api/v1/repos/alice/[^/]+$"))
        .respond_with(move |request: &Request| {
            // The route is /api/v1/repos/alice/{repository}.
            let name = request.url.path().rsplit('/').next().unwrap();
            repo_response(repo_id(name), name)
        })
        .expect(202)
        .mount(&server)
        .await;
    Mock::given(path_regex(r"^/api/v1/ai/repos/alice/[^/]+/search/code$"))
        .and(query_param("scoped", "true"))
        .and(query_param("allow_empty", "true"))
        .and(query_param("extension", "rs"))
        .and(query_param("limit", "1"))
        .respond_with(move |request: &Request| {
            let id = repo_id(request.url.path().rsplit('/').nth(2).unwrap());
            let total = match id {
                101 => 120,
                1 => 1,
                _ => 0,
            };
            code(id, total)
        })
        .expect(101)
        .mount(&server)
        .await;
    let output = cli(
        &server,
        &home,
        &[
            "search",
            "code",
            "fixture",
            "--owner",
            "alice",
            "--extension",
            "rs",
            "--limit",
            "1",
            "--json",
        ],
    )
    .assert()
    .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["total"], 121);
    assert_eq!(value["truncated"], false);
    assert_eq!(value["results"][0]["repository"], "alice/first");
    assert_eq!(value["results"][0]["commit_sha"], SHA);
}

#[tokio::test]
async fn invalid_owner_scopes_are_rejected_before_reading_git() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for args in [
        vec![
            "-R",
            "alice/demo",
            "search",
            "code",
            "needle",
            "--owner",
            "alice",
        ],
        vec!["search", "commits", "--owner", "alice", "-R", "alice/demo"],
        vec![
            "search",
            "code",
            "needle",
            "--owner",
            "alice",
            "--scope-repo",
            "alice/demo",
        ],
        vec!["search", "commits", "org:bob", "--owner", "alice"],
        vec!["search", "commits", "--owner", "bad/name"],
        vec![
            "search", "commits", "--owner", "alice", "--limit", "50", "--page", "3",
        ],
    ] {
        cli(&server, &home, &args).assert().code(2).stdout("");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn owner_listing_must_confirm_filter_and_complete_page_boundaries() {
    for (response, message) in [
        (
            ResponseTemplate::new(200).set_body_json(json!({"results":[],"total":0})),
            "did not confirm owner repository discovery",
        ),
        (listing(1, 129, vec![]), "128 readable repositories"),
        (
            listing(1, 2, vec![identity(1, "one")]),
            "inconsistent owner repository page",
        ),
        (
            listing(1, 2, vec![identity(1, "one"), identity(1, "two")]),
            "inconsistent owner repository page",
        ),
    ] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        owner_page(1, response).expect(1).mount(&server).await;
        let failed = cli(
            &server,
            &home,
            &["search", "commits", "--owner", "alice", "--json"],
        )
        .assert()
        .failure()
        .stdout("");
        assert!(String::from_utf8_lossy(&failed.get_output().stderr).contains(message));
    }
}

#[tokio::test]
async fn scope_change_after_single_repo_recheck_discards_buffered_hits() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let calls = AtomicUsize::new(0);
    owner_page(1, move |_: &Request| {
        if calls.fetch_add(1, Ordering::Relaxed) == 0 {
            listing(1, 1, vec![identity(1, "one")])
        } else {
            listing(1, 0, Vec::new())
        }
    })
    .expect(2)
    .mount(&server)
    .await;
    Mock::given(path("/api/v1/repos/alice/one"))
        .respond_with(repo_response(1, "one"))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/ai/repos/alice/one/search/code"))
        .respond_with(code(1, 1))
        .expect(1)
        .mount(&server)
        .await;
    let output = cli(
        &server,
        &home,
        &[
            "search", "code", "fixture", "--owner", "alice", "--items", "--jsonl",
        ],
    )
    .assert()
    .failure()
    .stdout("");
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("scope changed"));
    assert!(!stderr.contains("private fixture"));
}

#[tokio::test]
async fn truncated_commit_history_discards_the_response_even_in_item_mode() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    owner_page(1, listing(1, 1, vec![identity(1, "one")]))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/repos/alice/one"))
        .respond_with(repo_response(1, "one"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/repos/alice/one/search/commits"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "repository_id":1, "scope_guarded":true, "scan_bounded":true,
            "commits":[], "total":0, "truncated":true,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let output = cli(
        &server,
        &home,
        &["search", "commits", "--owner", "alice", "--items", "--json"],
    )
    .assert()
    .failure()
    .stdout("");
    assert!(String::from_utf8_lossy(&output.get_output().stderr).contains("history scan budget"));
}

#[tokio::test]
#[ignore = "exercises the real 30-second HTTP deadline"]
async fn owner_search_timeout_never_releases_an_earlier_repos_hits() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    owner_page(
        1,
        listing(1, 2, vec![identity(1, "one"), identity(2, "two")]),
    )
    .expect(1)
    .mount(&server)
    .await;
    for (id, name) in [(1, "one"), (2, "two")] {
        Mock::given(path(format!("/api/v1/repos/alice/{name}")))
            .respond_with(repo_response(id, name))
            .expect(1)
            .mount(&server)
            .await;
        let mut response = code(id, 1);
        if id == 2 {
            response = response.set_delay(Duration::from_secs(45));
        }
        Mock::given(path(format!("/api/v1/ai/repos/alice/{name}/search/code")))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
    }
    let output = cli(
        &server,
        &home,
        &["search", "code", "fixture", "--owner", "alice", "--json"],
    )
    .assert()
    .failure()
    .stdout("");
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(stderr.contains("network failure"));
    assert!(!stderr.contains("private fixture"));
}
