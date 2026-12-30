#[cfg(unix)]
use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use super::*;

// The controlled full gate sets build directory overrides. Compare all
// read-only views under the same environment as the saved fixture.
fn read_command(fixture: &Fixture) -> Command {
    let mut command = fixture.command();
    command
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env_remove("CARGO_BUILD_BUILD_DIR");
    command
}

fn resources(fixture: &Fixture) -> Command {
    let mut command = read_command(fixture);
    command
        .args(["batch", "resources", "--batch"])
        .arg(&fixture.batch);
    command
}

fn advice(fixture: &Fixture) -> Value {
    parse(resources(fixture).arg("--advice").output().unwrap(), 0)
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn manifest_digest(fixture: &Fixture) -> String {
    hash(&fs::read(fixture.batch.join("batch.json")).unwrap())
}

fn seal(value: &mut Value) {
    value.as_object_mut().unwrap().remove("record_digest");
    value["record_digest"] = json!(hash(&serde_json::to_vec(value).unwrap()));
}

fn stored(fixture: &Fixture, before: Value, after: Value) -> Value {
    let mut record = json!({
        "schema":"ifg.collab.resource-snapshot/1","batch_id":"focused","revision":1,
        "manifest_digest":manifest_digest(fixture),"repository":"cli",
        "inventory":{"extra":[],"before":before,"after":after},
    });
    seal(&mut record);
    write_record(fixture, &record);
    record
}

fn write_record(fixture: &Fixture, value: &Value) {
    fs::create_dir_all(fixture.batch.join("p1/resources/cli")).unwrap();
    fixture.write_batch("p1/resources/cli/inventory.json", value);
}

fn snapshot(phase: &str, worktrees: Value, capacity: Value, estimate: Option<u64>) -> Value {
    json!({
        "schema":"ifg.collab.resource-snapshot/1","batch_id":"focused","revision":1,
        "repository":"cli","phase":phase,"observed_at":"2026-12-30T07:29:01Z",
        "source":"local_cargo_metadata_and_filesystem","worktrees":worktrees,"extra":[],
        "filesystems":capacity,"reserve_bytes":10,"estimate_bytes":estimate,
        "shared_sccache":{"version":"sccache fixture","configured_directory":null},
    })
}

fn platform() -> String {
    format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH)
}

