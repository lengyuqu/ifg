use super::{git, parse, Fixture};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn leaf(fixture: &Fixture, verb: &str) -> Command {
    let mut command = fixture.command();
    command.args(["batch", verb, "--batch"]).arg(&fixture.batch);
    command
}

fn fixture() -> Fixture {
    let fixture = Fixture::new();
    fixture.manifest(
        &[("B3", "docs", &["README.md"])],
        json!([
            {"id":"docs","kind":"docs","accepts":["local_review"],"expected":{"selection":"docs"}}
        ]),
    );
    fixture
}

#[test]
fn resources_are_explicit_and_resolve_shared_targets() {
    let fixture = fixture();
    fixture.rust_source("#[test] fn passes() {}");
    fixture.commit();
    let second = fixture.path.join("second");
    git(
        &fixture.repo,
        &["worktree", "add", "-b", "second", second.to_str().unwrap()],
    );
    let mut batch: Value =
        serde_json::from_slice(&fs::read(fixture.batch.join("batch.json")).unwrap()).unwrap();
    let mut item = batch["items"][0].clone();
    item["id"] = json!("B4");
    item["branch"] = json!("second");
    batch["items"].as_array_mut().unwrap().push(item);
    fixture.write_batch("batch.json", &batch);
    fixture.write_batch(
        "local.json",
        &json!({
            "schema":"ifg.collab.local/1","batch_id":"focused",
            "repos":{"cli":{"root":fixture.repo,"remote":"origin"}},
            "worktrees":{"B3":fixture.repo,"B4":second},
        }),
    );
    let target = fixture.path.join("external-target");
    fs::create_dir(&target).unwrap();
    let extra = fixture.path.join("extra");
    fs::create_dir(&extra).unwrap();
    let before = parse(leaf(&fixture, "resources").output().unwrap(), 0);
    assert!(before["repositories"]["cli"]["before"].is_null());
    assert!(!fixture.batch.join("p1").exists());
    assert!(!fixture.batch.join(".ifg-p1.lock").exists());

    #[cfg(unix)]
    let alias = {
        let alias = fixture.path.join("target-alias");
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        alias
    };
    #[cfg(not(unix))]
    let alias = target.clone();
    for (worktree, target_dir) in [(&fixture.repo, &target), (&second, &alias)] {
        let config = worktree.join(".cargo");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("config.toml"),
            format!("[build]\ntarget-dir = {target_dir:?}\n"),
        )
        .unwrap();
    }
    parse(
        leaf(&fixture, "resources")
            .args(["register", "--repo-id", "cli", "--path"])
            .arg(&extra)
            .output()
            .unwrap(),
        0,
    );
    // Use only the two fixture configs even inside an isolated full run.
    let collected = parse(
        leaf(&fixture, "resources")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .args([
                "collect",
                "--repo-id",
                "cli",
                "--phase",
                "before",
                "--sizes",
            ])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(collected["recommendation"], "serialize_overlapping_builds");
    assert_eq!(collected["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(collected["extra"][0]["resolved"], json!(extra));
    #[cfg(unix)]
    assert!(collected["extra"][0]["allocated_bytes"].is_u64());

    let mut after = leaf(&fixture, "resources");
    after.args([
        "collect",
        "--repo-id",
        "cli",
        "--phase",
        "after",
        "--summary",
    ]);
    assert!(after.output().unwrap().status.success());
    let index = parse(leaf(&fixture, "resources").output().unwrap(), 0);
    assert_eq!(index["repositories"]["cli"]["before"], collected);
    assert_eq!(index["repositories"]["cli"]["after"]["phase"], "after");
    let stored = fixture.batch.join("p1/resources/cli/inventory.json");
    let mut tampered: Value = serde_json::from_slice(&fs::read(&stored).unwrap()).unwrap();
    tampered["repository"] = json!("different");
    fs::write(stored, tampered.to_string()).unwrap();
    assert!(!leaf(&fixture, "resources")
        .output()
        .unwrap()
        .status
        .success());
}

fn spec(command: &mut Command, fixture: &Fixture, action: &str, kind: &str, selection: &str) {
    command
        .arg(action)
        .args(["--repo-id", "cli", "--checkout"])
        .arg(&fixture.repo)
        .args([
            "--candidate",
            &git(&fixture.repo, &["rev-parse", "HEAD"]),
            "--kind",
            kind,
            "--selection",
            selection,
        ]);
}

fn git_dir_changes(dir: &Path) -> (String, Vec<u8>) {
    (
        git(dir, &["status", "--porcelain"]),
        fs::read(dir.join(".git/index")).unwrap(),
    )
}

fn collect(fixture: &Fixture, kind: &str, selection: &str, args: &[&str]) -> Output {
    let mut command = leaf(fixture, "runs");
    spec(&mut command, fixture, "collect", kind, selection);
    command.args(args).output().unwrap()
}

#[test]
fn isolated_docs_is_sealed_and_read_only_inspection_detects_tampering() {
    let fixture = fixture();
    fs::write(
        fixture.repo.join("README.md"),
        "# Updated\n\n[here](README.md)\n",
    )
    .unwrap();
    fixture.commit();
    let before = git_dir_changes(&fixture.repo);
    let empty = parse(leaf(&fixture, "runs").output().unwrap(), 0);
    assert_eq!(empty["runs"], json!([]));
    assert!(!fixture.batch.join("p1").exists());
    let docs = parse(collect(&fixture, "docs", "ifg", &[]), 0);
    assert_eq!(docs["outcome"], "passed", "{docs}");
    assert_eq!(docs["source"], "controlled");
    assert_eq!(docs["steps"].as_array().unwrap().len(), 2);
    assert_eq!(git_dir_changes(&fixture.repo), before);
    let run_id = docs["run_id"].as_str().unwrap();
    let file = fixture
        .batch
        .join("p1/integration-runs")
        .join(run_id)
        .join("result.json");
    let output = parse(
        leaf(&fixture, "runs")
            .args(["show", run_id])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(output, docs);
    let mut altered = docs.clone();
    altered["steps"][0]["complete"] = false.into();
    fs::write(file, altered.to_string()).unwrap();
    assert!(!leaf(&fixture, "runs")
        .args(["show", run_id])
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
fn controlled_cargo_measures_cases_and_manual_or_dirty_runs_stay_incomplete() {
    let fixture = fixture();
    fixture
        .rust_source("#[test] fn passes() {}\n#[test] #[ignore = \"fixture\"] fn deferred() {}\n");
    fixture.commit();
    let before = git_dir_changes(&fixture.repo);

    let cargo = parse(
        collect(
            &fixture,
            "cargo",
            "ifg:collab_checks",
            &["--allow-skip", "collab_checks::deferred=fixture"],
        ),
        0,
    );
    assert_eq!(cargo["outcome"], "passed", "{cargo}");
    assert_eq!(cargo["steps"][0]["counts"]["passed"], 1);
    assert_eq!(cargo["steps"][0]["counts"]["skipped"], 1);
    assert_eq!(git_dir_changes(&fixture.repo), before);

    let file = fixture.path.join("abbreviated.json");
    fs::write(&file, json!({"schema":"cargoy.check/1","ok":true,"cargo_rc":0,"test_output":[
        "test result: ok. 30 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 1.20s"
    ]}).to_string()).unwrap();
    let mut command = leaf(&fixture, "runs");
    spec(
        &mut command,
        &fixture,
        "import",
        "cargo",
        "ifg:collab_checks",
    );
    let imported = parse(
        command
            .args(["--exit-code", "0", "--transcript"])
            .arg(file)
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(imported["outcome"], "incomplete");
    assert_eq!(imported["source"], "manual");
    assert_eq!(imported["steps"][0]["complete"], false);

    fs::write(fixture.repo.join("README.md"), "uncommitted\n").unwrap();
    let dirty_before = git_dir_changes(&fixture.repo);
    let dirty = parse(collect(&fixture, "cargo", "ifg:collab_checks", &[]), 1);
    assert_eq!(dirty["outcome"], "incomplete");
    assert_eq!(dirty["steps"], json!([]));
    assert_eq!(git_dir_changes(&fixture.repo), dirty_before);
}

#[test]
fn controlled_checks_can_use_local_git_fixtures_without_network_transports() {
    let f = fixture();
    f.rust_source(
        r#"
#[test]
fn isolated_git() {
    assert_eq!(std::env::var("GIT_ALLOW_PROTOCOL").unwrap(), "file");
    let dest = std::path::PathBuf::from(std::env::var_os("CARGO_TARGET_DIR").unwrap()).join("empty.git");
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "--bare", "-q"]).arg(&dest).output().unwrap().status;
    assert!(init.success());
    let cloned = std::process::Command::new("git")
        .args(["clone", "--bare", "-q"]).arg(&dest).arg(dest.with_file_name("copy.git"))
        .output().unwrap().status;
    assert!(cloned.success());
}
"#,
    );
    f.commit();
    let before = git_dir_changes(&f.repo);
    let run = parse(collect(&f, "cargo", "ifg:collab_checks", &[]), 0);
    assert_eq!(run["outcome"], "passed");
    assert_eq!(run["steps"][0]["counts"]["passed"], 1);
    assert_eq!(git_dir_changes(&f.repo), before);
    assert!(!f.repo.join("target/copy.git").exists());
}

#[test]
fn failed_collection_exits_nonzero_and_keeps_a_readable_result() {
    let f = fixture();
    f.rust_source("#[test] fn regression() { assert_eq!(1, 2); }\n");
    f.commit();
    let failed = parse(collect(&f, "cargo", "ifg:collab_checks", &[]), 1);
    assert_eq!(failed["outcome"], "failed");
    assert_eq!(failed["steps"][0]["counts"]["failed"], 1);
    assert_eq!(
        failed["steps"][0]["counts"]["failed_cases"],
        json!(["collab_checks::regression"])
    );
    let shown = parse(
        leaf(&f, "runs")
            .args(["show", failed["run_id"].as_str().unwrap()])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(shown, failed);
}
