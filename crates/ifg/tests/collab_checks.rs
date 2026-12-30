use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "commit.gpgsign=false", "-c", "core.hooksPath="])
        .args(args)
        .output()
        .unwrap();
    assert_success(&output);
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn assert_success(output: &Output) {
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

fn id(report: &Value, field: &str) -> String {
    report[field]
        .as_str()
        .unwrap_or_else(|| panic!("{field} missing from {report}"))
        .into()
}

struct Fixture {
    _tmp: tempfile::TempDir,
    path: PathBuf,
    repo: PathBuf,
    remote: PathBuf,
    batch: PathBuf,
    base: String,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap();
        let repo = path.join("checkout");
        let remote = path.join("origin.git");
        let batch = path.join("batch");
        fs::create_dir(&repo).unwrap();
        fs::create_dir(&batch).unwrap();
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.name", "Fixture Coordinator"]);
        git(&repo, &["config", "user.email", "fixture@example.invalid"]);
        fs::write(repo.join(".gitignore"), "/target/\n/.cargo/\n").unwrap();
        fs::write(repo.join("README.md"), "# Initial\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&path, &["init", "--bare", "-b", "main", "origin.git"]);
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&repo, &["checkout", "-b", "topic"]);
        Self {
            _tmp: tmp,
            path,
            repo,
            remote,
            batch,
            base,
        }
    }

    fn manifest(&self, items: &[(&str, &str, &[&str])], checks: Value) -> Value {
        let declared = items.iter().map(|(id, check, paths)| json!({
            "id": id, "group": "B", "repo": "cli", "title": id, "branch": "topic",
            "delivery": "local", "required": true, "required_checks": [check], "paths": paths,
        })).collect::<Vec<_>>();
        let worktrees = items
            .iter()
            .map(|(id, _, _)| ((*id).to_owned(), json!(self.repo)))
            .collect::<serde_json::Map<_, _>>();
        let manifest = json!({
            "schema": "ifg.collab.batch/1", "batch_id": "focused", "revision": 1,
            "title": "Focus", "repos": [{"id": "cli", "kind": "git", "identity": self.remote,
            "base_oid": self.base, "target_ref": "refs/heads/main"}],
            "items": declared, "checks": checks,
        });
        self.write_batch("batch.json", &manifest);
        self.write_batch(
            "local.json",
            &json!({
                "schema": "ifg.collab.local/1", "batch_id": "focused",
                "repos": {"cli": {"root":self.repo, "remote":"origin"}}, "worktrees": worktrees,
            }),
        );
        manifest
    }

    fn write_batch(&self, name: &str, value: &Value) {
        fs::write(self.batch.join(name), value.to_string()).unwrap();
    }

    fn commit(&self) {
        git(&self.repo, &["add", "."]);
        git(&self.repo, &["commit", "-m", "candidate"]);
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ifg"));
        cmd.current_dir(&self.path)
            .env_remove("IRONFORGE_PAT")
            .env_remove("IRONFORGE_URL")
            .env("IRONFORGE_CONFIG_DIR", self.path.join("no-ifg-config"))
            .args(["--no-input", "collab"]);
        cmd
    }

    fn leaf(&self, verb: &str, item: &str, args: &[&str]) -> Output {
        self.command()
            .args(["batch", verb, "--batch"])
            .arg(&self.batch)
            .args(["--item", item])
            .args(args)
            .output()
            .unwrap()
    }

    fn run(&self, item: &str, check: &str, args: &[&str], code: i32) -> Value {
        let mut parameters = vec![
            "--run",
            check,
            "--trust-worktree",
            self.repo.to_str().unwrap(),
        ];
        parameters.extend_from_slice(args);
        parse(self.leaf("check", item, &parameters), code)
    }

    fn verify(&self, item: &str, code: i32) -> Value {
        parse(
            self.command()
                .args(["verify", "--batch"])
                .arg(&self.batch)
                .args(["--item", item, "--stage", "handoff", "--offline"])
                .output()
                .unwrap(),
            code,
        )
    }

    fn rust_source(&self, source: &str) {
        let crate_dir = self.repo.join("crates/ifg");
        fs::create_dir_all(crate_dir.join("src")).unwrap();
        fs::create_dir_all(crate_dir.join("tests")).unwrap();
        fs::write(crate_dir.join("src/lib.rs"), "").unwrap();
        fs::write(
            crate_dir.join("Cargo.toml"),
            "[package]\nname = \"ifg\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            self.repo.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"crates/ifg\"]\n",
        )
        .unwrap();
        fs::write(
            self.repo.join("Cargo.lock"),
            "version = 3\n\n[[package]]\nname = \"ifg\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(crate_dir.join("tests/collab_checks.rs"), source).unwrap();
    }
}

fn parse(output: Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    if output.stdout.is_empty() {
        return Value::Null;
    }
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| panic!("{err}: {output:?}"))
}

