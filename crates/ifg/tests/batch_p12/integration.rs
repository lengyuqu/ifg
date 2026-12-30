use super::*;

fn command(fixture: &Fixture, args: &[&str]) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("ifg");
    command
        .current_dir(&fixture.root)
        .env_remove("IRONFORGE_PAT")
        .env_remove("IRONFORGE_URL")
        .env(
            "IRONFORGE_CONFIG_DIR",
            fixture.root.join("unused-integration-config"),
        )
        .args([
            "--no-input",
            "collab",
            "batch",
            "integration",
            "--batch",
            ".",
        ])
        .args(args);
    command
}

fn stage<'a>(value: &'a Value, name: &str, repo: Option<&str>) -> &'a Value {
    value["stages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == name && row["repo"].as_str() == repo)
        .unwrap_or_else(|| panic!("missing stage {name} for {repo:?}: {value}"))
}

pub(super) fn accepted(fixture: &mut Fixture, item: &str, repo: &str, candidate: &str) {
    let delivery = json!({
        "schema":"ifg.collab.delivery/1","batch_id":"round-preflight","revision":1,
        "item_id":item,"attempt_id":"first","candidate_oid":candidate,"declared_status":"done",
        "evidence":[{"id":"test-1","check_id":"test","source":"agent_report","outcome":"passed",
            "subject":{"repo":repo,"oid":candidate},"observed_at":"2026-01-01T01:00:00Z",
            "details":{"selection":"test","worktree":"clean","passed":2,"failed":0,"skipped":0,"exit_code":0}}]
    });
    let path = format!("deliveries/{item}/first.json");
    fixture.write(&path, &delivery);
    let digest = format!(
        "sha256:{:x}",
        Sha256::digest(fs::read(fixture.root.join(&path)).unwrap())
    );
    for name in ["acknowledgements", "selections"] {
        fixture.review[name]
            .as_array_mut()
            .unwrap()
            .retain(|row| row["item_id"] != item);
    }
    fixture.review["selections"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "item_id":item,"candidate_oid":candidate,"attempt_id":"first","delivery_digest":digest
        }));
    fixture.review["acknowledgements"].as_array_mut().unwrap().push(json!({
        "item_id":item,"attempt_id":"first","delivery_digest":digest,"evidence_id":"test-1",
        "check_id":"test","decision":"accepted","reviewer":"lead","reviewed_at":"2026-01-01T01:01:00Z",
        "basis":"verified in isolation"
    }));
    fixture.write("review.json", &fixture.review);
}

fn single() -> (Fixture, Repo, PathBuf, String) {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("README.md", "base"), ("Cargo.lock", "fixture")]);
    let worktree = fixture.worktree(&repo, "topic", "main");
    edit(&worktree, &[("README.md", "changed")]);
    let head = commit(&worktree);
    fixture.item("C3", "cli", "topic", &worktree, &["README.md"]);
    fixture.save();
    accepted(&mut fixture, "C3", "cli", &head);
    (fixture, repo, worktree, head)
}

pub(super) fn record_run(
    fixture: &Fixture,
    repo: &Repo,
    repo_id: &str,
    oid: &str,
    id: &str,
    kind: &str,
) {
    let manifest_digest = format!(
        "{:x}",
        Sha256::digest(fs::read(fixture.root.join("batch.json")).unwrap())
    );
    let lock_sha256 = format!("{:x}", Sha256::digest(b"fixture"));
    let selection = if kind == "docs" {
        "ifg"
    } else {
        "ifg:targeted"
    };
    let steps = if kind == "docs" {
        json!([
            {"id":"git_diff_check","exit_code":0,"complete":true,"counts":null,"parser":null,"output_sha256":null},
            {"id":"markdown","exit_code":0,"complete":true,"counts":null,"parser":null,"output_sha256":null}
        ])
    } else {
        json!([
            {"id":"cargo_test","exit_code":0,"complete":true,"parser":"cargo/1","output_sha256":"1".repeat(64),
                "counts":{"passed":2,"failed":0,"filtered":0,"skipped":0,"ignored_e2e":0,"cases":[],"skipped_cases":[],"ignored_e2e_cases":[]}}
        ])
    };
    let mut data = json!({
        "schema":"ifg.collab.integration-run/1","batch_id":"round-preflight","revision":1,
        "manifest_digest":manifest_digest,"repo":repo_id,"candidate_oid":oid,
        "tree_oid":git(&repo.root, &["rev-parse", &format!("{oid}^{{tree}}")]), "run_id":id,"kind":kind,
        "selection":selection,"source":"controlled","outcome":"passed","observed_at":"2026-01-01T02:00:00Z",
        "steps":steps,"build":null,"inputs":{"environment_sha256":"1".repeat(64),"lock_sha256":lock_sha256,"platform":"fixture"},
        "reasons":[]
    });
    data["record_digest"] = Value::String(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&data).unwrap())
    ));
    fixture.write(&format!("p1/integration-runs/{id}/result.json"), &data);
}

