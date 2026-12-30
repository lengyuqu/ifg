use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Output};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

fn git(root: &Path, args: &[&str]) -> String {
    let output = Process::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?} {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

struct Fixture {
    home: TempDir,
    batch: PathBuf,
    repo: PathBuf,
    origin: PathBuf,
    base: String,
}

impl Fixture {
    fn new() -> Self {
        let home = TempDir::new().unwrap();
        let root = home.path().canonicalize().unwrap();
        let batch = root.join("batch");
        let repo = root.join("repo");
        let origin = root.join("origin.git");
        fs::create_dir(&batch).unwrap();
        git(&root, &["init", "-b", "main", "repo"]);
        git(&root, &["init", "--bare", "-b", "main", "origin.git"]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        fs::write(repo.join("README.md"), "# Heading\n").unwrap();
        fs::write(repo.join(".gitignore"), "/target/\n/.cargo/\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        Self {
            home,
            batch,
            repo,
            origin,
            base,
        }
    }

    fn worktree(&self, branch: &str) -> PathBuf {
        let root = self.repo.with_file_name(branch);
        git(
            &self.repo,
            &[
                "worktree",
                "add",
                "-b",
                branch,
                root.to_str().unwrap(),
                "main",
            ],
        );
        fs::write(root.join("README.md"), format!("# Updated {branch}\n")).unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "candidate"]);
        root
    }

    fn manifest(&self, items: &[(&str, &str, &Path)], checks: Value) {
        let declared: Vec<_> = items
            .iter()
            .map(|(id, check, tree)| {
                json!({"id":id,"group":&id[..1],"title":id,"repo":"cli",
                "branch":tree.file_name().unwrap().to_str().unwrap(),"required":true,
                "required_checks":[check],"delivery":"local","paths":["README.md"]})
            })
            .collect();
        let worktrees = items
            .iter()
            .map(|(id, _, path)| (id.to_string(), json!(path)))
            .collect::<serde_json::Map<_, _>>();
        self.write("batch.json", &json!({
            "schema":"ifg.collab.batch/1","batch_id":"audit","revision":1,"title":"Audit fixtures",
            "repos":[{"id":"cli","kind":"git","identity":self.origin,"base_oid":self.base,
                "target_ref":"refs/heads/main"}],
            "items":declared,"checks":checks,
        }));
        self.write(
            "local.json",
            &json!({
                "schema":"ifg.collab.local/1","batch_id":"audit",
                "repos":{"cli":{"root":self.repo,"remote":"origin"}},"worktrees":worktrees,
            }),
        );
    }

    fn write(&self, name: &str, data: &Value) {
        let path = self.batch.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data.to_string()).unwrap();
    }

    fn read(&self, name: &str) -> Value {
        serde_json::from_slice(&fs::read(self.batch.join(name)).unwrap()).unwrap()
    }

    fn command(&self, verb: &str) -> assert_cmd::Command {
        let mut command = super::cli(&self.home);
        command
            .args(["collab", "batch", verb, "--batch"])
            .arg(&self.batch);
        command
    }

    fn call(&self, verb: &str, args: &[&str], status: i32) -> Value {
        report(self.command(verb).args(args).output().unwrap(), status)
    }

    fn audit(&self, args: &[&str], status: i32) -> Value {
        let mut command = self.command("audit");
        let output = command.arg("--offline").args(args).output().unwrap();
        if args.contains(&"--compact") {
            assert!(output.stdout.len() <= 8192);
            assert_eq!(output.stdout.iter().filter(|&&c| c == b'\n').count(), 1);
        }
        report(output, status)
    }

    fn check(&self, item: &str, tree: &Path, check: &str, args: &[&str], status: i32) -> String {
        let mut command = self.command("check");
        let output = command
            .args(["--item", item, "--run", check, "--trust-worktree"])
            .arg(tree)
            .args(args)
            .output()
            .unwrap();
        report(output, status)["run_id"].as_str().unwrap().into()
    }

    fn submit(&self, item: &str, run: &str) -> String {
        self.call("submit", &["--item", item, "--run-id", run], 0)["attempt_id"]
            .as_str()
            .unwrap()
            .into()
    }

    fn accept(&self, item: &str, attempt: &str) {
        let plan = self.call("review", &["--item", item, "--attempt", attempt], 0);
        assert_eq!(plan["verdict"], "ready", "{plan}");
        self.call(
            "review",
            &[
                "--item",
                item,
                "--attempt",
                attempt,
                "--accept",
                plan["review_digest"].as_str().unwrap(),
                "--reviewer",
                "fixture-coordinator",
                "--reason",
                "Reviewed fixture selection",
            ],
            0,
        );
    }

    fn submit_accepted(&self, item: &str, run: &str) -> String {
        let attempt = self.submit(item, run);
        self.accept(item, &attempt);
        attempt
    }
}