fn docs_check() -> Value {
    json!([{"id": "docs", "kind": "docs", "accepts": ["local_review"], "expected": {"selection": "docs"}}])
}

fn test_check(required: &[&str], optional: &[&str]) -> Value {
    json!([{"id": "focused", "kind": "test", "accepts": ["local_review"], "expected": {
        "selection": "ifg:collab_checks", "required_cases": required, "optional_cases": optional}}])
}

#[test]
fn preview_explains_renames_untracked_changes_and_shared_entry_without_building() {
    let f = Fixture::new();
    f.manifest(
        &[("B1", "docs", &["notes/"]), ("B2", "docs", &["notes/"])],
        docs_check(),
    );
    fs::create_dir(f.repo.join("notes")).unwrap();
    git(&f.repo, &["mv", "README.md", "notes/guide.md"]);
    for path in [
        "crates/ifg/src/cli.rs",
        "crates/ifg/src/cmd/search.rs",
        "crates/ifg-client/src/lib.rs",
        "mystery.cfg",
    ] {
        let path = f.repo.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "sample").unwrap();
    }
    let before = git(&f.repo, &["status", "--porcelain=v1"]);
    let result = parse(f.leaf("check", "B1", &[]), 0);
    assert_eq!(result["complete"], true);
    assert_eq!(result["dirty"], true);
    assert_eq!(
        result["impact"]["reasons"],
        json!(["IMPACT_REVIEW_REQUIRED"])
    );
    assert_eq!(result["impact"]["uncovered_paths"], json!(["mystery.cfg"]));
    let rows = result["impact"]["suggestions"].as_array().unwrap();
    for expected in [
        "docs",
        "ifg:cli",
        "ifg:search_subcommands",
        "ifg-client:contract",
        "relevant-isolated-e2e",
    ] {
        assert_eq!(
            rows.iter()
                .filter(|row| row["selection"] == expected)
                .count(),
            1
        );
    }
    let docs = rows.iter().find(|row| row["selection"] == "docs").unwrap();
    assert_eq!(
        docs["rules"]["markdown"],
        json!(["README.md", "notes/guide.md"])
    );
    assert!(result["impact"]["shared_paths"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["path"] == "crates/ifg/src/cli.rs"
            && row["affected_items"] == json!(["B1", "B2"])));
    assert_eq!(git(&f.repo, &["status", "--porcelain=v1"]), before);
    assert!(!f.repo.join("target").exists());
    assert!(!f.batch.join("p1").exists());
    assert!(!f.batch.join(".ifg-p1.lock").exists());
}

