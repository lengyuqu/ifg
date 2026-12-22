use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::{
    matchers::{path, query_param},
    Mock, MockServer, ResponseTemplate,
};

fn checkout() -> TempDir {
    let dir = TempDir::new().unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-b", "feature"])
        .current_dir(dir.path())
        .output()
        .unwrap()
        .status
        .success());
    dir
}

fn command(server: &MockServer, home: &TempDir, work: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("XDG_CONFIG_HOME", home.path())
        .current_dir(work.path())
        .args(["-R", "alice/demo", "status"]);
    cmd
}

fn page(data: Vec<Value>, number: u64, has_next: bool) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "data": data,
        "pagination": {"page":number,"per_page":100,"total":200,"total_pages":2,
                       "has_next":has_next,"has_prev":number > 1}
    }))
}

fn pipeline(id: i64, reference: &str, trigger: &str) -> Value {
    json!({"id":id,"repo_id":1,"ref_name":reference,"status":"success",
           "trigger_type":trigger,"future_pipeline_field":"retained"})
}

async fn mount(server: &MockServer, with_pr: bool, runs: Vec<Value>) {
    let pulls = if with_pr {
        vec![
            json!({"id":1,"repo_id":1,"number":12,"title":"Feature","state":"open",
                    "author_id":1,"head_branch":"feature","base_branch":"main",
                    "future_pr_field":"retained"}),
        ]
    } else {
        vec![]
    };
    Mock::given(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(page(pulls, 1, false))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(path("/api/v1/repos/alice/demo/pipelines"))
        .and(query_param("page", "1"))
        .respond_with(page(runs, 1, false))
        .expect(1)
        .mount(server)
        .await;
}

fn mixed_refs() -> Vec<Value> {
    vec![
        pipeline(17, "refs/heads/feature", "full_branch"),
        pipeline(18, "feature", "short_branch"),
        pipeline(19, "refs/tags/feature", "same_named_tag"),
        pipeline(20, "refs/heads/other", "other_branch"),
    ]
}

#[tokio::test]
async fn human_status_matches_branch_refs_without_matching_tags() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = checkout();
    mount(&server, true, mixed_refs()).await;
    let output = command(&server, &home, &work).assert().success();
    let stdout = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(stdout.contains("full_branch"), "{stdout}");
    assert!(stdout.contains("short_branch"), "{stdout}");
    assert!(!stdout.contains("same_named_tag"), "{stdout}");
    assert!(!stdout.contains("other_branch"), "{stdout}");
}

#[tokio::test]
async fn json_status_preserves_resource_fields_and_reports_scan_count() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = checkout();
    mount(&server, true, mixed_refs()).await;
    let output = command(&server, &home, &work)
        .arg("--json")
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["repository"], "alice/demo");
    assert_eq!(value["branch"], "feature");
    assert_eq!(value["pull"]["number"], 12);
    assert_eq!(value["pull"]["future_pr_field"], "retained");
    assert_eq!(value["runs"][0]["future_pipeline_field"], "retained");
    assert_eq!(value["runs"][0]["ref_name"], "refs/heads/feature");
    assert_eq!(value["runs"].as_array().unwrap().len(), 2);
    assert_eq!(value["scanned_runs"], 4);
}

#[tokio::test]
async fn template_status_can_read_the_pull_and_run_list() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = checkout();
    mount(&server, true, mixed_refs()).await;
    let output = command(&server, &home, &work)
        .args([
            "-q",
            "{{.repository}}|{{.branch}}|{{.pull.number}}|{{range .runs}}{{.id}},{{end}}",
        ])
        .assert()
        .success();
    assert_eq!(
        output.get_output().stdout,
        b"alice/demo|feature|12|17,18,\n"
    );
}

#[tokio::test]
async fn empty_status_uses_null_pull_and_empty_runs() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = checkout();
    mount(&server, false, vec![]).await;
    let output = command(&server, &home, &work)
        .arg("--json")
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert!(value["pull"].is_null());
    assert_eq!(value["runs"], json!([]));
    assert_eq!(value["scanned_runs"], 0);
}