fn report(output: Output, status: i32) -> Value {
    assert_eq!(output.status.code(), Some(status), "{output:?}");
    super::report(&output)
}

fn docs_check() -> Value {
    json!({"id":"docs","kind":"docs","accepts":["local_review"],"expected":{"selection":"docs"}})
}

fn entries(value: &Value) -> impl Iterator<Item = &Value> {
    value["entries"].as_array().unwrap().iter()
}

fn item<'a>(value: &'a Value, id: &str) -> &'a Value {
    entries(value)
        .find(|row| row["kind"] == "item" && row["id"] == id)
        .unwrap()
}

fn records(value: &Value, reason: &str) -> Vec<Value> {
    entries(value)
        .filter(|row| row["reason"] == reason)
        .cloned()
        .collect()
}

fn six(fixture: &Fixture, trees: &[PathBuf]) -> Vec<String> {
    let mut runs = Vec::new();
    for (ids, tree) in [["A1", "A2"], ["B1", "B2"], ["C1", "C2"]]
        .into_iter()
        .zip(trees)
    {
        let run = fixture.check(ids[0], tree, "docs", &[], 0);
        for id in ids {
            fixture.submit_accepted(id, &run);
        }
        runs.push(run);
    }
    runs
}

#[test]
fn shared_original_is_counted_once_and_scoped_to_affected_items() {
    let fixture = Fixture::new();
    let trees = [
        fixture.worktree("alpha"),
        fixture.worktree("beta"),
        fixture.worktree("gamma"),
    ];
    fixture.manifest(
        &[
            ("A1", "docs", &trees[0]),
            ("A2", "docs", &trees[0]),
            ("B1", "docs", &trees[1]),
            ("B2", "docs", &trees[1]),
            ("C1", "docs", &trees[2]),
            ("C2", "docs", &trees[2]),
        ],
        json!([docs_check()]),
    );
    let runs = six(&fixture, &trees);
    let all = fixture.audit(&["--strict"], 0);
    assert_eq!(all["counts"]["ready"], 6);
    assert_eq!(entries(&all).filter(|row| row["kind"] == "run").count(), 3);

    let path = fixture
        .batch
        .join(format!("p1/runs/{}/result.json", runs[0]));
    let original = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let missing = fixture.audit(&["--strict"], 1);
    assert_eq!(missing["counts"]["ready"], 4, "{missing}");
    assert_eq!(missing["counts"]["unknown"], 2);
    let gap = entries(&missing)
        .find(|row| row["kind"] == "gap" && row["reason"] == "RUN_RECORD_MISSING")
        .unwrap();
    let impacts: Vec<_> = entries(&missing)
        .filter(|row| row["kind"] == "impact" && row["ref"] == gap["ref"])
        .map(|row| row["item"].as_str().unwrap())
        .collect();
    assert_eq!(impacts, ["A1", "A2"]);
    assert_eq!(
        entries(&missing)
            .filter(|row| row["kind"] == "gap" && row["reason"] == "RUN_RECORD_MISSING")
            .count(),
        1
    );
    assert_eq!(
        fixture.audit(&["--item", "B1", "--strict"], 0)["counts"]["ready"],
        1
    );
    let subset = fixture.audit(&["--item", "A2"], 0);
    assert_eq!(subset["counts"]["unknown"], 1);
    assert!(!entries(&subset).any(|row| row["id"] == "A1"));

    fs::write(&path, b"corrupt").unwrap();
    let invalid = fixture.audit(&["--strict"], 1);
    assert!(!records(&invalid, "RUN_RECORD_INVALID").is_empty());
    fs::write(&path, original).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&path).is_err() {
            assert!(
                !records(&fixture.audit(&["--strict"], 1), "RUN_RECORD_UNAVAILABLE").is_empty()
            );
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert_eq!(fixture.audit(&["--strict"], 0)["counts"]["ready"], 6);
}

