mod api_ext_support;

use api_ext_support::{anonymous, stderr_text, stdout_text, with_token};
use assert_cmd::assert::Assert;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn refused(assert: Assert, hint: &str, withheld: &str, machine: bool) {
    let assert = assert.code(2).stdout("");
    let stderr = stderr_text(assert.get_output());
    assert!(stderr.contains(hint), "{stderr}");
    assert!(!stderr.contains(withheld), "{stderr}");
    let report = serde_json::from_str::<Value>(stderr.lines().last().unwrap()).ok();
    assert_eq!(report.is_some(), machine, "{stderr}");
    if let Some(report) = report {
        assert_eq!(report["error"]["kind"], "usage");
        assert!(report["error"]["message"].as_str().unwrap().contains(hint));
        assert_eq!(report["error"]["retryable"], false);
    }
}

#[tokio::test]
async fn strict_refusals_precede_dispatch_and_keep_machine_errors_on_stderr() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let cli = || with_token(&server, &home, "ifp_test");
    refused(
        cli()
            .args([
                "--strict-gh",
                "issue",
                "create",
                "--editor",
                "-q.private_field",
            ])
            .assert(),
        "--jq EXPRESSION",
        "private_field",
        false,
    );
    refused(
        cli()
            .args(["issue", "--strict-gh", "list", "-q", ".[].private_field"])
            .assert(),
        "--jq EXPRESSION",
        "private_field",
        false,
    );
    refused(
        cli()
            .args([
                "api",
                "{owner}/{repo}",
                "-Ffield=@missing-private-file",
                "--input",
                "-",
                "--strict-gh",
                "--json",
            ])
            .assert(),
        "-X GET",
        "missing-private-file",
        true,
    );
    for flag in ["-f", "-F", "--field", "--typed-field", "--raw-field"] {
        refused(
            cli()
                .args([
                    "api",
                    "users/me",
                    flag,
                    "title=private_value",
                    "--strict-gh",
                ])
                .assert(),
            "-X POST",
            "private_value",
            false,
        );
    }
    refused(
        cli()
            .args([
                "api",
                "users/me",
                "--field=title=private_value",
                "--strict-gh",
                "-q",
                ".private_field",
            ])
            .assert(),
        "--jq EXPRESSION",
        "private_",
        false,
    );
    refused(
        cli()
            .args([
                "issue",
                "list",
                "--strict-gh",
                "-S",
                "noise label:\"private value\"",
                "--fields",
                "number",
            ])
            .assert(),
        "ifg issue list --query QUERY",
        "private value",
        true,
    );
    refused(
        cli()
            .args([
                "pr",
                "list",
                "--search=checks:success reviewed-by:private_user",
                "--strict-gh",
            ])
            .assert(),
        "ifg pr list --query QUERY",
        "private_user",
        false,
    );
    let syntax = cli()
        .args([
            "issue",
            "list",
            "--strict-gh",
            "-S",
            "is:closed",
            "--limit",
            "bad",
        ])
        .assert()
        .code(2)
        .stdout("");
    let stderr = stderr_text(syntax.get_output());
    assert!(stderr.contains("invalid value"), "{stderr}");
    assert!(!stderr.contains("advanced search qualifiers"), "{stderr}");
    cli().args(["--strict-gh", "--help"]).assert().success();
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn misused_json_fields_match_the_parsed_command_and_do_not_echo_values() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let cli = || anonymous(&server, &home);
    cli()
        .args(["alias", "set", "ls-issues", "issue list"])
        .assert()
        .success();
    for args in [
        &["issue", "list", "--json", "private_field,title"][..],
        &[
            "--json",
            "private_field,title",
            "issue",
            "list",
            "--strict-gh",
        ],
        &["issue", "--json=private_field,title", "list", "--strict-gh"],
        &["--strict-gh", "ls-issues", "--json", "private_field,title"],
        &["--json", "private_field,title", "ls-issues"],
        &["api", "users/me", "--json", "private_field"],
        &["issue", "view", "--json", "private_field,title", "7"],
    ] {
        refused(
            cli().args(args).assert(),
            "--fields FIELDS",
            "private_field",
            true,
        );
    }
    refused(
        cli()
            .args([
                "issue",
                "list",
                "--strict-gh",
                "--json",
                "private_field,title",
                "-q",
                ".[].private_field",
            ])
            .assert(),
        "--fields FIELDS --jq EXPRESSION",
        "private_field",
        true,
    );
    refused(
        cli()
            .args([
                "--fields",
                "number",
                "--strict-gh",
                "ls-issues",
                "-Sis:closed",
            ])
            .assert(),
        "ifg issue list --query QUERY",
        "is:closed",
        true,
    );
    let escaped = cli()
        .args(["issue", "list", "--json", "--", "title,number"])
        .assert()
        .code(2);
    assert!(!stderr_text(escaped.get_output()).contains("--fields FIELDS"));
    assert!(server.received_requests().await.unwrap().is_empty());

    cli()
        .args(["alias", "set", "api-get", "api"])
        .assert()
        .success();
    Mock::given(path("/api/v1/notifications"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
        .expect(1)
        .mount(&server)
        .await;
    let out = cli()
        .args(["--strict-gh", "--json", "api-get", "notifications"])
        .assert()
        .success()
        .stderr("");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap(),
        json!({"ok":true})
    );
}