#[test]
fn offline_cli_scope_and_run_eligibility_are_read_only() {
    let (fixture, repo, worktree, head) = single();
    let original_refs = git(&repo.root, &["show-ref"]);
    let initial = report(
        command(&fixture, &["--offline", "--strict"])
            .output()
            .unwrap(),
        1,
    );
    assert_eq!(initial["schema"], "ifg.collab.integration/1");
    assert_eq!(initial["scope"], "client_only");
    assert_eq!(initial["integration_scope"]["source"], "legacy_inferred");
    assert_eq!(
        initial["integration_scope"]["repositories"]["cli"]["basis"],
        "legacy_repository_alias"
    );
    assert_eq!(initial["first_incomplete"]["id"], "candidate");
    assert!(!fixture.root.join("p1").exists());
    assert!(!fixture.root.join(".ifg-p1.lock").exists());

    let candidate = format!("cli={head}");
    let recorded = report(
        command(&fixture, &["--record-candidate", &candidate])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(
        stage(&recorded, "candidate", Some("cli"))["verdict"],
        "ready"
    );
    assert_eq!(recorded["first_incomplete"]["id"], "client_docs");
    assert_eq!(recorded["writes_performed"], true);
    let repeated = report(
        command(&fixture, &["--record-candidate", &candidate])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(repeated["writes_performed"], false);

    let digest = recorded["manifest_digest"]
        .as_str()
        .unwrap()
        .strip_prefix("sha256:")
        .unwrap();
    let path = format!("p1/integration/{digest}/state.json");
    let mut legacy: Value =
        serde_json::from_slice(&fs::read(fixture.root.join(&path)).unwrap()).unwrap();
    legacy["repositories"]["cli"]["candidates"][0]
        .as_object_mut()
        .unwrap()
        .remove("integration_scope_digest");
    legacy.as_object_mut().unwrap().remove("record_digest");
    legacy["record_digest"] = json!(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&legacy).unwrap())
    ));
    fixture.write(&path, &legacy);
    let resumed = report(command(&fixture, &["--offline"]).output().unwrap(), 0);
    assert_eq!(
        stage(&resumed, "candidate", Some("cli"))["verdict"],
        "ready"
    );
    assert_eq!(resumed["writes_performed"], false);

    record_run(&fixture, &repo, "cli", &head, "cargo", "cargo");
    let targeted = report(
        command(&fixture, &["--record-run", "cargo"])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(targeted["runs"][0]["outcome"], "passed");
    assert_eq!(
        stage(&targeted, "client_docs", Some("cli"))["verdict"],
        "unknown"
    );

    record_run(&fixture, &repo, "cli", &head, "docs", "docs");
    let documented = report(
        command(&fixture, &["--record-run", "docs"])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(documented["first_incomplete"]["id"], "pull_request");
    assert_eq!(documented["scope"], "client_only");
    assert!(!documented["stages"].as_array().unwrap().iter().any(|row| {
        ["baseline", "server_full", "client_e2e"].contains(&row["id"].as_str().unwrap())
    }));
    assert_eq!(git(&repo.root, &["show-ref"]), original_refs);
    edit(&worktree, &[("README.md", "later")]);
    let newer = commit(&worktree);
    let stale = report(command(&fixture, &["--offline"]).output().unwrap(), 0);
    assert_eq!(
        stage(&stale, "candidate", Some("cli"))["reasons"][0],
        "DELIVERY_HEAD_CHANGED"
    );
    let bad = command(&fixture, &["--record-candidate", &format!("cli={newer}")])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("DELIVERY_HEAD_CHANGED"));
}

#[test]
fn candidate_checks_real_inputs_order_and_sealed_state() {
    check_candidate_order("--ff-only");
}