#[test]
fn an_unsubmitted_full_failure_survives_a_narrow_pass_until_reacknowledged() {
    let fixture = Fixture::new();
    let tree = fixture.worktree("topic");
    let flag = fixture.repo.with_file_name("pass");
    fs::write(&flag, "").unwrap();
    let member = tree.join("crates/ifg");
    fs::create_dir_all(member.join("src")).unwrap();
    fs::create_dir_all(member.join("tests")).unwrap();
    fs::write(member.join("src/lib.rs"), "").unwrap();
    fs::write(
        tree.join("Cargo.toml"),
        "[workspace]\nresolver='2'\nmembers=['crates/ifg']\n",
    )
    .unwrap();
    fs::write(
        member.join("Cargo.toml"),
        "[package]\nname='ifg'\nversion='0.0.0'\nedition='2021'\n",
    )
    .unwrap();
    fs::write(
        tree.join("Cargo.lock"),
        "version = 3\n[[package]]\nname = \"ifg\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    fs::write(member.join("tests/collab_batch_cli.rs"), format!(
        "#[test] fn full() {{ assert!(std::path::Path::new({flag:?}).exists()); }}\n#[test] fn unrelated() {{}}"
    )).unwrap();
    git(&tree, &["add", "."]);
    git(&tree, &["commit", "-m", "add controlled suite"]);
    fixture.manifest(
        &[("A1", "suite", &tree)],
        json!([{
            "id":"suite","kind":"test","accepts":["local_review"],
            "expected":{"selection":"ifg:collab_batch_cli","required_cases":["full","unrelated"]}
        }]),
    );
    let initial = fixture.check("A1", &tree, "suite", &[], 0);
    fixture.submit_accepted("A1", &initial);
    fixture.audit(&["--strict"], 0);

    fs::remove_file(&flag).unwrap();
    fs::create_dir(tree.join(".cargo")).unwrap();
    let config = tree.join(".cargo/config.toml");
    fs::write(&config, "[build]\nincremental = false\n").unwrap();
    let other_inputs = fixture.check("A1", &tree, "suite", &[], 1);
    fs::remove_file(&config).unwrap();
    let before_late_failure = fixture.audit(&["--strict"], 0);
    assert!(!entries(&before_late_failure).any(|row| row["id"] == other_inputs));

    let failure = fixture.check("A1", &tree, "suite", &[], 1);
    let narrow = fixture.check("A1", &tree, "suite", &["--case", "unrelated"], 0);
    let blocked = fixture.audit(&["--strict"], 1);
    assert_eq!(blocked["verdict"], "blocked");
    assert!(records(&blocked, "UNSUBMITTED_RUN_FAILURE")
        .iter()
        .any(|row| row["id"] == failure));
    assert!(!entries(&blocked).any(|row| row["id"] == narrow));

    fs::write(&flag, "").unwrap();
    let retry = fixture.check("A1", &tree, "suite", &["--supersedes", &failure], 0);
    let attempt = fixture.submit("A1", &retry);
    assert_eq!(fixture.audit(&["--strict"], 1)["verdict"], "blocked");
    fixture.accept("A1", &attempt);
    let recovered = fixture.audit(&["--strict"], 0);
    let replacement = entries(&recovered)
        .find(|row| row["kind"] == "run_replacement" && row["run_id"] == retry)
        .unwrap();
    assert_eq!(replacement["supersedes"], failure);
}