#[test]
fn rejects_untrusted_worktree_arbitrary_selection_and_incomplete_facts_without_running() {
    let f = Fixture::new();
    let mut manifest = f.manifest(&[("B1", "docs", &[])], docs_check());
    fs::write(f.repo.join("README.md"), "# Candidate\n").unwrap();
    f.commit();
    let wrong = f.leaf(
        "check",
        "B1",
        &[
            "--run",
            "docs",
            "--trust-worktree",
            f.path.to_str().unwrap(),
        ],
    );
    assert_ne!(wrong.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("WORKTREE_NOT_TRUSTED"));
    manifest["checks"][0]["expected"]["selection"] = json!("cargo test --workspace");
    f.write_batch("batch.json", &manifest);
    let malicious = f.leaf(
        "check",
        "B1",
        &[
            "--run",
            "docs",
            "--trust-worktree",
            f.repo.to_str().unwrap(),
        ],
    );
    assert_ne!(malicious.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&malicious.stderr).contains("CHECK_SELECTION_UNSUPPORTED"));
    manifest["checks"][0]["expected"]["selection"] = json!("docs");
    manifest["repos"][0]["base_oid"] = json!("1111111111111111111111111111111111111111");
    f.write_batch("batch.json", &manifest);
    assert_eq!(parse(f.leaf("check", "B1", &[]), 0)["complete"], false);
    assert_ne!(
        f.leaf(
            "check",
            "B1",
            &[
                "--run",
                "docs",
                "--trust-worktree",
                f.repo.to_str().unwrap()
            ]
        )
        .status
        .code(),
        Some(0)
    );
    assert!(!f.batch.join("p1/runs").exists());
    assert!(!f.repo.join("target").exists());
}

