use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const SECRET: &str = "ifp_UNTRANSFERABLE_6f2fdbc69a5f";

struct Fixture {
    home: TempDir,
    root: PathBuf,
    batch: PathBuf,
    repo: PathBuf,
    tree: PathBuf,
    base: String,
    head: String,
}

impl Fixture {
    fn new() -> Self {
        let home = TempDir::new().unwrap();
        let root = home.path().canonicalize().unwrap();
        let batch = root.join("batch");
        let repo = root.join("repo");
        let tree = root.join("checkout");
        let origin = root.join("origin.git");
        fs::create_dir(&batch).unwrap();
        git(&root, &["init", "-b", "main", "repo"]);
        git(&root, &["init", "--bare", "-b", "main", "origin.git"]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        fs::write(repo.join("README.md"), "# Original\n").unwrap();
        fs::write(repo.join(".gitignore"), "/generated.md\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "topic",
                tree.to_str().unwrap(),
                "main",
            ],
        );
        fs::write(tree.join("README.md"), "# Updated\n").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-m", "candidate"]);
        let head = git(&tree, &["rev-parse", "HEAD"]);
        let declaration = |id, dependencies| {
            json!({
                "id":id,"group":"A","title":SECRET,"repo":"cli","branch":"topic",
                "required":true,"required_checks":["docs"],"delivery":"local","paths":["README.md"],
                "dependencies":dependencies,
            })
        };
        write(
            &batch.join("batch.json"),
            &json!({
                "schema":"ifg.collab.batch/1","batch_id":"bundle","revision":1,"title":SECRET,
                "repos":[{"id":"cli","kind":"git","identity":origin,"base_oid":base,
                    "target_ref":"refs/heads/main"}],
                "items":[declaration("A1",json!([])),declaration("A2",json!([{"item":"A1","at":"combine","requires":"handoff"}]))],
                "checks":[{"id":"docs","kind":"docs","accepts":["local_review"],"expected":{"selection":"docs"}}],
            }),
        );
        write(
            &batch.join("local.json"),
            &json!({
                "schema":"ifg.collab.local/1","batch_id":"bundle",
                "repos":{"cli":{"root":repo,"remote":"origin"}}, "worktrees":{"A1":tree,"A2":tree},
            }),
        );
        Self {
            home,
            root,
            batch,
            repo,
            tree,
            base,
            head,
        }
    }

    fn command(&self, verb: &str) -> assert_cmd::Command {
        let mut command = super::cli(&self.home);
        command.args(["collab", "batch", verb]);
        command
    }

    fn call(&self, verb: &str, args: &[&str], status: i32) -> Value {
        let out = self
            .command(verb)
            .arg("--batch")
            .arg(&self.batch)
            .args(args)
            .output()
            .unwrap();
        report(out, status)
    }

