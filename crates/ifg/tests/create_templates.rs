//! Input templates on create must never be mistaken for literal output.
use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

fn command(server: &MockServer, home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("IRONFORGE_CONFIG_DIR", home.path())
        .env_remove("IRONFORGE_IDEMPOTENCY_KEY")
        .args(["--no-input", "-R", "alice/demo"]);
    cmd
}

async fn get(server: &MockServer, route: &str, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/repos/alice/demo/{route}")))
        .respond_with(response)
        .mount(server)
        .await;
}

async fn creates(server: &MockServer) {
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(json!({"id":7,"number":3,"title":"test","dry_run":true})),
        )
        .mount(server)
        .await;
}

#[tokio::test]
async fn literal_output_and_recovery_conflicts_are_refused_before_requests() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for kind in ["issue", "pr"] {
        let flag = if kind == "issue" {
            "--issue-template"
        } else {
            "--pr-template"
        };
        for args in [
            vec![kind, "create", "-t", "test", "--template", "bug.md"],
            vec!["--template=bug.md", kind, "create", "-t", "test"],
            vec![kind, "create", "--recover", "-T", "bug.md"],
            vec![
                kind,
                "create",
                "--template=bug.md",
                "--output-template",
                "test",
            ],
        ] {
            let out = command(&server, &home).args(&args).assert().code(2);
            if args.contains(&"-t") {
                let stderr = String::from_utf8_lossy(&out.get_output().stderr);
                assert!(
                    stderr.contains(flag) && stderr.contains("--output-template"),
                    "{stderr}"
                );
            }
        }
    }
    for args in [
        vec!["--repo-template", "--body", "no"],
        vec!["-T", "file", "--body-file", "-"],
        vec!["--repo-template", "-T", "file"],
        vec!["--repo-template", "--recover"],
    ] {
        command(&server, &home)
            .args(["pr", "create"])
            .args(args)
            .assert()
            .code(2);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn issue_name_and_unique_file_work_but_ambiguous_templates_never_write() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    get(
        &server,
        "issue_templates",
        ResponseTemplate::new(200).set_body_json(json!([
            {"name":"Bug","file_name":".github/ISSUE_TEMPLATE/bug.md","content":"steps"},
            {"name":"Bug","file_name":".gitea/ISSUE_TEMPLATE/bug.md","content":"different"},
            {"name":"Doc","file_name":".github/ISSUE_TEMPLATE/doc.md","content":"docs"}
        ])),
    )
    .await;
    creates(&server).await;
    for key in ["Bug", "bug.md"] {
        command(&server, &home)
            .args(["issue", "create", "-t", "test", "-T", key])
            .assert()
            .code(2);
    }
    for key in ["Doc", "doc.md", ".github/ISSUE_TEMPLATE/bug.md"] {
        command(&server, &home)
            .args([
                "issue",
                "create",
                "-t",
                "test",
                "-T",
                key,
                "--template",
                "{{.number}}",
            ])
            .assert()
            .success()
            .stdout("3\n");
    }
    let requests = server.received_requests().await.unwrap();
    let bodies: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST")
        .map(|r| r.body_json::<Value>().unwrap()["body"].clone())
        .collect();
    assert_eq!(bodies, vec![json!("docs"), json!("docs"), json!("steps")]);
}

#[tokio::test]
async fn pr_file_and_repository_template_use_the_requested_source() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    std::fs::write(home.path().join("pr.md"), "\u{feff}from file\n").unwrap();
    get(
        &server,
        "pull_request_template",
        ResponseTemplate::new(200)
            .set_body_json(json!({"file_name":"pr.md","content":"from repository"})),
    )
    .await;
    creates(&server).await;
    let create = [
        "pr", "create", "--head", "feature", "--base", "main", "-t", "test",
    ];
    command(&server, &home)
        .args(create)
        .args(["-T", "pr.md", "--output-template", "created"])
        .assert()
        .success()
        .stdout("created\n");
    command(&server, &home)
        .args(create)
        .args(["--repo-template", "--dry-run", "--json"])
        .assert()
        .success();
    let requests = server.received_requests().await.unwrap();
    let writes: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST")
        .map(|r| r.body_json::<Value>().unwrap())
        .collect();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0]["body"], "from file\n");
    assert_eq!(writes[1]["body"], "from repository");
    assert_eq!(writes[1]["dry_run"], true);
}

#[tokio::test]
async fn missing_or_empty_pr_templates_never_create() {
    for response in [
        ResponseTemplate::new(204),
        ResponseTemplate::new(404),
        ResponseTemplate::new(200).set_body_string("<html>"),
        ResponseTemplate::new(200).set_body_json(json!({"content":"  "})),
    ] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        get(&server, "pull_request_template", response).await;
        for args in [vec!["--repo-template"], vec!["--pr-template", "missing.md"]] {
            command(&server, &home)
                .args([
                    "pr", "create", "--head", "feature", "--base", "main", "-t", "test",
                ])
                .args(args)
                .assert()
                .failure();
        }
        assert!(server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method == "GET"));
    }
}