#[test]
fn one_docs_run_supports_two_independent_p0_reviews_and_revocation() {
    let f = Fixture::new();
    f.manifest(
        &[
            ("B1", "docs", &["README.md"]),
            ("B2", "docs", &["guide.md"]),
        ],
        docs_check(),
    );
    fs::write(f.repo.join("README.md"), "# Guide\n[Read it](guide.md)\n").unwrap();
    fs::write(f.repo.join("guide.md"), "# Changes\n").unwrap();
    f.commit();
    let run = f.run("B1", "docs", &[], 0);
    assert_eq!(
        run["run"]["result"]["result"]["steps"],
        json!({
            "git_diff_check": true, "markdown_content_and_links": true,
        })
    );
    let run_id = id(&run, "run_id");
    let first = parse(
        f.leaf("submit", "B1", &["--run-id", &run_id, "--run-id", &run_id]),
        0,
    );
    let second = parse(f.leaf("submit", "B2", &["--run-id", &run_id]), 0);
    assert_eq!(first["run_count"], 1);
    assert_eq!(second["run_count"], 1);
    assert_eq!(first["evidence"][0]["source"], "agent_report");
    assert!(!f.batch.join("review.json").exists());
    let attempt = id(&first, "attempt_id");
    let second_attempt = id(&second, "attempt_id");
    let preview = parse(f.leaf("review", "B1", &["--attempt", &attempt]), 0);
    let second_preview = parse(f.leaf("review", "B2", &["--attempt", &second_attempt]), 0);
    let plan = id(&preview, "review_digest");
    let acceptance = [
        "--attempt",
        &attempt,
        "--accept",
        &plan,
        "--reason",
        "Verified both Markdown steps",
    ];
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(f.batch.join(".ifg-p1.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let busy = f.leaf("review", "B1", &acceptance);
    assert!(
        String::from_utf8_lossy(&busy.stderr).contains("RESOURCE_BUSY"),
        "{busy:?}"
    );
    drop(lock);
    assert_eq!(
        parse(f.leaf("review", "B1", &acceptance), 0)["acknowledgements_written"],
        1
    );
    assert_eq!(
        f.verify("B1", 1)["items"][0]["checks"][0]["verdict"],
        "ready"
    );
    assert_ne!(
        f.verify("B2", 1)["items"][0]["checks"][0]["verdict"],
        "ready"
    );
    // Another item's acceptance must leave B2's preview valid.
    let fresh = parse(f.leaf("review", "B2", &["--attempt", &second_attempt]), 0);
    assert_eq!(fresh["review_digest"], second_preview["review_digest"]);
    // But a competing reviewer of B1 must still obtain a new preview.
    let conflict = f.leaf("review", "B1", &acceptance);
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("PLAN_CHANGED"));
    let replay = parse(f.leaf("submit", "B2", &["--run-id", &run_id]), 0);
    assert_eq!(replay["attempt_id"], second_attempt);
    assert_eq!(replay["writes_performed"], false);
    let current = second_preview;
    let basis_path = f.path.join("basis.json");
    fs::write(
        &basis_path,
        json!({(id(&second["evidence"][0], "id")): "Checked second item"}).to_string(),
    )
    .unwrap();
    parse(
        f.leaf(
            "review",
            "B2",
            &[
                "--attempt",
                &second_attempt,
                "--accept",
                &id(&current, "review_digest"),
                "--basis",
                basis_path.to_str().unwrap(),
            ],
        ),
        0,
    );
    let revoke = parse(f.leaf("review", "B1", &["--attempt", &attempt]), 0);
    parse(
        f.leaf(
            "review",
            "B1",
            &[
                "--attempt",
                &attempt,
                "--revoke",
                &id(&revoke, "review_digest"),
            ],
        ),
        0,
    );
    assert_ne!(f.verify("B1", 1)["verdict"], "ready");
    assert_eq!(f.verify("B2", 0)["verdict"], "ready");
}

#[test]
fn blocks_dirty_runs_and_detects_tampering_against_existing_delivery() {
    let f = Fixture::new();
    f.manifest(&[("B1", "docs", &[])], docs_check());
    fs::write(f.repo.join("README.md"), "# Draft\n").unwrap();
    let dirty = f.run("B1", "docs", &[], 0);
    assert_eq!(dirty["run"]["result"]["eligible"], false);
    f.commit();
    assert_ne!(
        f.leaf("submit", "B1", &["--run-id", &id(&dirty, "run_id")])
            .status
            .code(),
        Some(0)
    );
    let clean = f.run("B1", "docs", &[], 0);
    let run_id = id(&clean, "run_id");
    let delivery = parse(f.leaf("submit", "B1", &["--run-id", &run_id]), 0);
    let attempt = id(&delivery, "attempt_id");
    let preview = parse(f.leaf("review", "B1", &["--attempt", &attempt]), 0);
    let record = f.batch.join("p1/runs").join(&run_id).join("result.json");
    let mut tampered = clean["run"].clone();
    tampered["result"]["result"]["outcome"] = json!("failed");
    fs::write(record, tampered.to_string()).unwrap();
    let review = parse(f.leaf("review", "B1", &["--attempt", &attempt]), 0);
    assert_eq!(review["verdict"], "unknown");
    assert!(review["reasons"][0]
        .as_str()
        .unwrap()
        .contains("RUN_RECORD_INVALID"));
    assert_ne!(
        f.leaf(
            "review",
            "B1",
            &[
                "--attempt",
                &attempt,
                "--accept",
                &id(&preview, "review_digest"),
                "--reason",
                "Checked before edit"
            ]
        )
        .status
        .code(),
        Some(0)
    );
    assert!(!f.batch.join("review.json").exists());
}

#[test]
fn actual_cargo_retries_retain_failures_and_require_full_explicit_coverage() {
    let f = Fixture::new();
    f.rust_source(r#"
#[test]
fn flaky_once() {
    let first = std::fs::File::create_new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/ran-before"));
    assert_eq!(first.unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
}
#[test]
fn always_passes() {}
#[test]
#[ignore = "fixture optional"]
fn optional_case() {}
"#);
    f.commit();
    f.manifest(
        &[("B1", "focused", &[])],
        test_check(&["flaky_once", "always_passes"], &["optional_case"]),
    );
    let failed = f.run("B1", "focused", &[], 1);
    let failure_id = id(&failed, "run_id");
    assert_eq!(failed["run"]["result"]["result"]["counts"]["failed"], 1);
    let narrow = f.run("B1", "focused", &["--case", "flaky_once"], 0);
    assert_eq!(narrow["run"]["result"]["eligible"], false);
    assert_ne!(
        f.leaf("submit", "B1", &["--run-id", &id(&narrow, "run_id")])
            .status
            .code(),
        Some(0)
    );
    let unrelated_success = f.run("B1", "focused", &[], 0);
    let failed_attempt = parse(
        f.leaf(
            "submit",
            "B1",
            &["--run-id", &id(&unrelated_success, "run_id")],
        ),
        1,
    );
    assert_eq!(failed_attempt["run_count"], 2);
    let replacement = f.run("B1", "focused", &["--supersedes", &failure_id], 0);
    assert_eq!(
        replacement["run"]["result"]["supersedes"],
        json!([failure_id])
    );
    let supplied = parse(
        f.leaf("submit", "B1", &["--run-id", &id(&replacement, "run_id")]),
        0,
    );
    assert_eq!(supplied["run_count"], 2);
    let attempt = id(&supplied, "attempt_id");
    let preview = parse(f.leaf("review", "B1", &["--attempt", &attempt]), 0);
    parse(
        f.leaf(
            "review",
            "B1",
            &[
                "--attempt",
                &attempt,
                "--accept",
                &id(&preview, "review_digest"),
                "--reason",
                "Observed original failure and full retry",
            ],
        ),
        0,
    );
    assert_eq!(f.verify("B1", 0)["verdict"], "ready");
}

#[test]
fn shared_run_is_evaluated_against_each_items_case_policy() {
    let f = Fixture::new();
    f.rust_source("#[test] fn run() {}\n#[test] #[ignore] fn optional_case() {}\n");
    f.commit();
    f.manifest(
        &[("B1", "required", &[]), ("B2", "optional", &[])],
        json!([
            {"id": "required", "kind": "test", "accepts": ["local_review"],
                "expected": {"selection": "ifg:collab_checks", "required_cases": ["run", "optional_case"]}},
            {"id": "optional", "kind": "test", "accepts": ["local_review"],
                "expected": {"selection": "ifg:collab_checks", "required_cases": ["run"],
                    "optional_cases": ["optional_case"]}},
        ]),
    );
    let run = f.run("B1", "required", &[], 1);
    assert_eq!(
        run["run"]["result"]["result"]["execution_outcome"],
        "passed"
    );
    let run_id = id(&run, "run_id");
    let blocked = parse(f.leaf("submit", "B1", &["--run-id", &run_id]), 1);
    assert_eq!(blocked["evidence"][0]["outcome"], "failed");
    let eligible = parse(f.leaf("submit", "B2", &["--run-id", &run_id]), 0);
    assert_eq!(eligible["evidence"][0]["outcome"], "passed");
    assert_eq!(eligible["evidence"][0]["details"]["run_id"], run_id);
}

#[test]
fn rejects_zero_tests_missing_required_cases_and_unapproved_skip() {
    let f = Fixture::new();
    f.rust_source("pub fn no_cases() {}\n");
    f.commit();
    f.manifest(&[("B1", "focused", &[])], test_check(&[], &[]));
    let zero = f.run("B1", "focused", &[], 1);
    assert_eq!(zero["run"]["result"]["result"]["exit_code"], 0);
    assert_eq!(zero["run"]["result"]["result"]["counts"]["passed"], 0);
    f.rust_source("#[test] fn hit() {}\n#[test] #[ignore] fn skip() {}\n");
    f.commit();
    f.manifest(
        &[("B1", "focused", &[])],
        test_check(&["missing"], &["skip"]),
    );
    let missing = f.run("B1", "focused", &[], 1);
    assert_eq!(missing["run"]["result"]["result"]["outcome"], "failed");
    f.manifest(&[("B1", "focused", &[])], test_check(&["hit"], &[]));
    let skipped = f.run("B1", "focused", &[], 1);
    assert_eq!(
        skipped["run"]["result"]["result"]["counts"]["skipped_cases"],
        json!(["skip"])
    );
    assert_eq!(skipped["run"]["result"]["result"]["outcome"], "failed");
}

#[test]
fn cargo_head_and_build_configuration_drift_leave_unusable_results() {
    let f = Fixture::new();
    let source = format!(
        r#"
#[test]
fn drift() {{
    let work = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::create_dir_all(work.join(".cargo")).unwrap();
    std::fs::write(work.join(".cargo/config.toml"), "[build]\njobs=1\n").unwrap();
    let status = std::process::Command::new("git").current_dir(&work)
        .args(["update-ref", "refs/heads/topic", "{}"]).status().unwrap();
    assert!(status.success());
}}
"#,
        f.base
    );
    f.rust_source(&source);
    f.commit();
    f.manifest(&[("B1", "focused", &[])], test_check(&["drift"], &[]));
    let result = f.run("B1", "focused", &[], 1);
    assert_eq!(result["run"]["result"]["result"]["exit_code"], 0);
    assert_eq!(result["run"]["result"]["eligible"], false);
    let reasons = result["run"]["result"]["result"]["reasons"]
        .as_array()
        .unwrap();
    assert!(reasons.iter().any(|value| value == "CHECK_HEAD_CHANGED"));
    assert!(reasons
        .iter()
        .any(|value| value == "CHECK_ENVIRONMENT_CHANGED"));
}

#[cfg(unix)]
#[test]
fn a_symlink_cannot_redirect_the_batch_lock_or_run_storage() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    f.manifest(&[("B1", "docs", &[])], docs_check());
    fs::write(f.repo.join("README.md"), "# Candidate\n").unwrap();
    f.commit();
    let marker = f.path.join("marker");
    fs::write(&marker, "unchanged").unwrap();
    let path = f.batch.join(".ifg-p1.lock");
    symlink(&marker, &path).unwrap();
    let args = [
        "--run",
        "docs",
        "--trust-worktree",
        f.repo.to_str().unwrap(),
    ];
    assert_ne!(f.leaf("check", "B1", &args).status.code(), Some(0));
    assert_eq!(fs::read_to_string(marker).unwrap(), "unchanged");
    fs::remove_file(path).unwrap();
    let outside = f.path.join("external");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, f.batch.join("p1")).unwrap();
    assert_ne!(f.leaf("check", "B1", &args).status.code(), Some(0));
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}

#[test]
fn preview_routes_changes_to_their_own_suites_and_explains_the_scope() {
    let f = Fixture::new();
    f.manifest(&[("B1", "docs", &["docs/"])], docs_check());
    let changes: &[(&str, &[&str])] = &[
        (
            "crates/ifg/src/batch/prepare/git.rs",
            &["ifg:collab_prepare"],
        ),
        (
            "crates/ifg/src/batch/checks/review.rs",
            &["ifg:collab_checks"],
        ),
        (
            "crates/ifg/src/batch/preflight/merge.rs",
            &["ifg:collab_preflight"],
        ),
        (
            "crates/ifg/src/batch/targets.rs",
            &["ifg:collab_prepare", "ifg:collab_checks"],
        ),
        (
            "crates/ifg/src/batch/changes.rs",
            &["ifg:collab_preflight", "ifg:collab_checks"],
        ),
        (
            "crates/ifg/src/cmd/collab/task_context.rs",
            &["ifg:collab_context"],
        ),
        ("fixtures/openapi/uncovered.txt", &["ifg-client:contract"]),
        (
            "crates/rg-http/tests/collab_groups_tests.rs",
            &["rg-http:collab_groups_tests"],
        ),
    ];
    for (name, _) in changes {
        let file = f.repo.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "change").unwrap();
    }
    fs::write(f.repo.join("unexpected.cfg"), "needs review").unwrap();
    let preview = parse(f.leaf("check", "B1", &[]), 0);
    let impact = &preview["impact"];
    for (path, expected) in changes {
        for selection in *expected {
            let matched = impact["suggestions"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["selection"] == *selection)
                .flat_map(|row| row["rules"].as_object().unwrap().values())
                .flat_map(|paths| paths.as_array().unwrap());
            assert_eq!(
                matched.filter(|p| *p == path).count(),
                1,
                "{selection}: {path}"
            );
        }
    }
    assert_eq!(impact["uncovered_paths"], json!(["unexpected.cfg"]));
    let output = f.leaf("check", "B1", &["--summary"]);
    assert_success(&output);
    let text = String::from_utf8(output.stdout).unwrap();
    for name in [
        "ifg:collab_prepare",
        "crates/ifg/src/batch/prepare/git.rs",
        "unexpected.cfg",
        "IMPACT_REVIEW_REQUIRED",
    ] {
        assert!(text.contains(name), "{text}");
    }
    assert!(!f.repo.join("target").exists());
    assert!(!f.batch.join("p1").exists());
}

