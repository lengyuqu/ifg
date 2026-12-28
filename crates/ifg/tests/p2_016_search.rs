//! Repository facets for item search, exact commit filters and compatibility.

use std::sync::atomic::{AtomicUsize, Ordering};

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

#[tokio::test]
async fn combined_repository_facets_are_saved_and_replayed_with_the_same_scope() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 10, "username": "alice", "email": null, "display_name": null,
            "avatar_url": null, "is_admin": false, "created_at": "2026-01-01T00:00:00Z"
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("type", "issues"))
        .and(query_param("include_prs", "true"))
        .and(query_param("repo", "alice/demo"))
        .and(query_param("q", "state:open"))
        .and(query_param("owner", "alice"))
        .and(query_param("visibility", "private"))
        .and(query_param("language", "JavaScript (JSX)"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [
                {"id":1,"result_type":"issue","repo_owner":"Alice","repo_name":"demo"},
                {"id":1,"result_type":"pull","repo_owner":"Alice","repo_name":"demo"},
            ],
            "total":2,"page":1,"per_page":30,
            "applied_filters":["include_prs","owner","visibility","repo_language"],
        })))
        .expect(4)
        .mount(&server)
        .await;

    let original = ifg(&server, &home)
        .args([
            "-R",
            "alice/demo",
            "search",
            "issues",
            "state:open",
            "--include-prs",
            "--owner",
            "alice",
            "--visibility",
            " PRIVATE ",
            "--language",
            " JavaScript (JSX) ",
            "--save-filter",
            "facet",
            "--json",
        ])
        .assert()
        .success();
    let replay = ifg(&server, &home)
        .args(["search", "issues", "--use-filter", "FACET", "--json"])
        .assert()
        .success();
    assert_eq!(original.get_output().stdout, replay.get_output().stdout);
    ifg(&server, &home)
        .args([
            "search",
            "issues",
            "--use-filter",
            "facet",
            "--visibility",
            "public",
            "--json",
        ])
        .assert()
        .code(2)
        .stdout("");
}

#[tokio::test]
async fn repository_facets_require_acknowledgement_for_flags_and_qualifiers() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results":[],"total":0,"page":1,"per_page":30,
        })))
        .expect(4)
        .mount(&server)
        .await;
    for (args, missing) in [
        (vec!["issues", "--visibility", "public"], "--visibility"),
        (vec!["prs", "--language", "Rust"], "--language"),
        (
            vec!["ViSiBiLiTy:\"private\"", "--type", "issue"],
            "--visibility",
        ),
        (
            vec!["language:\"JavaScript (JSX)\"", "--type", "pulls"],
            "--language",
        ),
    ] {
        let result = ifg(&server, &home)
            .args(["--json", "search"])
            .args(args)
            .assert()
            .code(1)
            .stdout("");
        let message = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(
            message.contains(&format!("did not confirm {missing}")),
            "{message}"
        );
    }
}

#[tokio::test]
async fn filtered_pagination_requires_confirmation_and_rechecks_before_writing() {
    for case in ["stable", "missing acknowledgement", "changed row"] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        let first: Vec<_> = (1..=100)
            .map(|id| json!({"id":id,"result_type":"pull","title":"match"}))
            .collect();
        Mock::given(method("GET"))
            .and(path("/api/v1/search"))
            .and(query_param("visibility", "private"))
            .and(query_param("q", "language:Rust"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results":first,"total":101,"page":1,"per_page":100,
                "applied_filters":["visibility","repo_language"],
            })))
            .expect(if case == "missing acknowledgement" {
                1
            } else {
                2
            })
            .mount(&server)
            .await;
        let second = AtomicUsize::new(0);
        Mock::given(method("GET"))
            .and(path("/api/v1/search"))
            .and(query_param("visibility", "private"))
            .and(query_param("q", "language:Rust"))
            .and(query_param("page", "2"))
            .respond_with(move |_: &wiremock::Request| {
                let recheck = second.fetch_add(1, Ordering::Relaxed) == 1;
                let title = if recheck && case == "changed row" {
                    "updated"
                } else {
                    "match"
                };
                let mut body = json!({
                    "results":[{"id":101,"result_type":"pull","title":title}],
                    "total":101,"page":2,"per_page":100,"applied_filters":["visibility"],
                });
                if case != "missing acknowledgement" {
                    body["applied_filters"] = json!(["visibility", "repo_language"]);
                }
                ResponseTemplate::new(200).set_body_json(body)
            })
            .expect(if case == "missing acknowledgement" {
                1
            } else {
                2
            })
            .mount(&server)
            .await;
        let result = ifg(&server, &home)
            .args([
                "search",
                "prs",
                "language:Rust",
                "--visibility",
                "private",
                "--limit",
                "101",
                "--items",
                "--json",
            ])
            .assert();
        if case == "stable" {
            let result = result.success();
            let rows: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
            assert_eq!(rows.as_array().unwrap().len(), 101);
            assert_eq!(rows[100]["id"], 101);
        } else {
            result.code(1).stdout("");
        }
    }
}

#[tokio::test]
async fn invalid_flags_are_usage_errors_without_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let oversized = "é".repeat(128);
    for (subcommand, flag, value) in [
        ("issues", "--visibility", "internal"),
        ("prs", "--visibility", "  "),
        ("issues", "--language", ""),
        ("prs", "--language", "  "),
        ("issues", "--language", "Rust\tGo"),
        ("prs", "--language", oversized.as_str()),
        ("commits", "--hash", "f1234a"),
        ("commits", "--tree", &"z".repeat(40)),
        ("commits", "--author-name", "  "),
        ("commits", "--committer-name", "First\nLast"),
        ("commits", "--committer-email", oversized.as_str()),
    ] {
        ifg(&server, &home)
            .args([
                "-R",
                "alice/demo",
                "search",
                subcommand,
                flag,
                value,
                "--json",
            ])
            .assert()
            .code(2)
            .stdout("");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[test]
fn schema_exposes_search_flags_on_their_commands() {
    let home = TempDir::new().unwrap();
    for (name, flags) in [
        ("issues", &["--visibility", "--language"][..]),
        ("prs", &["--visibility", "--language"][..]),
        (
            "commits",
            &[
                "--hash",
                "--tree",
                "--author-name",
                "--committer-name",
                "--committer-email",
            ][..],
        ),
    ] {
        let result = Command::cargo_bin("ifg")
            .unwrap()
            .current_dir(home.path())
            .args(["schema", "search", name])
            .assert()
            .success();
        let schema: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        let args = schema["commands"][0]["args"].as_array().unwrap();
        for flag in flags {
            assert!(args.iter().any(|arg| arg["long"] == *flag), "{name} {flag}");
        }
    }
}