#[test]
fn candidate_accepts_a_verified_first_merge_instead_of_a_fast_forward() {
    check_candidate_order("--no-ff");
}

fn check_candidate_order(first_mode: &str) {
    let (mut fixture, repo, _, first) = single();
    let second = fixture.worktree(&repo, "another", "main");
    edit(&second, &[("second.md", "second")]);
    let second_oid = commit(&second);
    fixture.item("C4", "cli", "another", &second, &["second.md"]);
    fixture.save();
    accepted(&mut fixture, "C4", "cli", &second_oid);
    let wrong = command(&fixture, &["--record-candidate", &format!("cli={first}")])
        .output()
        .unwrap();
    assert_eq!(wrong.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("CANDIDATE_ORDER_OR_PARENTS_MISMATCH"));

    git(&repo.root, &["checkout", "-qb", "combine"]);
    git(&repo.root, &["merge", first_mode, "--no-edit", &first]);
    git(&repo.root, &["merge", "--no-ff", "--no-edit", &second_oid]);
    edit(&repo.root, &[("unrelated.md", "manual")]);
    let head = commit(&repo.root);
    let missing = command(&fixture, &["--record-candidate", &format!("cli={head}")])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("CANDIDATE_EXTRA_PATHS_MISMATCH"));
    let actual = report(
        command(
            &fixture,
            &[
                "--record-candidate",
                &format!("cli={head}"),
                "--extra-path",
                "unrelated.md",
                "--extra-reason",
                "coordinator reviewed combined edit",
            ],
        )
        .output()
        .unwrap(),
        0,
    );
    assert_eq!(
        stage(&actual, "candidate", Some("cli"))["details"]["inputs"][1]["oid"],
        second_oid
    );

    let digest = actual["manifest_digest"]
        .as_str()
        .unwrap()
        .strip_prefix("sha256:")
        .unwrap();
    let path = fixture
        .root
        .join("p1/integration")
        .join(digest)
        .join("state.json");
    let mut data: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    data["repositories"]["cli"]["candidates"][0]["oid"] = json!(first);
    fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
    let tampered = command(&fixture, &["--offline"]).output().unwrap();
    assert_eq!(tampered.status.code(), Some(1));
    assert!(tampered.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&tampered.stderr).contains("INTEGRATION_RECORD_DIGEST_MISMATCH")
    );
}

#[cfg(unix)]
fn executable(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
fn fake_github(fixture: &mut Fixture, repo: &Repo, index: usize) {
    git(
        &repo.root,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/client",
        ],
    );
    fixture.batch["repos"][index]["identity"] = json!("github.com/example/client");
    fixture.save();
    executable(
        &fixture.root.join("gh"),
        r#"#!/bin/sh
[ "$1 $2 $3 $4 $5 $6" = 'api --hostname github.com --method GET --' ] || exit 42
printf '%s\n' "$7" >> github-calls
case "$7" in
  repos/example/client/pulls/7) cat github-pull.json ;;
  repos/example/client/git/ref/heads/main) cat github-target.json ;;
  repos/example/client/commits/*/check-runs*) cat github-checks.json ;;
  repos/example/client/commits/*/status*) cat github-statuses.json ;;
  *) exit 43 ;;
esac
"#,
    );
}

#[cfg(unix)]
fn mocked(fixture: &Fixture, args: &[&str]) -> assert_cmd::Command {
    let mut command = command(fixture, args);
    let mut paths = vec![fixture.root.clone()];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    command.env("PATH", std::env::join_paths(paths).unwrap());
    command
}

#[cfg(unix)]
fn github_status(fixture: &Fixture, head: &str, merge: &str, target: &str) {
    fixture.write(
        "github-pull.json",
        &json!({
            "number":7,"state":"closed","merged":true,"draft":false,
            "base":{"ref":"main","repo":{"full_name":"example/client"}},
            "head":{"sha":head},"merge_commit_sha":merge
        }),
    );
    fixture.write(
        "github-target.json",
        &json!({
            "ref":"refs/heads/main","object":{"type":"commit","sha":target}
        }),
    );
    fixture.write(
        "github-checks.json",
        &json!({"total_count":0,"check_runs":[]}),
    );
    fixture.write(
        "github-statuses.json",
        &json!({"sha":head,"total_count":0,"statuses":[]}),
    );
}