#[test]
fn snapshots_distinguish_a_missing_phase_revision_and_corruption() {
    let fixture = Fixture::new();
    let manifest = fixture.manifest(&[("B1", "docs", &[])], docs_check());
    let observed = snapshot("before", json!([]), json!({}), None);
    let mut record = stored(&fixture, observed.clone(), Value::Null);
    let before = advice(&fixture);
    let resource = &before["resources"]["repositories"][0];
    assert_eq!(resource["before"]["status"], "observed");
    assert_eq!(resource["before"]["observed_at"], "2026-12-30T07:29:01Z");
    assert_eq!(resource["after"]["status"], "unobserved");

    let mut after = observed;
    after["phase"] = json!("after");
    after["observed_at"] = json!("2026-12-30T07:41:01Z");
    record["inventory"]["after"] = after;
    seal(&mut record);
    write_record(&fixture, &record);
    let summary = resources(&fixture).arg("--summary").output().unwrap();
    assert_success(&summary);
    let text = String::from_utf8(summary.stdout).unwrap();
    for expected in [
        "before observed",
        "after observed",
        "2026-12-30T07:41:01Z",
        "capacity now unknown",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    let legacy = parse(resources(&fixture).output().unwrap(), 0);
    assert_eq!(legacy["repositories"]["cli"], record["inventory"]);

    let mut newer = manifest.clone();
    newer["revision"] = json!(2);
    newer["previous_revision"] = json!(1);
    newer["change_note"] = json!("fixture revision");
    fixture.write_batch("batch.json", &newer);
    let previous = advice(&fixture);
    assert_eq!(
        previous["resources"]["repositories"][0]["before"]["status"],
        "previous_revision"
    );
    assert_eq!(
        previous["resources"]["repositories"][0]["after"]["observed_at"],
        "2026-12-30T07:41:01Z"
    );
    let legacy = parse(resources(&fixture).output().unwrap(), 0);
    assert_eq!(legacy["repositories"]["cli"]["before"], Value::Null);

    let mut edited = manifest.clone();
    edited["title"] = json!("different manifest same revision");
    fixture.write_batch("batch.json", &edited);
    assert_eq!(
        advice(&fixture)["resources"]["repositories"][0]["before"]["status"],
        "manifest_mismatch"
    );
    record["inventory"]["after"]["observed_at"] = json!("tampered");
    write_record(&fixture, &record);
    let invalid = advice(&fixture);
    assert_eq!(
        invalid["resources"]["repositories"][0]["before"]["status"],
        "invalid"
    );
    assert_eq!(
        invalid["resources"]["repositories"][0]["after"]["reasons"][0],
        "RESOURCE_RECORD_DIGEST_MISMATCH"
    );
    assert!(!resources(&fixture).output().unwrap().status.success());
    seal(&mut record);
    write_record(&fixture, &record);
    assert_eq!(
        advice(&fixture)["resources"]["repositories"][0]["after"]["reasons"][0],
        "RESOURCE_SNAPSHOT_INVALID"
    );
}

#[cfg(unix)]
fn location(configured: &Path) -> Value {
    use std::os::unix::fs::MetadataExt;

    let resolved = configured.canonicalize().unwrap();
    let metadata = fs::metadata(&resolved).unwrap();
    json!({
        "configured":configured, "resolved":resolved, "identity":[metadata.dev(),metadata.ino()],
        "filesystem":metadata.dev(), "allocated_bytes":1000, "exists":true, "active":null,"source":"cargo_metadata",
    })
}

#[cfg(unix)]
#[test]
fn aliases_and_nested_builds_only_block_the_affected_groups() {
    let f = Fixture::new();
    let items = ["A", "B", "C"];
    let mut manifest = f.manifest(
        &[("A", "docs", &[]), ("B", "docs", &[]), ("C", "docs", &[])],
        docs_check(),
    );
    let dirs = items.map(|id| {
        let path = f.path.join(format!("tree-{id}"));
        git(
            &f.repo,
            &["worktree", "add", "-b", id, path.to_str().unwrap(), "main"],
        );
        path
    });
    for (pos, id) in items.iter().enumerate() {
        manifest["items"][pos]["group"] = json!(id);
        manifest["items"][pos]["branch"] = json!(id);
    }
    f.write_batch("batch.json", &manifest);
    f.write_batch(
        "local.json",
        &json!({
            "schema":"ifg.collab.local/1","batch_id":"focused",
            "repos":{"cli":{"root":f.repo,"remote":"origin"}},
            "worktrees":{"A":dirs[0],"B":dirs[1],"C":dirs[2]},
        }),
    );
    let targets = dirs.each_ref().map(|path| path.join("target"));
    for path in &targets {
        fs::create_dir(path).unwrap();
    }
    let nested = targets[0].join("nested");
    let link = f.path.join("target-alias");
    fs::create_dir(&nested).unwrap();
    std::os::unix::fs::symlink(&targets[0], &link).unwrap();
    let cache = f.path.join("sccache");
    fs::create_dir(&cache).unwrap();
    let tree = |index: usize, target: Value, build_dir: Value| {
        json!({
            "items":[items[index]], "path":dirs[index], "target":target,"build_dir":build_dir,
            "issues":[], "dirty":false,"merged":false,
        })
    };
    let rows = |paths: [&Path; 3]| {
        paths
            .iter()
            .enumerate()
            .map(|(i, path)| tree(i, location(path), location(path)))
            .collect::<Vec<_>>()
    };
    let device = location(&targets[0])["filesystem"]
        .as_u64()
        .unwrap()
        .to_string();
    let capacity = json!({&device:{"available_bytes":50,"total_bytes":100}});
    let mut sample = snapshot(
        "before",
        json!(rows([&targets[0], &targets[1], &targets[2]])),
        capacity.clone(),
        Some(20),
    );
    sample["shared_sccache"]["configured_directory"] = json!(cache);
    stored(&f, sample.clone(), Value::Null);
    let resources = advice(&f)["resources"].clone();
    assert_eq!(resources["conflicts"], json!([]));
    let before = &resources["repositories"][0]["before"];
    assert_eq!(
        before["budget"]["recommendation"],
        "recorded_space_fits_subset"
    );
    // target and build_dir reference the same device and existing allocations do not
    // subtract from available space a second time.
    assert_eq!(before["budget"]["fitting_isolated_builds"], 2);

    for alias in [&targets[0], &link, &nested] {
        let mut current = sample.clone();
        current["worktrees"][1]["build_dir"] = location(alias);
        stored(&f, current.clone(), Value::Null);
        let result = advice(&f);
        let conflict = &result["resources"]["conflicts"][0];
        assert_eq!(conflict["left"]["groups"], json!(["A"]));
        assert_eq!(conflict["right"]["groups"], json!(["B"]));
        let builds = result["resources"]["builds"].as_array().unwrap();
        assert_eq!(builds[2]["directory_advice"], "no_overlap_observed");
        assert_eq!(
            result["resources"]["repositories"][0]["before"]["budget"]["fitting_isolated_builds"],
            1
        );
    }
    let mut same_alias = sample.clone();
    same_alias["worktrees"][1]["build_dir"] = location(&link);
    stored(&f, same_alias, Value::Null);
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&targets[1], &link).unwrap();
    let moved = advice(&f);
    assert_eq!(
        moved["resources"]["repositories"][0]["before"]["status"],
        "observed_with_changes"
    );
    let too_low = snapshot(
        "before",
        sample["worktrees"].clone(),
        json!({&device:{"available_bytes":20,"total_bytes":100}}),
        Some(20),
    );
    stored(&f, too_low, Value::Null);
    assert_eq!(
        advice(&f)["resources"]["repositories"][0]["before"]["budget"]["recommendation"],
        "recorded_space_insufficient"
    );

    sample["filesystems"] = json!({});
    sample["worktrees"][1]["build_dir"] = Value::Null;
    stored(&f, sample, Value::Null);
    let unknown = advice(&f);
    assert_eq!(unknown["resources"]["directory_coverage"], "incomplete");
    assert_eq!(
        unknown["resources"]["builds"][2]["directory_advice"],
        "no_known_conflict_confirm_other_paths"
    );
    assert_eq!(
        unknown["resources"]["repositories"][0]["before"]["budget"]["fitting_isolated_builds"],
        Value::Null
    );
}