fn manual_check() -> Value {
    json!({"id":"manual","kind":"manual","accepts":["manual"],"expected":{"selection":"manual"}})
}

fn manual_delivery(f: &Fixture, id: &str, tree: &Path) {
    let head = git(tree, &["rev-parse", "HEAD"]);
    let delivery = json!({
        "schema":"ifg.collab.delivery/1", "batch_id":"audit", "revision":1, "item_id":id,
        "attempt_id":"manual", "candidate_oid":head, "evidence":[{
            "id":"human-check", "check_id":"manual", "source":"manual", "outcome":"passed",
            "subject":{"repo":"cli","oid":head}, "details":{"selection":"manual"},
            "observed_at":"2026-01-01T00:00:00Z",
        }],
    });
    let path = format!("deliveries/{id}/manual.json");
    f.write(&path, &delivery);
    let seal = format!(
        "sha256:{:x}",
        Sha256::digest(fs::read(f.batch.join(path)).unwrap())
    );
    let mut review = if f.batch.join("review.json").exists() {
        f.read("review.json")
    } else {
        json!({"schema":"ifg.collab.review/1","batch_id":"audit","revision":1,
            "selections":[],"acknowledgements":[]})
    };
    review["selections"].as_array_mut().unwrap().push(json!({
        "item_id":id, "attempt_id":"manual", "candidate_oid":head, "delivery_digest":seal,
    }));
    review["acknowledgements"].as_array_mut().unwrap().push(json!({
        "item_id":id, "attempt_id":"manual", "evidence_id":"human-check", "check_id":"manual",
        "delivery_digest":seal,"decision":"accepted","reviewer":"lead","reviewed_at":"2026-01-01T00:01:00Z",
        "basis":"non-exported-review-text",
    }));
    f.write("review.json", &review);
}

#[test]
fn historical_manual_missing_dependency_invalid_and_unfinished_are_distinct() {
    let f = Fixture::new();
    let a = f.worktree("alpha");
    let b = f.worktree("beta");
    let c = f.worktree("gamma");
    f.manifest(
        &[
            ("A1", "docs", &a),
            ("B1", "manual", &b),
            ("C1", "manual", &c),
        ],
        json!([docs_check(), manual_check()]),
    );
    let mut manifest = f.read("batch.json");
    manifest["items"][1]["dependencies"] =
        json!([{"item":"A1","at":"combine","requires":"handoff"}]);
    f.write("batch.json", &manifest);
    let run = f.check("A1", &a, "docs", &[], 0);
    let attempt = f.submit_accepted("A1", &run);
    manual_delivery(&f, "B1", &b);
    manual_delivery(&f, "C1", &c);
    let mut intent = f.read(&format!("p1/runs/{run}/intent.json"));
    intent["run_id"] = "unfinished".into();
    f.write("p1/runs/unfinished/intent.json", &intent);
    let clean = f.audit(&["--strict"], 0);
    assert_eq!(item(&clean, "B1")["source"], "manual");
    assert!(entries(&clean).any(|row| row["kind"] == "evidence"
        && row["source"] == "manual"
        && row["run_id"].is_null()
        && row["acknowledged_source"] == "manual"));
    assert!(!clean.to_string().contains("non-exported-review-text"));
    assert!(records(&clean, "RUN_UNFINISHED")
        .iter()
        .any(|row| row["id"] == "unfinished"));

    let path = f.batch.join(format!("p1/runs/{run}/result.json"));
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let subset = f.audit(&["--item", "B1", "--strict"], 1);
    assert_eq!(subset["scope"]["dependency_count"], 1);
    assert_eq!(item(&subset, "B1")["own_verdict"], "ready");
    assert_eq!(item(&subset, "B1")["verdict"], "unknown");
    let related = entries(&subset)
        .find(|row| row["kind"] == "gap" && row["reason"] == "RUN_RECORD_MISSING")
        .unwrap();
    assert!(entries(&subset).any(|row| row["kind"] == "impact"
        && row["ref"] == related["ref"]
        && row["item"] == "B1"
        && row["indirect"] == true));
    assert!(!entries(&subset).any(|row| row["id"] == "C1"));

    fs::write(&path, bytes).unwrap();
    let mut review = f.read("review.json");
    let original_review = review.clone();
    let name = format!("deliveries/A1/{attempt}.json");
    let mut delivery = f.read(&name);
    delivery["p1_run_ids"] = json!([run, run]);
    f.write(&name, &delivery);
    review["selections"][0]["delivery_digest"] = format!(
        "sha256:{:x}",
        Sha256::digest(fs::read(f.batch.join(&name)).unwrap())
    )
    .into();
    f.write("review.json", &review);
    assert!(!records(&f.audit(&["--strict"], 1), "RUN_REFERENCES_INVALID").is_empty());
    review = original_review;
    review["selections"][0]["candidate_oid"] = f.base.clone().into();
    f.write("review.json", &review);
    let conflict = f.audit(&["--strict"], 1);
    assert!(!records(&conflict, "CANDIDATE_CONFLICT").is_empty());
    assert_eq!(item(&conflict, "C1")["verdict"], "ready");
}