#[cfg(unix)]
#[test]
fn github_merge_survives_main_advancing_and_preserves_local_changes() {
    let (mut fixture, repo, _, head) = single();
    fake_github(&mut fixture, &repo, 0);
    report(
        mocked(&fixture, &["--record-candidate", &format!("cli={head}")])
            .output()
            .unwrap(),
        0,
    );
    record_run(&fixture, &repo, "cli", &head, "docs", "docs");
    report(
        mocked(&fixture, &["--record-run", "docs"])
            .output()
            .unwrap(),
        0,
    );
    let tree = git(&repo.root, &["rev-parse", &format!("{head}^{{tree}}")]);
    let merge = git(
        &repo.root,
        &["commit-tree", &tree, "-p", &repo.base, "-m", "squash merge"],
    );
    let later = git(
        &repo.root,
        &[
            "commit-tree",
            &tree,
            "-p",
            &merge,
            "-m",
            "unrelated main advance",
        ],
    );
    assert_ne!(merge, head);
    git(&repo.root, &["merge", "--ff-only", &merge]);
    github_status(&fixture, &head, &merge, &later);
    let result = report(
        mocked(
            &fixture,
            &["--github", "--record-pr", "cli=7", "--require-ci"],
        )
        .output()
        .unwrap(),
        0,
    );
    assert_eq!(
        stage(&result, "merge", Some("cli"))["details"]["merge_oid"],
        merge
    );
    assert_eq!(
        stage(&result, "merge", Some("cli"))["details"]["same_tree"],
        true
    );
    assert_eq!(
        stage(&result, "ci", Some("cli"))["reasons"][0],
        "CI_RESULT_UNAVAILABLE"
    );
    assert_eq!(
        stage(&result, "sync", Some("cli"))["reasons"][0],
        "LOCAL_TARGET_BEHIND"
    );
    assert_eq!(
        stage(&result, "smoke", Some("cli"))["reasons"][0],
        "CURRENT_TARGET_SMOKE_UNPROVEN"
    );
    let calls = fs::read(fixture.root.join("github-calls")).unwrap();
    let offline = report(mocked(&fixture, &["--offline"]).output().unwrap(), 0);
    assert_eq!(
        stage(&offline, "pull_request", Some("cli"))["source"],
        "historical"
    );
    assert_eq!(stage(&offline, "merge", Some("cli"))["verdict"], "unknown");
    assert_eq!(fs::read(fixture.root.join("github-calls")).unwrap(), calls);

    edit(
        &repo.root,
        &[("README.md", "manual staged"), ("keep.local", "untracked")],
    );
    git(&repo.root, &["add", "README.md"]);
    let before = git(&repo.root, &["status", "--porcelain"]);
    let dirty = report(mocked(&fixture, &["--github"]).output().unwrap(), 0);
    assert_eq!(
        stage(&dirty, "sync", Some("cli"))["reasons"][0],
        "LOCAL_TARGET_WORKTREE_DIRTY"
    );
    assert_eq!(
        stage(&dirty, "sync", Some("cli"))["details"]["worktree_paths"],
        json!(["README.md", "keep.local"])
    );
    assert_eq!(git(&repo.root, &["status", "--porcelain"]), before);
    git(
        &repo.root,
        &["restore", "--staged", "--worktree", "README.md"],
    );
    fs::remove_file(repo.root.join("keep.local")).unwrap();
    git(&repo.root, &["merge", "--ff-only", &later]);
    record_run(&fixture, &repo, "cli", &later, "smoke", "docs");
    let synced = report(
        mocked(
            &fixture,
            &["--github", "--record-run", "smoke", "--post-sync"],
        )
        .output()
        .unwrap(),
        0,
    );
    assert_eq!(stage(&synced, "sync", Some("cli"))["verdict"], "ready");
    assert_eq!(stage(&synced, "smoke", Some("cli"))["verdict"], "ready");
    assert_eq!(stage(&synced, "resources", Some("cli"))["required"], false);
    github_status(&fixture, &later, &merge, &later);
    let moved = report(mocked(&fixture, &["--github"]).output().unwrap(), 0);
    assert_eq!(
        stage(&moved, "pull_request", Some("cli"))["reasons"][0],
        "PR_HEAD_CHANGED"
    );
    assert_eq!(stage(&moved, "merge", Some("cli"))["verdict"], "stale");
    fs::remove_file(fixture.root.join("github-pull.json")).unwrap();
    let unavailable = report(mocked(&fixture, &["--github"]).output().unwrap(), 0);
    assert_eq!(
        stage(&unavailable, "pull_request", Some("cli"))["reasons"][0],
        "GITHUB_SOURCE_UNAVAILABLE"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ironforge_reads_exact_branch_and_pull_through_existing_api() {
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (mut fixture, repo, _, head) = single();
    let server = MockServer::start().await;
    let origin = server.uri();
    let identity = origin.strip_prefix("http://").unwrap();
    fixture.batch["repos"][0]["identity"] = json!(format!("{identity}/example/client"));
    fixture.batch["repos"][0]["kind"] = json!("ironforge");
    fixture.batch["repos"][0]["repo_id"] = json!(31);
    fixture.save();
    git(
        &repo.root,
        &[
            "remote",
            "set-url",
            "origin",
            &format!("{origin}/git/example/client.git"),
        ],
    );
    for (route, value) in [
        (
            "/api/v1/repos/example/client",
            json!({"name":"client","id":31}),
        ),
        (
            "/api/v1/repos/example/client/pulls/7",
            json!({
                "repo_id":31,"number":7,"state":"open","is_draft":false,"base_branch":"main","head_sha":head
            }),
        ),
        (
            &format!("/api/v1/repos/example/client/commits/{head}/status"),
            json!({"sha":head,"state":"success","total_count":1}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .and(header("authorization", "Bearer fixture-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(value))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/example/client/log"))
        .and(query_param("ref", "refs/heads/main"))
        .and(query_param("limit", "0"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"commit_sha":repo.base,"commits":[]})),
        )
        .expect(4)
        .mount(&server)
        .await;
    let call = |args: &[&str]| {
        command(&fixture, args)
            .env("IRONFORGE_URL", &origin)
            .env("IRONFORGE_PAT", "fixture-token")
            .output()
            .unwrap()
    };
    report(
        call(&["--ironforge", "--record-candidate", &format!("cli={head}")]),
        0,
    );
    let observed = report(
        call(&["--ironforge", "--record-pr", "cli=7", "--require-ci"]),
        0,
    );
    assert_eq!(
        stage(&observed, "pull_request", Some("cli"))["source"],
        "ironforge"
    );
    assert_eq!(
        stage(&observed, "ci", Some("cli"))["reasons"][0],
        "CI_PASSED"
    );
    assert_eq!(
        stage(&observed, "merge", Some("cli"))["reasons"][0],
        "PR_OPEN"
    );
    server.verify().await;
}

#[cfg(unix)]
fn record_e2e(
    fixture: &Fixture,
    repo: &Repo,
    repo_id: &str,
    oid: &str,
    id: &str,
    server: &str,
    image: &str,
) {
    let manifest_digest = format!(
        "{:x}",
        Sha256::digest(fs::read(fixture.root.join("batch.json")).unwrap())
    );
    let lock_sha256 = format!("{:x}", Sha256::digest(b"fixture"));
    let mut data = json!({
        "schema":"ifg.collab.integration-run/1","batch_id":"round-preflight","revision":1,
        "manifest_digest":manifest_digest,"repo":repo_id,"candidate_oid":oid,
        "tree_oid":git(&repo.root, &["rev-parse", &format!("{oid}^{{tree}}")]), "run_id":id,
        "kind":"e2e","selection":"collab-context","source":"controlled","outcome":"passed",
        "observed_at":"2026-01-01T03:00:00Z",
        "steps":[
            {"id":"build_binary","exit_code":0,"complete":true,"counts":null,"parser":null,"output_sha256":null},
            {"id":"image_identity","exit_code":0,"complete":true,"counts":null,"parser":null,"output_sha256":null},
            {"id":"server_identity","exit_code":0,"complete":true,"counts":null,"parser":null,"output_sha256":null},
            {"id":"e2e","exit_code":0,"complete":true,"parser":"cargo/1","output_sha256":"1".repeat(64),
                "counts":{"passed":2,"failed":0,"filtered":0,"skipped":0,"ignored_e2e":0,"cases":[],"skipped_cases":[],"ignored_e2e_cases":[]}}
        ],
        "build":{"binary_sha256":"1".repeat(64),"binary_source":"candidate_build","image_id":image,"server_commit":server,"server_dirty":false},
        "inputs":{"environment_sha256":"1".repeat(64),"lock_sha256":lock_sha256,"platform":"fixture"},
        "reasons":[]
    });
    data["record_digest"] = Value::String(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&data).unwrap())
    ));
    fixture.write(&format!("p1/integration-runs/{id}/result.json"), &data);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn baseline_binds_clean_image_method_schema_and_batch_exemptions() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let forge = MockServer::start().await;
    let mut fixture = Fixture::new();
    let server = fixture.repo("backend", &[("server.rs", "base")]);
    let client = fixture.repo("consumer", &[("Cargo.lock", "fixture")]);
    fixture.batch["repos"][0]["role"] = json!("server");
    fixture.batch["repos"][0]["validation_profile"] = json!("ironforge");
    fixture.batch["repos"][1]["role"] = json!("client");
    fixture.batch["repos"][1]["validation_profile"] = json!("ifg");
    fixture.batch["repos"][1]["contract"] = json!({
        "server": "backend", "baseline": true, "combined_e2e": true
    });
    let server_tree = fixture.worktree(&server, "server-topic", "main");
    let client_tree = fixture.worktree(&client, "client-topic", "main");
    edit(&server_tree, &[("server.rs", "changed")]);
    let server_head = commit(&server_tree);
    let snapshot = "fixtures/openapi/openapi-v0.11.0.json";
    let exemptions = "fixtures/openapi/uncovered.txt";
    let old = json!({
        "openapi":"3.1.0","paths":{"/new":{"post":{"responses":{}}},"/old":{"get":{"responses":{}}}},
        "components":{"schemas":{"Reply":{"type":"string"}}}
    });
    let fresh = json!({
        "openapi":"3.1.0","paths":{"/new":{"get":{"responses":{}},"post":{"responses":{}}},"/old":{"get":{"responses":{}}}},
        "components":{"schemas":{"Reply":{"type":"integer"}}}
    });
    fs::create_dir_all(client_tree.join("fixtures/openapi")).unwrap();
    edit(
        &client_tree,
        &[
            (snapshot, &old.to_string()),
            (exemptions, "GET /new\nGET /other-batch\n"),
        ],
    );
    let old_head = commit(&client_tree);
    fixture.item(
        "A3",
        "backend",
        "server-topic",
        &server_tree,
        &["server.rs"],
    );
    fixture.item(
        "C3",
        "consumer",
        "client-topic",
        &client_tree,
        &["fixtures/openapi"],
    );
    fake_github(&mut fixture, &server, 0);
    accepted(&mut fixture, "A3", "backend", &server_head);
    accepted(&mut fixture, "C3", "consumer", &old_head);
    report(
        mocked(
            &fixture,
            &["--record-candidate", &format!("backend={server_head}")],
        )
        .output()
        .unwrap(),
        0,
    );
    report(
        mocked(
            &fixture,
            &["--record-candidate", &format!("consumer={old_head}")],
        )
        .output()
        .unwrap(),
        0,
    );
    github_status(&fixture, &server_head, &server_head, &server_head);
    report(
        mocked(&fixture, &["--github", "--record-pr", "backend=7"])
            .output()
            .unwrap(),
        0,
    );

    let container = "a".repeat(64);
    let image = format!("sha256:{}", "b".repeat(64));
    executable(
        &fixture.root.join("docker"),
        r#"#!/bin/sh
[ "$1 $2 $3 $4 $5" = '--context default container inspect --format' ] || exit 1
cat docker-inspect.json
"#,
    );
    fixture.write("docker-inspect.json", &json!({
        "id":container,"image":image,"running":true,"started":"2026-01-01T00:00:00Z",
        "ports":{"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":forge.address().port().to_string()}]}
    }));
    fixture.write("batch-exemptions.json", &json!(["GET /new"]));

    async fn forge_baseline(server: &MockServer, commit: &str, dirty: bool, spec: &Value) {
        server.reset().await;
        for (route, value) in [
            (
                "/api/v1/collaboration/capabilities",
                json!({"build_commit":commit,"build_dirty":dirty}),
            ),
            ("/health", json!({"version":"0.11.0"})),
            ("/api-docs/openapi.json", spec.clone()),
        ] {
            Mock::given(method("GET"))
                .and(path(route))
                .and(header("authorization", "Bearer fixture-token"))
                .respond_with(ResponseTemplate::new(200).set_body_json(value))
                .mount(server)
                .await;
        }
    }
    let call = |fixture: &Fixture, args: &[&str]| {
        mocked(fixture, args)
            .env("IRONFORGE_URL", forge.uri())
            .env("IRONFORGE_PAT", "fixture-token")
            .output()
            .unwrap()
    };
    let baseline = [
        "--github",
        "--ironforge",
        "--record-baseline",
        "backend",
        "--baseline-client",
        "consumer",
        "--baseline-container",
        &container,
        "--baseline-snapshot",
        snapshot,
        "--batch-exemptions",
        "batch-exemptions.json",
        "--e2e-selection",
        "collab-context",
    ];
    forge_baseline(&forge, &server.base, true, &fresh).await;
    let stale = report(call(&fixture, &baseline), 1);
    let stale = stage(&stale, "baseline", Some("consumer"));
    assert_eq!(
        stale["reasons"],
        json!([
            "IMAGE_COMMIT_MISMATCH",
            "IMAGE_SOURCE_NOT_CLEAN",
            "OPENAPI_SNAPSHOT_MISMATCH",
            "BATCH_EXEMPTIONS_REMAIN"
        ])
    );
    assert_eq!(stale["details"]["contract"]["added"], json!(["GET /new"]));
    assert_eq!(
        stale["details"]["contract"]["changed_sections"],
        json!(["components", "paths"])
    );
    assert_eq!(
        stale["details"]["contract"]["batch_exemptions_ready_to_remove"],
        json!(["GET /new"])
    );

    edit(
        &client_tree,
        &[
            (snapshot, &fresh.to_string()),
            (exemptions, "GET /other-batch\n"),
        ],
    );
    let current = commit(&client_tree);
    accepted(&mut fixture, "C3", "consumer", &current);
    report(
        mocked(
            &fixture,
            &["--record-candidate", &format!("consumer={current}")],
        )
        .output()
        .unwrap(),
        0,
    );
    forge_baseline(&forge, &server_head, false, &fresh).await;
    let verified = report(call(&fixture, &baseline), 0);
    let verified_baseline = stage(&verified, "baseline", Some("consumer"));
    assert_eq!(verified_baseline["verdict"], "ready");
    assert_eq!(verified_baseline["details"]["image_id"], image);
    assert_eq!(verified_baseline["details"]["server_repo"], "backend");
    assert_eq!(verified_baseline["details"]["client_repo"], "consumer");
    assert!(
        stage(&verified, "candidate", Some("consumer"))["details"]["integration_scope_digest"]
            .as_str()
            .is_some()
    );
    assert_eq!(
        verified_baseline["details"]["contract"]["batch_exemptions_present"],
        json!([])
    );
    assert_eq!(
        stage(&verified, "client_e2e", Some("consumer"))["reasons"][0],
        "NO_MATCHING_CONTROLLED_RUN"
    );
    record_e2e(
        &fixture,
        &client,
        "consumer",
        &current,
        "old-image",
        &server_head,
        &format!("sha256:{}", "c".repeat(64)),
    );
    let old_image = report(
        call(&fixture, &["--github", "--record-run", "old-image"]),
        0,
    );
    assert_eq!(
        stage(&old_image, "client_e2e", Some("consumer"))["reasons"][0],
        "E2E_BUILD_OR_IMAGE_CHANGED"
    );
    record_e2e(
        &fixture,
        &client,
        "consumer",
        &current,
        "current-image",
        &server_head,
        &image,
    );
    let e2e = report(
        call(&fixture, &["--github", "--record-run", "current-image"]),
        0,
    );
    assert_eq!(
        stage(&e2e, "client_e2e", Some("consumer"))["verdict"],
        "ready"
    );

    git(
        &client_tree,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "new candidate with old tree",
        ],
    );
    let next = oid(&client_tree, "HEAD");
    accepted(&mut fixture, "C3", "consumer", &next);
    report(
        mocked(
            &fixture,
            &["--record-candidate", &format!("consumer={next}")],
        )
        .output()
        .unwrap(),
        0,
    );
    let refreshed = report(call(&fixture, &baseline), 0);
    assert_eq!(
        stage(&refreshed, "baseline", Some("consumer"))["verdict"],
        "ready"
    );
    assert_eq!(
        stage(&refreshed, "client_e2e", Some("consumer"))["reasons"][0],
        "RUN_CANDIDATE_OR_TREE_CHANGED"
    );
    assert_eq!(
        fs::read_to_string(client_tree.join(exemptions)).unwrap(),
        "GET /other-batch\n"
    );
}