#[test]
fn preview_separates_sibling_scopes_without_losing_shared_paths() {
    let f = Fixture::new();
    f.manifest(
        &[
            ("B1", "docs", &["docs/"]),
            ("B2", "docs", &["crates/ifg/src/batch/"]),
        ],
        docs_check(),
    );
    for name in [
        "docs/guide.md",
        "crates/ifg/src/batch/prepare/git.rs",
        "crates/ifg/src/cli.rs",
    ] {
        let file = f.repo.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "example").unwrap();
    }
    for (item, expected, excluded) in [
        ("B1", "docs", "ifg:collab_prepare"),
        ("B2", "ifg:collab_prepare", "docs"),
    ] {
        let preview = parse(f.leaf("check", item, &[]), 0);
        let suggestions = preview["impact"]["suggestions"].as_array().unwrap();
        assert!(suggestions.iter().any(|row| row["selection"] == expected));
        assert!(!suggestions.iter().any(|row| row["selection"] == excluded));
        assert!(suggestions.iter().any(|row| row["selection"] == "ifg:cli"));
        assert_eq!(
            preview["impact"]["shared_paths"][0]["affected_items"],
            json!(["B1", "B2"])
        );
    }
}

#[path = "batch_p12/resources.rs"]
mod p12_resources;

#[path = "batch_p0/evidence.rs"]
mod p0_evidence;

