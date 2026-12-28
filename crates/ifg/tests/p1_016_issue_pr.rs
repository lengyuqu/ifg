use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn ifg(home: &TempDir, uri: &str) -> Command {
    let mut command = Command::cargo_bin("ifg").unwrap();
    command
        .current_dir(home.path())
        .env("IRONFORGE_CONFIG_DIR", home.path())
        .env("IRONFORGE_URL", uri)
        .env("IRONFORGE_PAT", "ifp_mock")
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .arg("--no-input");
    command
}

#[tokio::test]
async fn issue_url_supports_deployment_prefix_trailing_slash_and_fragment() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let base = format!("{}/forge", server.uri());
    let url = format!("{base}/alice/demo/issues/7/?from=list#issuecomment-11");

    Mock::given(method("GET"))
        .and(path("/forge/api/v1/repos/alice/demo/issues/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"number":7})))
        .expect(2)
        .mount(&server)
        .await;

    ifg(&home, &base)
        .args(["issue", "view", &url, "--json"])
        .assert()
        .success();

    let remote = format!("{base}/git/alice/demo.git");
    ifg(&home, &base)
        .args(["-R", &remote, "issue", "view", &url, "--json"])
        .assert()
        .success();
}

#[tokio::test]
async fn invalid_targets_and_batch_conflicts_send_no_requests() {
    let server = MockServer::start().await;
    let other_server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let base = server.uri();
    let good = format!("{base}/alice/demo/issues/2");
    let wrong_repo = format!("{base}/alice/other/issues/3");
    let wrong_host = format!("{}/alice/demo/issues/3", other_server.uri());
    let wrong_base = format!("{base}/wrong-base/alice/demo/issues/3");
    let wrong_remote = format!("{}/git/alice/demo.git", other_server.uri());

    for target in [
        "0".to_owned(),
        "-1".to_owned(),
        "9223372036854775808".to_owned(),
        "not-an-issue".to_owned(),
        format!("{base}/alice/demo/issues/0"),
        format!("{base}/alice/demo/issues/-1"),
        format!("{base}/alice/demo/issues/9223372036854775808"),
        format!("{base}/alice/demo/issues/2/child"),
        format!("{base}/alice/demo/pulls/2"),
        format!("{base}/alice/demo/issues/2//"),
        format!("{base}/alice/other/../demo/issues/2"),
        format!("{base}/alice/demo%2Fother/issues/2"),
    ] {
        ifg(&home, &base)
            .args([
                "-R",
                "alice/demo",
                "issue",
                "edit",
                "1",
                &target,
                "--title",
                "wrong",
            ])
            .assert()
            .code(2);
    }

    for args in [
        vec!["issue", "edit", "1", &good, &wrong_repo, "--title", "wrong"],
        vec!["issue", "edit", "1", &good, &wrong_host, "--title", "wrong"],
        vec!["issue", "edit", "1", &good, &wrong_base, "--title", "wrong"],
        vec!["issue", "edit", "1", &good, "2", "--title", "wrong"],
        vec![
            "-R",
            "alice/other",
            "issue",
            "edit",
            "1",
            &good,
            "--title",
            "wrong",
        ],
        vec![
            "-R",
            &wrong_remote,
            "issue",
            "edit",
            "1",
            &good,
            "--title",
            "wrong",
        ],
        vec![
            "--host",
            &other_server.uri(),
            "issue",
            "edit",
            "1",
            &good,
            "--title",
            "wrong",
        ],
        vec!["issue", "edit", "1", &good, "--add-blocking", &wrong_repo],
        vec![
            "-R",
            "alice/demo",
            "issue",
            "create",
            "--title",
            "wrong",
            "--blocking",
            &wrong_host,
        ],
    ] {
        ifg(&home, &base).args(args).assert().code(2);
    }

    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(other_server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn unsupported_web_modes_fail_before_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();

    for args in [
        vec!["issue", "list", "--web", "--label", "one,two"],
        vec!["issue", "list", "--web", "--author", "alice"],
        vec!["issue", "list", "--web", "--type", "bug"],
        vec!["issue", "list", "--web", "--mention", "alice"],
        vec!["issue", "list", "--web", "--query", "is:open"],
        vec!["issue", "list", "--web", "-L", "2"],
        vec!["issue", "list", "--web", "--json"],
        vec!["pr", "list", "--web", "--state", "all"],
        vec!["pr", "list", "--web", "--head", "feature"],
        vec!["pr", "list", "--web", "--draft=false"],
        vec!["pr", "list", "--web", "--fields", "number"],
        vec!["pr", "diff", "7", "--web", "--exclude", "generated/*"],
        vec!["pr", "diff", "7", "--web", "--name-only"],
        vec!["pr", "diff", "7", "--web", "--patch"],
        vec!["pr", "diff", "7", "--web", "--json"],
    ] {
        ifg(&home, &server.uri())
            .args(["-R", "alice/demo"])
            .args(args)
            .assert()
            .code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn web_prints_the_route_and_warns_when_the_opener_is_absent() {
    let home = TempDir::new().unwrap();
    let base = "http://127.0.0.1:9/forge";

    for (args, expected) in [
        (
            vec!["issue", "list", "-w", "--state", "all", "-S", "fix & ship"],
            "/issues?state=all&q=fix+%26+ship",
        ),
        (
            vec!["pr", "list", "--web", "--state", "merged"],
            "/pulls?state=merged",
        ),
        (vec!["pr", "diff", "7", "-w"], "/pulls/7?tab=changes"),
    ] {
        let output = ifg(&home, base)
            .env("PATH", home.path())
            .args(["-R", "alice/demo"])
            .args(args)
            .assert()
            .success();
        assert_eq!(
            output.get_output().stdout,
            format!("{base}/alice/demo{expected}\n").as_bytes()
        );
        let error = String::from_utf8_lossy(&output.get_output().stderr);
        assert!(error.contains("could not open a browser"), "{error}");
    }
}

#[test]
fn help_schema_and_completion_describe_compatible_options() {
    let home = TempDir::new().unwrap();
    let bare = || ifg(&home, "http://127.0.0.1:9");
    for route in [
        &["issue", "list"][..],
        &["issue", "deleted"],
        &["pr", "list"],
        &["repo", "list"],
        &["release", "list"],
        &["cache", "list"],
        &["search"],
        &["search", "repos"],
        &["search", "issues"],
        &["search", "prs"],
        &["search", "wiki"],
        &["search", "code"],
        &["search", "commits"],
    ] {
        let output = bare().arg("schema").args(route).assert().success();
        let schema: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        let args = schema["commands"][0]["args"].as_array().unwrap();
        assert!(
            args.iter()
                .any(|arg| arg["long"] == "--limit" && arg["short"] == "-L"),
            "{route:?}"
        );
    }
    for (route, options) in [
        (
            &["issue", "edit"][..],
            &[
                ("--add-child", "--add-sub-issue"),
                ("--remove-child", "--remove-sub-issue"),
                ("--add-blocks", "--add-blocking"),
                ("--remove-blocks", "--remove-blocking"),
                ("--clear-type", "--remove-type"),
            ][..],
        ),
        (&["issue", "create"], &[("--blocks", "--blocking")]),
        (
            &["pr", "merge"],
            &[("--expected-head", "--match-head-commit")],
        ),
    ] {
        let output = bare().args(route).arg("--help").assert().success();
        let help = String::from_utf8_lossy(&output.get_output().stdout);
        let output = bare().arg("schema").args(route).assert().success();
        let schema: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        let args = schema["commands"][0]["args"].as_array().unwrap();
        for (canonical, alias) in options {
            assert!(help.contains(alias), "{help}");
            let arg = args.iter().find(|arg| arg["long"] == *canonical).unwrap();
            assert_eq!(arg["aliases"], json!([alias]), "{route:?} {canonical}");
        }
    }
    let output = bare().args(["completions", "bash"]).assert().success();
    let completion = String::from_utf8_lossy(&output.get_output().stdout);
    for flag in ["--web", "-L", "--add-sub-issue", "--match-head-commit"] {
        assert!(completion.contains(flag), "completion is missing {flag}");
    }
}