#[test]
fn a_new_manifest_revision_requires_new_sealed_runs_and_acknowledgements() {
    let fixture = Fixture::new();
    let trees = [
        fixture.worktree("alpha"),
        fixture.worktree("beta"),
        fixture.worktree("gamma"),
    ];
    fixture.manifest(
        &[
            ("A1", "docs", &trees[0]),
            ("A2", "docs", &trees[0]),
            ("B1", "docs", &trees[1]),
            ("B2", "docs", &trees[1]),
            ("C1", "docs", &trees[2]),
            ("C2", "docs", &trees[2]),
        ],
        json!([docs_check()]),
    );
    let original = six(&fixture, &trees);
    let run_path = fixture
        .batch
        .join(format!("p1/runs/{}/result.json", original[0]));
    let before = fs::read(&run_path).unwrap();
    let mut manifest = fixture.read("batch.json");
    manifest["previous_revision"] = 1.into();
    manifest["revision"] = 2.into();
    manifest["change_note"] = "Fixture changed the delivery policy revision".into();
    fixture.write("batch.json", &manifest);
    let old = fixture.audit(&["--strict"], 1);
    assert_eq!(old["revision"], 2);
    assert_eq!(old["counts"]["unknown"], 6);
    assert_eq!(
        entries(&old)
            .filter(|row| row["kind"] == "gap" && row["reason"] == "RUN_REVISION_OUTDATED")
            .count(),
        3
    );
    assert_eq!(fs::read(&run_path).unwrap(), before);
    let repaired = six(&fixture, &trees);
    assert_ne!(original, repaired);
    assert_eq!(fixture.audit(&["--strict"], 0)["counts"]["ready"], 6);
    assert_eq!(fs::read(&run_path).unwrap(), before);
}