fn accepted(f: &Fixture, check: &str) -> String {
    let ran = f.run("B1", check, &[], 0);
    let run_id = id(&ran, "run_id");
    let submission = parse(f.leaf("submit", "B1", &["--run-id", &run_id]), 0);
    let attempt = id(&submission, "attempt_id");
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
                "fixture",
            ],
        ),
        0,
    );
    run_id
}

#[cfg(unix)]
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(root: &Path, directory: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let entry_type = entry.file_type().unwrap();
            let path = entry.path();
            if entry_type.is_dir() {
                visit(root, &path, files);
            } else if entry_type.is_file() {
                files.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    let mut contents = BTreeMap::new();
    visit(root, root, &mut contents);
    contents
}

#[cfg(unix)]
#[test]
fn advice_and_summary_do_not_run_collectors_or_change_records_or_git() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    f.manifest(&[("B1", "docs", &["README.md"])], docs_check());
    fs::write(f.repo.join("README.md"), "# Current\n").unwrap();
    f.commit();
    let run_id = accepted(&f, "docs");
    let tool_dir = f.path.join("sentinels");
    fs::create_dir(&tool_dir).unwrap();
    for tool in [
        "cargo",
        "cargoy",
        "docker",
        "gh",
        "sccache",
        "curl",
        "git-remote-http",
        "git-remote-https",
    ] {
        let path = tool_dir.join(tool);
        fs::write(
            &path,
            "#!/bin/sh\nprintf tool >> \"$ADVICE_SENTINEL\"\nexit 99\n",
        )
        .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(tool_dir)
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()).collect::<Vec<_>>()),
    )
    .unwrap();
    let before_batch = files(&f.batch);
    let before_git = files(&f.repo);
    for flag in ["--summary", "--advice"] {
        let observed = resources(&f)
            .arg(flag)
            .env("PATH", &path)
            .env("ADVICE_SENTINEL", f.path.join("called"))
            .output()
            .unwrap();
        assert_success(&observed);
        if flag == "--advice" {
            let report = parse(observed, 0);
            // A seconds-only observation can predate a freshly recorded approval
            // within the same second. Assert the precision even if the clock rolls
            // over during this particular run.
            let observed = report["revalidation"]["observed_at"].as_str().unwrap();
            let fractional = observed.trim_end_matches('Z').rsplit_once('.').unwrap().1;
            assert_eq!(fractional.len(), 9);
            let checks = &report["revalidation"]["items"][0]["checks"][0];
            assert_eq!(checks["status"], "reusable", "{report}");
            assert_eq!(checks["original_run"]["id"], run_id);
        }
    }
    assert!(!f.path.join("called").exists());
    assert_eq!(before_batch, files(&f.batch));
    assert_eq!(before_git, files(&f.repo));
    assert!(!resources(&f)
        .args(["--advice", "--summary"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!resources(&f)
        .args([
            "--advice",
            "collect",
            "--repo-id",
            "cli",
            "--phase",
            "before"
        ])
        .env("PATH", &path)
        .env("ADVICE_SENTINEL", f.path.join("called"))
        .output()
        .unwrap()
        .status
        .success());
    assert!(!f.path.join("called").exists());
}

#[test]
fn changed_inputs_point_to_the_owning_suite_policy_contract_and_environment() {
    let f = Fixture::new();
    f.rust_source("#[test] fn good() {}\n");
    f.commit();
    let mut manifest = f.manifest(&[("B1", "focused", &[])], test_check(&["good"], &[]));
    let run_id = accepted(&f, "focused");
    let read = |value: Value| value["revalidation"]["items"][0]["checks"][0].clone();
    let first = read(advice(&f));
    assert_eq!(first["status"], "reusable", "{first}");
    let changed_env = parse(
        resources(&f)
            .arg("--advice")
            .env("RUSTFLAGS", "-D warnings")
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(
        read(changed_env)["changed_inputs"],
        json!(["execution_environment"])
    );

    let rule_path = "crates/ifg/src/batch/checks/impact.rs";
    let contract_path = "fixtures/openapi/openapi-v0.11.0.json";
    let nested_path = "crates/ifg/tests/batch_p21/advice.rs";
    for relative in [rule_path, contract_path, nested_path] {
        let path = f.repo.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "updated\n").unwrap();
    }
    fs::write(f.repo.join("Cargo.lock"), "changed lock\n").unwrap();
    let dirty = read(advice(&f));
    assert_eq!(dirty["status"], "retest");
    for input in [
        "cargo_lock",
        "check_selection_policy",
        "client_contract",
        "test_coverage",
        "worktree",
    ] {
        assert!(
            dirty["changed_inputs"]
                .as_array()
                .unwrap()
                .contains(&json!(input)),
            "{dirty}"
        );
    }
    let suggestions = dirty["path_impact"]["suggestions"].as_array().unwrap();
    let target = suggestions
        .iter()
        .find(|selection| selection["selection"] == "ifg:collab_checks")
        .unwrap();
    assert_eq!(target["rules"]["test_target"], json!([nested_path]));
    assert!(dirty["suggested_targets"]
        .as_array()
        .unwrap()
        .contains(&json!("ifg-client:contract")));
    assert_eq!(dirty["gate"], "affected_baseline_and_client_e2e");

    let original = f.batch.join(format!("p1/runs/{run_id}/result.json"));
    let backup = original.with_file_name("backup.json");
    fs::rename(&original, &backup).unwrap();
    let lost = read(advice(&f));
    assert_eq!(
        lost["next_action"],
        "recover_original_or_rerun_selected_check"
    );
    assert!(
        lost["unknown_conditions"]
            .as_array()
            .unwrap()
            .contains(&json!("CHECK_ORIGINAL_MISSING")),
        "{lost}"
    );
    fs::rename(backup, original).unwrap();

    manifest["checks"][0]["expected"]["required_cases"] = json!(["good", "new_test"]);
    f.write_batch("batch.json", &manifest);
    let changed = read(advice(&f));
    assert!(
        changed["changed_inputs"]
            .as_array()
            .unwrap()
            .contains(&json!("check_policy_or_manifest")),
        "{changed}"
    );
}

fn record_run(f: &Fixture, oid: &str, merge_oid: &str) {
    let run_id = "run-full-fixture";
    let required_steps = [
        "fmt",
        "clippy",
        "man",
        "release",
        "cargo_test",
        "audit",
        "dependency_boundary",
        "full_gate",
    ];
    let steps = required_steps.map(|step| {
        let test = step == "cargo_test";
        json!({
            "id":step,"exit_code":0,"complete":true,"parser":test.then_some("libtest"),
            "output_sha256":test.then(|| "f".repeat(64)),
            "counts":test.then(|| json!({"passed":12,"failed":0,"skipped":0,"filtered":0,"ignored_e2e":0,
                "cases":[],"skipped_cases":[],"ignored_e2e_cases":[]})),
        })
    });
    let tree = git(&f.repo, &["rev-parse", &format!("{oid}^{{tree}}")]);
    let lock = git(&f.repo, &["show", &format!("{oid}:Cargo.lock")]) + "\n";
    let mut result = json!({
        "schema":"ifg.collab.integration-run/1","batch_id":"focused","revision":1,
        "manifest_digest":manifest_digest(f),"repo":"cli","candidate_oid":oid,"tree_oid":tree,
        "run_id":run_id,"kind":"full","selection":"ifg","source":"controlled","outcome":"passed",
        "observed_at":"2026-12-30T07:29:50Z","steps":steps,"build":null,
        "inputs":{"environment_sha256":"1".repeat(64),"lock_sha256":hash(lock.as_bytes()),"platform":platform()},
        "reasons":[],
    });
    seal(&mut result);
    fs::create_dir_all(f.batch.join(format!("p1/integration-runs/{run_id}"))).unwrap();
    f.write_batch(
        &format!("p1/integration-runs/{run_id}/result.json"),
        &result,
    );
    let duration = "2026-12-30T07:41:01Z";
    let mut state = json!({
        "schema":"ifg.collab.integration-record/1","batch_id":"focused","revision":1,
        "manifest_digest":manifest_digest(f),"repositories":{"cli":{
            "candidates":[{"repo":"cli","target_oid":f.base,"oid":oid,"tree_oid":tree,
                "inputs":[{"branch":"topic","oid":oid}], "extra_paths":[],"extra_reason":null,"delivery_ready":true}],
            "pulls":[{"candidate":oid,"number":60,"require_ci":false,"observation":{
                "source":"github","observed_at":duration,"head_oid":oid,"target_oid":merge_oid,
                "merge_oid":merge_oid,"state":"merged","ci":"not_queried",
            }}],
        }},"baselines":[],"runs":[{"id":run_id,"digest":result["record_digest"],"post_sync":false}],
    });
    seal(&mut state);
    let state_dir = f.batch.join("p1/integration").join(manifest_digest(f));
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(state_dir.join("state.json"), state.to_string()).unwrap();
}

#[test]
fn smoke_requires_gate_parent_chain_same_trees_lock_and_sync() {
    let f = Fixture::new();
    let main_worktree = f.path.join("main");
    git(
        &f.repo,
        &["worktree", "add", main_worktree.to_str().unwrap(), "main"],
    );
    f.manifest(&[("B1", "docs", &["README.md"])], docs_check());
    fs::write(f.repo.join("README.md"), "# Current\n").unwrap();
    fs::write(f.repo.join("Cargo.lock"), "version = 3\n").unwrap();
    let metadata = "[workspace.metadata.ifg]\nironforge_image_id = \"fixture-image-before\"\n";
    fs::write(f.repo.join("Cargo.toml"), metadata).unwrap();
    f.commit();
    let oid = git(&f.repo, &["rev-parse", "HEAD"]);
    let run = json!({
        "schema":"ifg.collab.delivery/1", "batch_id":"focused","revision":1,
        "item_id":"B1","attempt_id":"approved","candidate_oid":oid,"declared_status":"done",
        "evidence":[{"id":"docs-1","check_id":"docs","source":"agent_report","outcome":"passed",
            "subject":{"repo":"cli","oid":oid},"observed_at":"2026-01-01T01:00:00Z",
            "details":{"selection":"docs","worktree":"clean","exit_code":0,
                "steps":{"git_diff_check":true,"markdown_content_and_links":true}}}],
    });
    fs::create_dir_all(f.batch.join("deliveries/B1")).unwrap();
    f.write_batch("deliveries/B1/approved.json", &run);
    let digest = format!(
        "sha256:{}",
        hash(&fs::read(f.batch.join("deliveries/B1/approved.json")).unwrap())
    );
    f.write_batch("review.json", &json!({
        "schema":"ifg.collab.review/1","batch_id":"focused","revision":1,
        "selections":[{"item_id":"B1","candidate_oid":oid,"attempt_id":"approved","delivery_digest":digest}],
        "acknowledgements":[{"item_id":"B1","attempt_id":"approved","delivery_digest":digest,"evidence_id":"docs-1",
            "check_id":"docs","decision":"accepted","reviewer":"lead","reviewed_at":"2026-01-01T01:01:00Z",
            "basis":"fixture"}],
    }));
    let tree = git(&f.repo, &["rev-parse", "HEAD^{tree}"]);
    let merge_oid = git(
        &f.repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &f.base,
            "-p",
            &oid,
            "-m",
            "same tree merge",
        ],
    );
    assert_ne!(merge_oid, oid);
    record_run(&f, &oid, &merge_oid);
    let read = || advice(&f)["revalidation"]["integration"]["repositories"][0].clone();
    assert_eq!(read()["status"], "confirm");
    git(&main_worktree, &["merge", "--ff-only", &merge_oid]);
    let matched = read();
    assert_eq!(
        matched["status"], "smoke_only_if_remote_unchanged",
        "{matched}"
    );
    assert_eq!(
        matched["conditions"]["current_remote_merge_and_target"],
        Value::Null
    );

    fs::write(main_worktree.join("README.md"), "# Dirty\n").unwrap();
    assert_eq!(read()["status"], "confirm");
    fs::write(
        main_worktree.join("Cargo.toml"),
        metadata.replace("before", "after"),
    )
    .unwrap();
    git(&main_worktree, &["add", "."]);
    git(&main_worktree, &["commit", "-m", "advance main"]);
    let advanced = read();
    assert_eq!(advanced["status"], "retest", "{advanced}");
    assert_eq!(
        advanced["changed_inputs"],
        json!([
            "cargo_manifest",
            "local_target_oid",
            "local_target_tree",
            "server_image_binding"
        ])
    );
    let new_merge = git(&main_worktree, &["rev-parse", "HEAD"]);
    record_run(&f, &oid, &new_merge);
    let different_merge = read();
    assert_eq!(different_merge["status"], "retest", "{different_merge}");
    assert_eq!(different_merge["conditions"]["same_merge_tree"], false);

    let orphan = git(&f.repo, &["commit-tree", &tree, "-m", "no parent chain"]);
    // The fixture remains private. This moves only its temporary target branch.
    git(&main_worktree, &["reset", "--hard", &orphan]);
    record_run(&f, &oid, &orphan);
    let missing_parent = read();
    assert_eq!(missing_parent["conditions"]["same_merge_tree"], true);
    assert_eq!(missing_parent["conditions"]["merge_ancestry"], false);
    assert_eq!(missing_parent["status"], "confirm", "{missing_parent}");
}