#[tokio::test]
async fn status_finds_the_current_branch_after_two_full_pr_pages() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = checkout();
    for (page_no, data) in [
        (1, vec![json!({"head_branch": "other"}); 100]),
        (
            2,
            vec![json!({"head_branch": "feature", "head_repo_id": 2}); 100],
        ),
        (3, vec![json!({"head_branch": "feature", "number": 201})]),
    ] {
        Mock::given(path("/api/v1/repos/alice/demo/pulls"))
            .and(query_param("state", "open"))
            .and(query_param("page", page_no.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": data,
                "pagination": {"page":page_no,"per_page":100,"total":201,"total_pages":3,
                               "has_next":page_no < 3,"has_prev":page_no > 1}
            })))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(path("/api/v1/repos/alice/demo/pipelines"))
        .respond_with(page(vec![], 1, false))
        .expect(1)
        .mount(&server)
        .await;
    let output = command(&server, &home, &work)
        .arg("--json")
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["pull"]["number"], 201);
}

#[tokio::test]
async fn status_continues_to_later_pages_and_limits_matches_to_five() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let work = checkout();
    Mock::given(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(page(vec![], 1, false))
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/repos/alice/demo/pipelines"))
        .and(query_param("page", "1"))
        .respond_with(page(
            (1..=100).map(|id| pipeline(id, "other", "push")).collect(),
            1,
            true,
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/repos/alice/demo/pipelines"))
        .and(query_param("page", "2"))
        .respond_with(page(
            (101..=106)
                .map(|id| pipeline(id, "refs/heads/feature", "manual"))
                .collect(),
            2,
            false,
        ))
        .expect(1)
        .mount(&server)
        .await;
    let output = command(&server, &home, &work)
        .arg("--json")
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(value["runs"].as_array().unwrap().len(), 5);
    assert_eq!(value["runs"][0]["id"], 101);
    assert_eq!(value["runs"][4]["id"], 105);
    assert_eq!(value["scanned_runs"], 106);
}

#[tokio::test]
async fn status_uses_only_the_checkout_marker_for_the_selected_repository() {
    for (marker, expected) in [("alice/demo", 1), ("alice/other", 2), ("", 2)] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        let work = checkout();
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .args(args)
                .current_dir(work.path())
                .output()
                .unwrap()
                .status
                .success());
        };
        git(&["symbolic-ref", "HEAD", "refs/heads/pr-1"]);
        git(&[
            "remote",
            "add",
            "fork",
            "https://other.invalid/git/alice/demo.git",
        ]);
        git(&[
            "remote",
            "add",
            "origin",
            &format!("{}/git/alice/demo.git", server.uri()),
        ]);
        if !marker.is_empty() {
            git(&[
                "config",
                "--local",
                "branch.pr-1.ifgPull",
                &format!("{}/git/{marker}.git#1", server.uri()),
            ]);
        }
        // A real branch sharing the local checkout name must not shadow a fork PR.
        let pulls = vec![
            json!({"number":2,"head_branch":"pr-1","state":"open"}),
            json!({"number":1,"head_branch":"topic","state":"open","head_repo_id":3,"head_sha":"reviewed","extra":"keep"}),
        ];
        Mock::given(path("/api/v1/repos/alice/demo/pulls"))
            .respond_with(page(pulls, 1, false))
            .mount(&server)
            .await;
        let mut other = pipeline(9, "pr-1", "push");
        other["commit_sha"] = json!("unrelated");
        let mut reviewed = pipeline(10, "refs/pull/1/head", "pull_request");
        reviewed["commit_sha"] = json!("reviewed");
        Mock::given(path("/api/v1/repos/alice/demo/pipelines"))
            .respond_with(page(vec![other, reviewed], 1, false))
            .mount(&server)
            .await;
        let result = command(&server, &home, &work)
            .arg("--json")
            .assert()
            .success();
        let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(value["branch"], "pr-1");
        assert_eq!(value["pull"]["number"], expected);
        assert_eq!(value["runs"].as_array().unwrap().len(), 1);
        assert_eq!(value["runs"][0]["id"], if expected == 1 { 10 } else { 9 });
        if expected == 1 {
            assert_eq!(value["pull"]["extra"], "keep");
        }
        Mock::given(path("/api/v1/users/me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"id":1,"username":"alice"})),
            )
            .mount(&server)
            .await;
        Mock::given(path("/api/v1/repos/alice/demo/review-requests"))
            .respond_with(page(vec![], 1, false))
            .mount(&server)
            .await;
        let result = pr_status(&server, &home)
            .current_dir(work.path())
            .arg("--json")
            .assert()
            .success();
        let prs: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(prs["current"], json!([value["pull"]]));
    }
}