#[test]
fn candidate_and_bound_combination_run_are_verified_from_originals() {
    let f = Fixture::new();
    let tree = f.worktree("topic");
    f.manifest(&[("A1", "manual", &tree)], json!([manual_check()]));
    manual_delivery(&f, "A1", &tree);
    let head = git(&tree, &["rev-parse", "HEAD"]);
    let tree_oid = git(&tree, &["rev-parse", "HEAD^{tree}"]);
    let combined = "p1/integration-runs/combined/result.json";
    let manifest_digest = format!(
        "{:x}",
        Sha256::digest(fs::read(f.batch.join("batch.json")).unwrap())
    );
    let mut original = json!({
        "schema":"ifg.collab.integration-run/1","batch_id":"audit","revision":1,
        "manifest_digest":manifest_digest,"repo":"cli","candidate_oid":head,
        "tree_oid":tree_oid,"run_id":"combined","kind":"docs","selection":"ifg","source":"controlled",
        "outcome":"passed","observed_at":"2026-01-01T02:00:00Z","build":null,"reasons":[],
        "inputs":{"platform":"fixture","environment_sha256":"1".repeat(64),"lock_sha256":null},
        "steps":[
            {"id":"git_diff_check","exit_code":0,"complete":true,"counts":null,"parser":null,"output_sha256":null},
            {"id":"markdown","exit_code":0,"complete":true,"counts":null,"parser":null,"output_sha256":null}
        ],
    });
    original["record_digest"] = format!("{:x}", Sha256::digest(original.to_string())).into();
    f.write(combined, &original);
    f.call(
        "integration",
        &["--offline", "--record-candidate", &format!("cli={head}")],
        0,
    );
    f.call("integration", &["--offline", "--record-run", "combined"], 0);
    let full = f.audit(&["--strict"], 0);
    assert!(entries(&full).any(|row| row["stage"] == "candidate" && row["verdict"] == "ready"));
    assert!(entries(&full).any(|row| row["stage"] == "client_docs" && row["verdict"] == "ready"));
    assert!(!records(&full, "INTEGRATION_RUN_ORIGINAL_VERIFIED").is_empty());

    fs::remove_file(f.batch.join(combined)).unwrap();
    assert!(!records(&f.audit(&["--strict"], 1), "INTEGRATION_RUN_MISSING").is_empty());
    let mut changed = original.clone();
    changed.as_object_mut().unwrap().remove("record_digest");
    changed["observed_at"] = "2026-01-01T03:00:00Z".into();
    changed["record_digest"] = format!("{:x}", Sha256::digest(changed.to_string())).into();
    f.write(combined, &changed);
    assert!(!records(
        &f.audit(&["--strict"], 1),
        "INTEGRATION_RUN_DIGEST_MISMATCH"
    )
    .is_empty());
    f.write(combined, &original);
    let newer = f.worktree("newer");
    let newer_head = git(&newer, &["rev-parse", "HEAD"]);
    git(&f.repo, &["update-ref", "refs/heads/main", &newer_head]);
    assert!(!records(&f.audit(&["--strict"], 1), "CANDIDATE_TARGET_CHANGED").is_empty());
}