#[test]
fn cross_repository_advice_identifies_the_unconfirmed_server_baseline() {
    let f = Fixture::new();
    let server = Fixture::new();
    let mut manifest = f.manifest(&[("B1", "docs", &[])], docs_check());
    manifest["repos"][0]["role"] = json!("client");
    manifest["repos"][0]["validation_profile"] = json!("ifg");
    manifest["repos"][0]["contract"] = json!({
        "server":"backend","baseline":true,"combined_e2e":true,
    });
    manifest["repos"].as_array_mut().unwrap().push(json!({
        "id":"backend","kind":"git","identity":server.remote,"base_oid":server.base,
        "target_ref":"refs/heads/main","role":"server","validation_profile":"ironforge",
    }));
    manifest["items"].as_array_mut().unwrap().push(json!({
        "id":"A1","group":"A","repo":"backend","title":"Server","branch":"topic",
        "delivery":"local","required":true,"required_checks":["docs"],"paths":[],
    }));
    f.write_batch("batch.json", &manifest);
    let value = advice(&f);
    let repositories = value["revalidation"]["integration"]["repositories"]
        .as_array()
        .unwrap();
    let cli = repositories
        .iter()
        .find(|row| row["repository"] == "cli")
        .unwrap();
    let server = repositories
        .iter()
        .find(|row| row["repository"] == "backend")
        .unwrap();
    assert_eq!(cli["status"], "confirm");
    assert!(cli["unknown_conditions"]
        .as_array()
        .unwrap()
        .contains(&json!("CURRENT_SERVER_BASELINE_UNCONFIRMED")));
    assert!(cli["missing_gates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|gate| gate["stage"] == "baseline"));
    assert!(cli["missing_gates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|gate| gate["stage"] == "client_e2e"));
    assert!(!server["unknown_conditions"]
        .as_array()
        .unwrap()
        .contains(&json!("CURRENT_SERVER_BASELINE_UNCONFIRMED")));
}

fn compact_report(f: &Fixture, command: &[&str]) -> Value {
    parse(
        read_command(f)
            .args(command)
            .args(["--compact", "--offline", "--batch"])
            .arg(&f.batch)
            .output()
            .unwrap(),
        0,
    )
}

#[test]
fn combined_views_share_the_manifest_and_distinguish_a_missing_original() {
    let f = Fixture::new();
    f.manifest(&[("B1", "docs", &["README.md"])], docs_check());
    fs::write(f.repo.join("README.md"), "# Current\n").unwrap();
    f.commit();
    let run = accepted(&f, "docs");
    let original = f.batch.join(format!("p1/runs/{run}/result.json"));
    let bytes = fs::read(&original).unwrap();
    let expected = format!("sha256:{}", manifest_digest(&f));
    for ready in [true, false, true] {
        if ready {
            fs::write(&original, &bytes).unwrap();
        } else {
            fs::remove_file(&original).unwrap();
        }
        let resume = compact_report(&f, &["resume"]);
        let integration = compact_report(&f, &["batch", "integration"]);
        let audit = compact_report(&f, &["batch", "audit"]);
        let advice = advice(&f);
        for view in [&resume, &integration, &audit, &advice] {
            assert_eq!(view["manifest_digest"], expected);
        }
        let verdict = if ready { "ready" } else { "unknown" };
        assert_eq!(resume["verdict"], verdict);
        assert_eq!(audit["verdict"], verdict);
        assert_eq!(audit["required_gaps"] == 0, ready);
        assert_eq!(integration["delivery_counts"], resume["counts"]);
        let item = &advice["revalidation"]["items"][0];
        assert_eq!(item["formal_verdict"], verdict);
        assert_eq!(item["checks"][0]["status"] == "reusable", ready);
    }
}

#[test]
fn combined_resource_views_validate_the_same_saved_phases() {
    let f = Fixture::new();
    f.manifest(&[("B1", "docs", &[])], docs_check());
    let mut phase = snapshot("before", json!([]), json!({}), None);
    phase["conflicts"] = json!([]);
    let mut record = stored(&f, phase, Value::Null);
    let changed_dir = f.path.join("new-build-dir");
    let full = parse(
        resources(&f)
            .arg("--advice")
            .env("CARGO_BUILD_BUILD_DIR", &changed_dir)
            .output()
            .unwrap(),
        0,
    );
    let brief = parse(
        read_command(&f)
            .args(["batch", "integration", "--compact", "--offline", "--batch"])
            .arg(&f.batch)
            .env("CARGO_BUILD_BUILD_DIR", &changed_dir)
            .output()
            .unwrap(),
        0,
    );
    for view in [
        &full["resources"]["repositories"][0]["before"],
        &brief["resources"]["cli"]["before"],
    ] {
        assert_eq!(view["status"], "observed_with_changes");
        assert_eq!(
            view["reasons"],
            json!(["RESOURCE_DIRECTORY_OVERRIDES_CHANGED"])
        );
    }
    assert!(!changed_dir.exists());
    for expected in [
        "observed",
        "manifest_mismatch",
        "capacity",
        "revision",
        "phase",
    ] {
        if expected == "manifest_mismatch" {
            record["manifest_digest"] = json!("0".repeat(64));
        } else if expected == "revision" {
            record["inventory"]["before"]["filesystems"] = json!({});
            record["inventory"]["before"]["revision"] = json!(2);
        } else if expected == "phase" {
            record["inventory"]["before"]["revision"] = json!(1);
            record["inventory"]["before"]["phase"] = json!("after");
        } else if expected == "capacity" {
            record["manifest_digest"] = json!(manifest_digest(&f));
            record["inventory"]["before"]["filesystems"] =
                json!({"1":{"available_bytes":100,"total_bytes":2}});
        }
        seal(&mut record);
        write_record(&f, &record);
        let full = advice(&f);
        let compact = compact_report(&f, &["batch", "integration"]);
        let saved = &full["resources"]["repositories"][0]["before"];
        let brief = &compact["resources"]["cli"]["before"];
        assert_eq!(
            saved["status"],
            if matches!(expected, "capacity" | "revision" | "phase") {
                "invalid"
            } else {
                expected
            }
        );
        assert_eq!(brief["status"], saved["status"]);
        assert_eq!(brief["observed_at"], saved["observed_at"]);
        assert!(!brief.to_string().contains(f.repo.to_str().unwrap()));
    }
}