async fn pr_status_fixture(server: &MockServer) {
    Mock::given(path("/api/v1/users/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1,"username":"alice"})))
        .mount(server)
        .await;
    Mock::given(path("/api/v1/repos/alice/demo/pulls"))
        .respond_with(page(vec![], 1, false))
        .mount(server)
        .await;
}

fn pr_status(server: &MockServer, home: &TempDir) -> Command {
    let mut c = Command::cargo_bin("ifg").unwrap();
    c.current_dir(home.path())
        .env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", "ifp_test")
        .env("IRONFORGE_CONFIG_DIR", home.path())
        .args(["-R", "alice/demo", "pr", "status"]);
    c
}

#[tokio::test]
async fn pr_status_collects_every_repository_review_page_without_using_the_dashboard() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    pr_status_fixture(&server).await;
    for n in 1..=2 {
        let reviews = ((n - 1) * 100 + 1..=n * 100)
            .map(|i| json!({"owner":"alice","repo":"demo","number":i,"title":"Review"}))
            .collect();
        Mock::given(path("/api/v1/repos/alice/demo/review-requests"))
            .and(query_param("page", n.to_string()))
            .respond_with(page(reviews, n, n == 1))
            .expect(1)
            .mount(&server)
            .await;
    }
    let out = pr_status(&server, &home).arg("--json").assert().success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["requested_reviews"].as_array().unwrap().len(), 200);
    assert_eq!(value["requested_reviews"][199]["number"], 200);
    assert_eq!(value["requested_reviews_complete"], true);
}

#[tokio::test]
async fn pr_status_marks_legacy_dashboard_results_as_incomplete() {
    for response in [
        ResponseTemplate::new(404),
        ResponseTemplate::new(200).set_body_string("<!doctype html><html></html>"),
    ] {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        pr_status_fixture(&server).await;
        Mock::given(path("/api/v1/repos/alice/demo/review-requests"))
            .respond_with(response)
            .mount(&server)
            .await;
        let preview = json!({"requested_reviews": [
            {"owner":"alice","repo":"other","number":8},
            {"owner":"alice","repo":"demo","number":7}
        ]});
        Mock::given(path("/api/v1/users/me/work"))
            .respond_with(ResponseTemplate::new(200).set_body_json(preview))
            .mount(&server)
            .await;
        let out = pr_status(&server, &home).arg("--json").assert().success();
        let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(value["requested_reviews_complete"], false);
        assert_eq!(value["requested_reviews"].as_array().unwrap().len(), 1);
        assert_eq!(value["requested_reviews"][0]["number"], 7);
        assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("incomplete"));
    }
}

#[tokio::test]
async fn pr_status_does_not_mask_authorization_failures() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    pr_status_fixture(&server).await;
    Mock::given(path("/api/v1/repos/alice/demo/review-requests"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/users/me/work"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    pr_status(&server, &home).arg("--json").assert().failure();
}

#[tokio::test]
async fn pr_status_never_substitutes_a_preview_after_a_page_error() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    pr_status_fixture(&server).await;
    let path_reviews = "/api/v1/repos/alice/demo/review-requests";
    Mock::given(path(path_reviews))
        .and(query_param("page", "1"))
        .respond_with(page(vec![json!({"number":1})], 1, true))
        .mount(&server)
        .await;
    Mock::given(path(path_reviews))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/users/me/work"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    pr_status(&server, &home)
        .arg("--json")
        .assert()
        .failure()
        .stdout("");
}