#[test]
fn compact_pages_and_argument_failures_have_explicit_contracts() {
    let f = Fixture::new();
    let tree = f.worktree("topic");
    let ids: Vec<_> = (0..80).map(|index| format!("A{index}")).collect();
    let refs: Vec<_> = ids
        .iter()
        .map(|id| (id.as_str(), "manual", tree.as_path()))
        .collect();
    f.manifest(&refs, json!([manual_check()]));
    fs::remove_file(f.batch.join("local.json")).unwrap();
    let full = f.audit(&[], 0);
    let mut page = f.audit(&["--compact"], 0);
    let mut combined = Vec::new();
    let cursor = page["page"]["next_cursor"].as_str().unwrap().to_owned();
    loop {
        combined.extend(entries(&page).cloned());
        let Some(next) = page["page"]["next_cursor"].as_str() else {
            break;
        };
        page = f.audit(&["--compact", "--cursor", next], 0);
    }
    assert_eq!(combined, full["entries"].as_array().unwrap().clone());

    manual_delivery(&f, &ids[79], &tree);
    for args in [
        vec!["--offline", "--compact", "--cursor", &cursor],
        vec!["--offline", "--cursor", "foo"],
        vec!["--offline", "--compact", "--summary"],
        vec!["--offline", "--compact", "--jq", "."],
        vec!["--offline", "--compact", "--json"],
        vec!["--offline", "--item", "absent"],
        vec![],
    ] {
        let out = f.command("audit").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(out.stdout.is_empty());
    }
    fs::write(f.batch.join("batch.json"), "invalid").unwrap();
    assert_eq!(
        f.command("audit")
            .arg("--offline")
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
}

#[cfg(unix)]
fn files(root: &Path, here: &Path, found: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for child in fs::read_dir(root.join(here)).unwrap() {
        let child = child.unwrap();
        let path = here.join(child.file_name());
        if child.file_type().unwrap().is_dir() {
            files(root, &path, found);
        } else {
            found.insert(path, fs::read(child.path()).unwrap());
        }
    }
}

#[cfg(unix)]
#[test]
fn audit_reads_only_and_marks_concurrently_changed_selection_and_dependents() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    let a = f.worktree("alpha");
    let b = f.worktree("beta");
    let c = f.worktree("gamma");
    f.manifest(
        &[
            ("A1", "manual", &a),
            ("B1", "manual", &b),
            ("C1", "manual", &c),
        ],
        json!([manual_check()]),
    );
    let mut plan = f.read("batch.json");
    plan["items"][1]["dependencies"] = json!([{"item":"A1","at":"combine","requires":"handoff"}]);
    f.write("batch.json", &plan);
    for (id, tree) in [("A1", a), ("B1", b), ("C1", c)] {
        manual_delivery(&f, id, &tree);
    }
    let mut before = BTreeMap::new();
    files(&f.batch, Path::new(""), &mut before);
    let refs = git(&f.repo, &["show-ref"]);
    let index = fs::read(f.repo.join(".git/index")).unwrap();
    let bins = f.repo.with_file_name("sentinels");
    fs::create_dir(&bins).unwrap();
    let marker = bins.join("unexpected");
    for tool in ["cargo", "cargoy", "docker", "gh", "curl"] {
        let script = bins.join(tool);
        fs::write(&script, "#!/bin/sh\n: > \"$AUDIT_MARKER\"\nexit 91\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(bins.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    report(
        f.command("audit")
            .args(["--offline", "--strict"])
            .env("PATH", &path)
            .env("AUDIT_MARKER", &marker)
            .output()
            .unwrap(),
        0,
    );
    assert!(!marker.exists());
    let mut after = BTreeMap::new();
    files(&f.batch, Path::new(""), &mut after);
    assert_eq!(before, after);
    assert_eq!(git(&f.repo, &["show-ref"]), refs);
    assert_eq!(fs::read(f.repo.join(".git/index")).unwrap(), index);

    let real_git = Process::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    let hooked = bins.join("git");
    let mut changed = f.read("review.json");
    changed["acknowledgements"][0]["decision"] = "revoked".into();
    let replacement = bins.join("review-next.json");
    fs::write(&replacement, changed.to_string()).unwrap();
    fs::write(&hooked, "#!/bin/sh\nif test -e \"$AUDIT_NEXT\"; then /bin/mv \"$AUDIT_NEXT\" \"$AUDIT_REVIEW\"; fi\nexec \"$AUDIT_GIT\" \"$@\"\n").unwrap();
    fs::set_permissions(&hooked, fs::Permissions::from_mode(0o755)).unwrap();
    let raced = report(
        f.command("audit")
            .args(["--offline", "--strict"])
            .env("PATH", path)
            .env("AUDIT_NEXT", &replacement)
            .env("AUDIT_REVIEW", f.batch.join("review.json"))
            .env(
                "AUDIT_GIT",
                String::from_utf8_lossy(&real_git.stdout).trim(),
            )
            .env("AUDIT_MARKER", &marker)
            .output()
            .unwrap(),
        1,
    );
    assert_eq!(item(&raced, "A1")["verdict"], "unknown");
    assert_eq!(item(&raced, "B1")["verdict"], "unknown");
    assert_eq!(item(&raced, "C1")["verdict"], "ready");
    assert!(!records(&raced, "OBSERVATION_CHANGED").is_empty());
    assert!(!marker.exists());
}