    fn check(&self, status: i32, retry: Option<&str>) -> String {
        let mut command = self.command("check");
        command
            .arg("--batch")
            .arg(&self.batch)
            .args(["--item", "A1", "--run", "docs", "--trust-worktree"])
            .arg(&self.tree);
        if let Some(previous) = retry {
            command.args(["--supersedes", previous]);
        }
        report(command.output().unwrap(), status)["run_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn accept_shared(&self, run: &str) {
        for item in ["A1", "A2"] {
            let delivery = self.call("submit", &["--item", item, "--run-id", run], 0);
            let attempt = delivery["attempt_id"].as_str().unwrap();
            let review = self.call("review", &["--item", item, "--attempt", attempt], 0);
            self.call(
                "review",
                &[
                    "--item",
                    item,
                    "--attempt",
                    attempt,
                    "--accept",
                    review["review_digest"].as_str().unwrap(),
                    "--reviewer",
                    SECRET,
                    "--reason",
                    SECRET,
                ],
                0,
            );
        }
    }

    fn export(&self, name: &str, more: &[&str]) -> PathBuf {
        let destination = self.root.join(name);
        report(
            self.command("audit")
                .args(["--offline", "--batch"])
                .arg(&self.batch)
                .arg("--export")
                .arg(&destination)
                .args(more)
                .output()
                .unwrap(),
            0,
        );
        destination
    }

    fn verify(&self, path: &Path, local: bool, more: &[&str], status: i32) -> Value {
        let mut command = self.command("audit");
        command.args(["--offline", "--from"]).arg(path);
        if local {
            command.arg("--batch").arg(&self.batch);
        }
        report(command.args(more).output().unwrap(), status)
    }

    fn collect(&self) -> String {
        let out = super::cli(&self.home)
            .args(["collab", "batch", "runs", "--batch"])
            .arg(&self.batch)
            .args(["collect", "--repo-id", "cli", "--checkout"])
            .arg(&self.tree)
            .args([
                "--candidate",
                &self.head,
                "--kind",
                "docs",
                "--selection",
                "ifg",
            ])
            .output()
            .unwrap();
        let run = report(out, 0);
        assert_eq!(run["outcome"], "passed", "{run}");
        run["run_id"].as_str().unwrap().to_owned()
    }
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

fn report(out: Output, status: i32) -> Value {
    assert_eq!(out.status.code(), Some(status), "{out:?}");
    super::report(&out)
}

fn write(path: &Path, value: &Value) {
    fs::write(path, value.to_string()).unwrap();
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn entries(report: &Value) -> &[Value] {
    report["entries"].as_array().unwrap()
}

fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(root)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().into_string().unwrap(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

fn seal(index: &mut Value) {
    index.as_object_mut().unwrap().remove("index_digest");
    index["index_digest"] = format!("sha256:{:x}", Sha256::digest(index.to_string())).into();
}

#[test]
fn redacted_bundle_retains_scope_and_shared_references_and_is_reproducible() {
    let f = Fixture::new();
    let run = f.check(0, None);
    f.accept_shared(&run);
    let first = f.export("first", &["--item", "A2"]);
    let second = f.export("second", &["--item", "A2"]);
    let manifest = read(&first.join("manifest.json"));
    assert_eq!(manifest["scope"]["A1"]["selected"], false);
    assert_eq!(manifest["scope"]["A2"]["selected"], true);
    assert_eq!(manifest["originals"], "omitted");
    let first_files = files(&first);
    assert!(first_files.values().all(|bytes| {
        let text = std::str::from_utf8(bytes).unwrap();
        !text.contains(SECRET)
            && !text.contains(f.root.to_str().unwrap())
            && !text.contains("review.json")
    }));
    let mut later = files(&second);
    later.insert("manifest.json".into(), first_files["manifest.json"].clone());
    assert_eq!(later, first_files);
    let independent = f.verify(&first, false, &[], 0);
    assert_eq!(
        independent["internal_consistency"]["status"], "consistent",
        "{independent}"
    );
    assert_eq!(independent["local_site"]["status"], "not_bound");
    assert_eq!(independent["independent_rerun"]["status"], "not_provided");
    assert_eq!(independent["platform"]["status"], "not_queried");
    assert_eq!(independent["source_originals_verified"], false);
    assert_eq!(
        entries(&independent)
            .iter()
            .filter(|row| row["kind"] == "run" && row["id"] == run)
            .count(),
        1
    );
    assert_eq!(
        entries(&independent)
            .iter()
            .filter(|row| row["kind"] == "run_reference" && row["run_id"] == run)
            .count(),
        2
    );
    let recap = f.call("audit", &["--offline", "--recap"], 0);
    assert_eq!(recap["recap"]["executions"]["focused"], 1);
    assert_eq!(recap["recap"]["deliveries"]["acknowledged_items"], 2);

    let original = f.batch.join(format!("p1/runs/{run}/result.json"));
    let original_bytes = fs::read(&original).unwrap();
    fs::remove_file(&original).unwrap();
    let missing_original = f.export("missing-original", &[]);
    let missing = f.verify(&missing_original, false, &["--strict"], 1);
    assert_eq!(missing["internal_consistency"]["status"], "consistent");
    assert!(entries(&missing)
        .iter()
        .any(|row| row["reason"] == "RUN_RECORD_MISSING"));
    assert_eq!(
        f.verify(&first, false, &[], 0)["internal_consistency"]["status"],
        "consistent"
    );
    fs::write(original, original_bytes).unwrap();
}

#[test]
fn missing_and_tampered_projection_files_identify_the_affected_deliveries() {
    let f = Fixture::new();
    let run = f.check(0, None);
    f.accept_shared(&run);
    let path = f.export("bundle", &[]);
    let index = read(&path.join("manifest.json"));
    let file = index["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["record_id"] == run)
        .unwrap();
    let projection = path.join(file["path"].as_str().unwrap());
    let original = fs::read(&projection).unwrap();
    fs::remove_file(&projection).unwrap();
    let check = f.verify(&path, true, &["--strict"], 1);
    let issue = &check["internal_consistency"]["issues"][0];
    assert_eq!(issue["record_id"], run);
    assert_eq!(issue["affected_items"], json!(["A1", "A2"]));
    assert_eq!(issue["reason"], "PROJECTION_MISSING");
    assert_eq!(check["local_site"]["status"], "unverified");
    fs::write(&projection, b"[]").unwrap();
    assert_eq!(
        f.verify(&path, false, &[], 0)["internal_consistency"]["issues"][0]["reason"],
        "PROJECTION_DIGEST_MISMATCH"
    );
    fs::write(&projection, original).unwrap();

    let findings = path.join("findings.json");
    let mut content = read(&findings);
    let first = content
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["kind"] == "run_reference")
        .unwrap();
    first["run_id"] = "absent-run".into();
    write(&findings, &content);
    let mut updated = index;
    updated["files"][1]["bytes"] = content.to_string().len().into();
    updated["files"][1]["digest"] =
        format!("sha256:{:x}", Sha256::digest(content.to_string())).into();
    seal(&mut updated);
    write(&path.join("manifest.json"), &updated);
    assert_eq!(
        f.verify(&path, false, &[], 0)["internal_consistency"]["issues"][0]["reason"],
        "BUNDLE_REFERENCES_INVALID"
    );
}

#[test]
fn bundle_only_reports_a_new_matched_run_for_its_actual_selection() {
    let f = Fixture::new();
    let run = f.check(0, None);
    f.accept_shared(&run);
    f.call(
        "integration",
        &[
            "--offline",
            "--record-candidate",
            &format!("cli={}", f.head),
        ],
        0,
    );
    let old = f.collect();
    f.call("integration", &["--offline", "--record-run", &old], 0);
    let path = f.export("bundle", &[]);
    let check = f.verify(&path, true, &[], 0);
    assert_eq!(check["local_site"]["status"], "consistent", "{check}");
    assert_eq!(check["independent_rerun"]["status"], "not_provided");
    let old_check = f.verify(&path, true, &["--rerun", &old], 0);
    assert_eq!(
        old_check["independent_rerun"]["runs"][0]["reason"],
        "RUN_ALREADY_IN_BUNDLE"
    );
    let current = f.collect();
    let check = f.verify(&path, true, &["--rerun", &current], 0);
    assert_eq!(
        check["independent_rerun"]["status"], "passed_for_selection",
        "{check}"
    );
    assert_eq!(check["independent_rerun"]["runs"][0]["selection"], "ifg");
    assert_eq!(
        check["independent_rerun"]["runs"][0]["source_run_ids"],
        json!([old])
    );
    assert_eq!(
        check["independent_rerun"]["reviewer_independence"],
        "unverified"
    );
    let new_record = read(
        &f.batch
            .join(format!("p1/integration-runs/{current}/result.json")),
    );
    let time = new_record["observed_at"].as_str().unwrap();
    let (second, fraction) = time.trim_end_matches('Z').split_once('.').unwrap();
    let fraction: u32 = fraction.parse().unwrap();
    let manifest_path = path.join("manifest.json");
    let mut same_second = read(&manifest_path);
    same_second["observed_at"] = format!("{second}.{:09}Z", fraction - 1).into();
    seal(&mut same_second);
    write(&manifest_path, &same_second);
    assert_eq!(
        f.verify(&path, true, &["--rerun", &current], 0)["independent_rerun"]["status"],
        "passed_for_selection"
    );

    fs::remove_file(f.batch.join("local.json")).unwrap();
    let no_worktree = f.verify(&path, true, &["--rerun", &current], 0);
    assert_eq!(no_worktree["internal_consistency"]["status"], "consistent");
    assert_eq!(no_worktree["local_site"]["status"], "unverified");
    assert_eq!(no_worktree["independent_rerun"]["status"], "unverified");
}

#[test]
fn local_target_changes_preserve_the_historical_projection() {
    let f = Fixture::new();
    let run = f.check(0, None);
    f.accept_shared(&run);
    let path = f.export("bundle", &[]);
    git(&f.repo, &["update-ref", "refs/heads/main", &f.head]);
    let moved = f.verify(&path, true, &[], 0);
    assert_eq!(moved["internal_consistency"]["status"], "consistent");
    assert_eq!(moved["local_site"]["status"], "different");
    let row = &moved["local_site"]["comparisons"][0];
    assert_eq!(row["reason"], "LOCAL_TARGET_MISMATCH");
    assert_eq!(row["historical_target"], f.base);
    assert_eq!(row["current_target"], f.head);
}

#[test]
fn a_late_failure_changes_site_evidence_and_a_retry_retains_the_replacement_edge() {
    let mut f = Fixture::new();
    fs::write(
        f.tree.join("README.md"),
        "# Update\n[Generated](generated.md)\n",
    )
    .unwrap();
    fs::write(f.tree.join("generated.md"), "# Generated\n").unwrap();
    git(&f.tree, &["add", "."]);
    git(&f.tree, &["commit", "-m", "add a generated reference"]);
    f.head = git(&f.tree, &["rev-parse", "HEAD"]);
    let original = f.check(0, None);
    f.accept_shared(&original);
    let passed = f.export("passed", &[]);
    fs::remove_file(f.tree.join("generated.md")).unwrap();
    let late_failure = f.check(1, None);
    let differing = f.verify(&passed, true, &[], 0);
    assert_eq!(differing["internal_consistency"]["status"], "consistent");
    assert_eq!(differing["local_site"]["status"], "different");
    assert!(differing["local_site"]["comparisons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["reason"] == "LOCAL_EVIDENCE_CHANGED"));
    let failed = f.export("failed", &[]);
    let projected = f.verify(&failed, false, &["--strict"], 1);
    assert_eq!(
        projected["internal_consistency"]["status"], "consistent",
        "{projected}"
    );
    assert!(entries(&projected).iter().any(|row| row["kind"] == "run"
        && row["id"] == late_failure
        && row["outcome"] == "failed"
        && row["reason"] == "UNSUBMITTED_RUN_FAILURE"));
    fs::write(f.tree.join("generated.md"), "# Generated\n").unwrap();
    let retry = f.check(0, Some(&late_failure));
    f.accept_shared(&retry);
    let recovered = f.export("recovered", &[]);
    let verified = f.verify(&recovered, false, &[], 0);
    assert_eq!(
        verified["internal_consistency"]["status"], "consistent",
        "{verified}"
    );
    assert!(entries(&verified)
        .iter()
        .any(|row| row["kind"] == "run_replacement"
            && row["run_id"] == retry
            && row["supersedes"] == late_failure));
}

#[test]
fn manual_evidence_can_be_transferred_without_review_text_or_a_synthetic_run() {
    let f = Fixture::new();
    let manifest_path = f.batch.join("batch.json");
    let mut manifest = read(&manifest_path);
    manifest["checks"] = json!([{"id":"docs", "kind":"manual", "accepts":["manual"],"expected":{"selection":"manual"}}]);
    write(&manifest_path, &manifest);
    let mut review = json!({"schema":"ifg.collab.review/1", "batch_id":"bundle", "revision":1,
        "selections":[], "acknowledgements":[]});
    for item in ["A1", "A2"] {
        let path = f.batch.join(format!("deliveries/{item}/manual.json"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let delivery = json!({"schema":"ifg.collab.delivery/1", "batch_id":"bundle", "revision":1,
            "item_id":item, "attempt_id":"manual", "candidate_oid":f.head,
            "evidence":[{"id":SECRET,"check_id":"docs","source":"manual","outcome":"passed",
                "subject":{"repo":"cli","oid":f.head},"details":{"selection":"manual", "notes":SECRET},
                "observed_at":"2026-01-01T00:00:00Z"}],
        });
        write(&path, &delivery);
        let digest = format!("sha256:{:x}", Sha256::digest(delivery.to_string()));
        review["selections"].as_array_mut().unwrap().push(json!({
            "item_id":item,"attempt_id":"manual","candidate_oid":f.head,"delivery_digest":digest,
        }));
        review["acknowledgements"].as_array_mut().unwrap().push(json!({
            "item_id":item,"attempt_id":"manual","evidence_id":SECRET,"check_id":"docs",
            "delivery_digest":digest,"decision":"accepted","reviewer":SECRET,"reviewed_at":"2026-01-01T00:01:00Z",
            "basis":SECRET,
        }));
    }
    write(&f.batch.join("review.json"), &review);
    let path = f.export("manual-bundle", &[]);
    let result = f.verify(&path, true, &[], 0);
    assert_eq!(
        result["internal_consistency"]["status"], "consistent",
        "{result}"
    );
    assert!(entries(&result).iter().any(|row| row["kind"] == "evidence"
        && row["acknowledged_source"] == "manual"
        && row["recorded_outcome"] == "passed"));
    assert!(!entries(&result).iter().any(|row| row["kind"] == "run"));
    assert!(!result.to_string().contains(SECRET));
    review["acknowledgements"][0]["decision"] = "revoked".into();
    write(&f.batch.join("review.json"), &review);
    let changed = f.verify(&path, true, &[], 0);
    assert_eq!(changed["local_site"]["status"], "different");
}

#[test]
fn indexed_files_cannot_escape_and_existing_directories_are_never_replaced() {
    let f = Fixture::new();
    let existing = f.root.join("empty");
    fs::create_dir(&existing).unwrap();
    let duplicate = f
        .command("audit")
        .args(["--offline", "--batch"])
        .arg(&f.batch)
        .arg("--export")
        .arg(&existing)
        .output()
        .unwrap();
    assert_eq!(duplicate.status.code(), Some(2), "{duplicate:?}");
    assert_eq!(fs::read_dir(&existing).unwrap().count(), 0);
    let concurrent = f.root.join("concurrent");
    let mut statuses = std::thread::scope(|scope| {
        let export = || {
            f.command("audit")
                .args(["--offline", "--batch"])
                .arg(&f.batch)
                .arg("--export")
                .arg(&concurrent)
                .output()
                .unwrap()
                .status
                .code()
                .unwrap()
        };
        let a = scope.spawn(export);
        let b = scope.spawn(export);
        [a.join().unwrap(), b.join().unwrap()]
    });
    statuses.sort();
    assert_eq!(statuses, [0, 2]);
    assert_eq!(
        f.verify(&concurrent, false, &[], 0)["internal_consistency"]["status"],
        "consistent"
    );
    assert!(!fs::read_dir(&f.root).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".ifg-bundle-")));

    let path = f.export("bundle", &[]);
    let index = path.join("manifest.json");
    let original = read(&index);
    for unsafe_path in [
        "../findings.json",
        "nested/findings.json",
        "/etc/passwd",
        "C:\\notes.txt",
    ] {
        let mut tampered = original.clone();
        tampered["files"][1]["path"] = unsafe_path.into();
        seal(&mut tampered);
        write(&index, &tampered);
        let out = f
            .command("audit")
            .args(["--offline", "--from"])
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(out.stdout.is_empty());
    }
    write(&index, &original);
    fs::write(path.join("unindexed.json"), b"[]").unwrap();
    let out = f
        .command("audit")
        .args(["--offline", "--from"])
        .arg(&path)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    fs::remove_file(path.join("unindexed.json")).unwrap();
    assert_eq!(
        f.verify(&path, false, &[], 0)["internal_consistency"]["status"],
        "consistent"
    );
}

#[cfg(unix)]
#[test]
fn bundles_reject_linked_paths_and_verify_without_invoking_programs() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let f = Fixture::new();
    let path = f.export("bundle", &[]);
    let findings = path.join("findings.json");
    let outside = f.root.join("outside.json");
    fs::rename(&findings, &outside).unwrap();
    symlink(&outside, &findings).unwrap();
    let linked = f.verify(&path, false, &["--strict"], 1);
    assert_eq!(linked["internal_consistency"]["status"], "inconsistent");
    assert_eq!(
        linked["internal_consistency"]["issues"][0]["path"],
        "findings.json"
    );
    fs::remove_file(&findings).unwrap();
    fs::rename(&outside, &findings).unwrap();
    let alias = f.root.join("alias");
    symlink(&f.root, &alias).unwrap();
    let out = f
        .command("audit")
        .args(["--offline", "--from"])
        .arg(alias.join("bundle"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");

    let out = f
        .command("audit")
        .args(["--batch"])
        .arg(&f.batch)
        .args(["--offline", "--export"])
        .arg(alias.join("new-bundle"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("symbolic links"));
    assert!(!f.root.join("new-bundle").exists());

    let bins = f.root.join("sentinels");
    fs::create_dir(&bins).unwrap();
    let marker = f.root.join("executed");
    for tool in ["git", "cargo", "cargoy", "docker", "gh", "curl"] {
        let script = bins.join(tool);
        fs::write(&script, "#!/bin/sh\n: > \"$AUDIT_MARKER\"\nexit 91\n").unwrap();
        fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let empty = f.root.join("empty");
    fs::create_dir(&empty).unwrap();
    fs::rename(&f.batch, f.root.join("absent-batch")).unwrap();
    let out = f
        .command("audit")
        .args(["--offline", "--from"])
        .arg(&path)
        .current_dir(&empty)
        .env("PATH", &bins)
        .env("AUDIT_MARKER", &marker)
        .env("IRONFORGE_URL", "http://127.0.0.1:1")
        .output()
        .unwrap();
    let independent = report(out, 0);
    assert_eq!(independent["internal_consistency"]["status"], "consistent");
    assert_eq!(independent["local_site"]["status"], "not_bound");
    assert_eq!(fs::read_dir(empty).unwrap().count(), 0);
    assert!(!marker.exists());
}

#[test]
fn scope_carries_replacement_and_reevaluates_which_deliveries_are_required() {
    let f = Fixture::new();
    let manifest_path = f.batch.join("batch.json");
    let mut manifest = read(&manifest_path);
    manifest["items"][0]["disposition"] = "replaced".into();
    manifest["items"][0]["reason"] = SECRET.into();
    manifest["items"][0]["replaced_by"] = "A2".into();
    manifest["items"][1]["dependencies"] = json!([]);
    manifest["items"][1]["required"] = false.into();
    write(&manifest_path, &manifest);
    let path = f.export("replaced", &["--item", "A1"]);
    let verified = f.verify(&path, false, &[], 0);
    assert_eq!(
        verified["internal_consistency"]["status"], "consistent",
        "{verified}"
    );
    assert_eq!(verified["scope"]["A1"]["required"], false);
    assert_eq!(verified["scope"]["A2"]["required"], true);
    assert!(entries(&verified)
        .iter()
        .any(|row| row["kind"] == "item" && row["id"] == "A1" && row["replaced_by"] == "A2"));
    assert!(!verified.to_string().contains(SECRET));
}

#[test]
fn shared_run_changes_agree_across_snapshots_budgets_and_bundles() {
    let f = Fixture::new();
    let run = f.check(0, None);
    f.accept_shared(&run);
    let base = f.call("snapshot", &["--offline", "--out", "baseline.json"], 0);
    let package = f.export("review", &[]);
    write(
        &f.root.join("budget.json"),
        &json!({
            "schema":"ifg.collab.resource-budget-input/1","estimates":{"A":1024}
        }),
    );
    let original = f.batch.join(format!("p1/runs/{run}/result.json"));
    let data = fs::read(&original).unwrap();
    for available in [true, false, true] {
        if available {
            fs::write(&original, &data).unwrap();
        } else {
            fs::remove_file(&original).unwrap();
        }
        let status = if available { 0 } else { 1 };
        let review = f.verify(&package, true, &["--strict"], status);
        let audit = f.call("audit", &["--offline", "--strict", "--recap"], status);
        let advice = f.call("resources", &["--advice", "--budget", "budget.json"], 0);
        let delta = f.call(
            "integration",
            &["--offline", "--compact", "--since", "baseline.json"],
            0,
        );
        for report in [&review, &audit, &advice, &delta] {
            assert_eq!(report["manifest_digest"], base["manifest_digest"]);
        }
        assert_eq!(review["internal_consistency"]["status"], "consistent");
        assert_eq!(review["local_site"]["status"] == "consistent", available);
        assert_eq!(audit["recap"]["deliveries"]["referenced_runs"], 1);
        assert_eq!(
            audit["recap"]["executions"]["focused"],
            u64::from(available)
        );
        assert_eq!(audit["counts"], delta["delivery_counts"]);
        assert_eq!(delta["comparison"]["total"] == 0, available);
        assert_eq!(
            advice["revalidation"]["plan"]["branch"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let items = advice["revalidation"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        for item in items {
            assert_eq!(item["formal_verdict"] == "ready", available);
            assert_eq!(item["checks"][0]["status"] == "reusable", available);
        }
        assert!(advice["resources"]["build_budget"]["selected_groups"]
            .as_array()
            .unwrap()
            .is_empty());
    }
}