#[tokio::test]
async fn legitimate_positionals_and_template_output_keep_their_meanings() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let cli = || with_token(&server, &home, "ifp_test");
    let issue = json!({"id":42, "number":7, "title":"A title"});
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/owner/demo/issues/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&issue))
        .expect(4)
        .mount(&server)
        .await;
    for (flags, expected) in [
        (&["-q", ".number"][..], ".number\n"),
        (&["--strict-gh", "-q", "{{.number}}"], "7\n"),
        (&["--strict-gh", "-q", ".private path"], ".private path\n"),
        (&["--strict-gh", "--json"], ""),
    ] {
        let mut command = cli();
        command
            .args(["issue", "view", "-R", "owner/demo"])
            .args(flags)
            .args(["--", "7"]);
        let output = command.assert().success().stderr("");
        if expected.is_empty() {
            assert_eq!(
                serde_json::from_str::<Value>(&stdout_text(output.get_output())).unwrap(),
                issue
            );
        } else {
            output.stdout(expected);
        }
    }

    for (endpoint, args) in [
        (
            "users/me",
            &["--strict-gh", "api", "--json", "users/me"][..],
        ),
        ("--strict-gh", &["api", "--", "--strict-gh"]),
    ] {
        Mock::given(path(format!("/api/v1/{endpoint}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
            .expect(1)
            .mount(&server)
            .await;
        let out = cli().args(args).assert().success().stderr("");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap(),
            json!({"ok":true})
        );
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 6);
}

#[tokio::test]
async fn raw_and_typed_fields_keep_get_queries_and_explicit_post_bodies() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let cli = || with_token(&server, &home, "ifp_test");
    for verb in ["GET", "POST"] {
        Mock::given(method(verb))
            .and(path("/api/v1/items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
            .expect(if verb == "GET" { 2 } else { 1 })
            .mount(&server)
            .await;
    }
    cli()
        .args(["api", "items", "-f", "name=ready", "-F", "open=true"])
        .assert()
        .success()
        .stdout("{\"ok\":true}")
        .stderr("");
    cli()
        .args([
            "api",
            "items",
            "--strict-gh",
            "--method=GET",
            "--field",
            "name=ready",
            "--typed-field",
            "open=true",
        ])
        .assert()
        .success()
        .stdout("{\"ok\":true}")
        .stderr("");
    cli()
        .args([
            "--strict-gh",
            "api",
            "items",
            "-XPOST",
            "--raw-field",
            "name=ready",
            "-F",
            "open=true",
        ])
        .assert()
        .success()
        .stdout("{\"ok\":true}")
        .stderr("");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    for request in &requests[..2] {
        assert_eq!(request.url.query(), Some("name=ready&open=true"));
        assert!(request.body.is_empty());
    }
    assert!(requests[2].url.query().is_none());
    assert_eq!(
        serde_json::from_slice::<Value>(&requests[2].body).unwrap(),
        json!({"name":"ready","open":true})
    );
}

#[tokio::test]
async fn list_search_keeps_literal_queries_and_explicit_advanced_queries() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let cli = || with_token(&server, &home, "ifp_test");
    let row = json!({"repo_id":12, "id":1, "number":1, "title":"Demo"});
    let page = json!({
        "data":[row], "repository_id":12, "applied_filters":["advanced_query_v1","q"],
        "pagination":{"total":1,"page":1,"per_page":30,"total_pages":1,"has_next":false,"has_prev":false}
    });
    for (command, route) in [("issue", "issues"), ("pr", "pulls")] {
        for (key, value, count) in [
            ("q", "is:closed", 1),
            ("q", "error: https://host/route \"is:closed\" state:", 1),
            ("query", "is:closed", 2),
        ] {
            Mock::given(path(format!("/api/v1/repos/owner/demo/{route}")))
                .and(query_param(key, value))
                .respond_with(ResponseTemplate::new(200).set_body_json(&page))
                .expect(count)
                .mount(&server)
                .await;
            let mut invocation = cli();
            invocation.args([
                command,
                "list",
                "-R",
                "owner/demo",
                "--fields",
                "number,title",
            ]);
            if key == "query" || value != "is:closed" {
                invocation.arg("--strict-gh");
            }
            invocation.args([if key == "q" { "-S" } else { "--query" }, value]);
            let out = invocation.assert().success().stderr("");
            assert_eq!(
                serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap(),
                json!([{"number":1,"title":"Demo"}])
            );
        }
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 8);
}

#[test]
fn schema_help_and_completion_advertise_the_migration_flags() {
    let cli = api_ext_support::bin;
    let output = cli().args(["schema", "api"]).assert().success().stderr("");
    let schema: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    let flag = schema["global_args"]
        .as_array()
        .unwrap()
        .iter()
        .find(|arg| arg["long"] == "--strict-gh")
        .unwrap();
    assert_eq!(flag["takes_value"], false);
    let field = schema["commands"][0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .find(|arg| arg["long"] == "--field")
        .unwrap();
    assert_eq!(field["aliases"], json!(["--raw-field"]));
    for args in [["api", "--help"], ["completions", "bash"]] {
        let out = cli().args(args).assert().success();
        let stdout = stdout_text(out.get_output());
        assert!(stdout.contains("--strict-gh") && stdout.contains("--raw-field"));
    }
}