#[path = "batch_p21/advice.rs"]
mod p21_advice;

#[path = "batch_p22/budget.rs"]
mod p22_budget;

#[test]
fn prerequisite_review_changes_still_invalidate_previews() {
    let f = Fixture::new();
    let mut manifest = f.manifest(
        &[
            ("B1", "docs", &["README.md"]),
            ("B2", "docs", &["README.md"]),
        ],
        docs_check(),
    );
    manifest["items"][1]["dependencies"] =
        json!([{"item":"B1","at":"combine","requires":"handoff"}]);
    f.write_batch("batch.json", &manifest);
    fs::write(f.repo.join("README.md"), "# Changed\n").unwrap();
    f.commit();
    let run = id(&f.run("B1", "docs", &[], 0), "run_id");
    let preview = |item| {
        let attempt = id(
            &parse(f.leaf("submit", item, &["--run-id", &run]), 0),
            "attempt_id",
        );
        let plan = parse(f.leaf("review", item, &["--attempt", &attempt]), 0);
        (attempt, id(&plan, "review_digest"))
    };
    let accept = |item, pair: &(String, String)| {
        f.leaf(
            "review",
            item,
            &[
                "--attempt",
                &pair.0,
                "--accept",
                &pair.1,
                "--reason",
                "checked contents",
            ],
        )
    };
    let first = preview("B1");
    let second = preview("B2");
    assert_success(&accept("B1", &first));
    let conflict = accept("B2", &second);
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("PLAN_CHANGED"));
    let updated = preview("B2");
    assert_eq!(updated.0, second.0);
    assert_ne!(updated.1, second.1);
    assert_success(&accept("B2", &updated));
}

#[test]
fn only_the_fixed_local_git_workflow_suite_enables_file_transport() {
    let f = Fixture::new();
    f.rust_source(
        r#"#[test] fn ordinary() {
        assert_eq!(std::env::var("GIT_ALLOW_PROTOCOL").unwrap(), "");
    }"#,
    );
    fs::write(
        f.repo.join("crates/ifg/tests/collab_batch_workflow.rs"),
        r#"#[test] fn workflow() {
        assert_eq!(std::env::var("GIT_ALLOW_PROTOCOL").unwrap(), "file");
    }"#,
    )
    .unwrap();
    let mut checks = test_check(&["ordinary"], &[]);
    checks.as_array_mut().unwrap().push(
        json!({"id":"workflow","kind":"test","accepts":["local_review"],
        "expected":{"selection":"ifg:collab_batch_workflow","required_cases":["workflow"]}}),
    );
    f.manifest(&[("B1", "focused", &[]), ("B2", "workflow", &[])], checks);
    f.commit();
    for (item, check) in [("B1", "focused"), ("B2", "workflow")] {
        let report = f.run(item, check, &[], 0);
        assert_eq!(report["run"]["result"]["result"]["counts"]["passed"], 1);
    }
}
