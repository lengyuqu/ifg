use super::*;

fn resources(f: &Fixture) -> Command {
    let mut cmd = f.command();
    cmd.args(["batch", "resources", "--batch"])
        .arg(&f.batch)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env_remove("CARGO_BUILD_BUILD_DIR");
    cmd
}

fn with_budget(f: &Fixture, input: &Value) -> Value {
    let path = f.path.join("budget.json");
    fs::write(&path, input.to_string()).unwrap();
    parse(
        resources(f)
            .args(["--advice", "--budget"])
            .arg(path)
            .output()
            .unwrap(),
        0,
    )
}

fn collect(f: &Fixture, id: &str, phase: &str) -> Value {
    parse(
        resources(f)
            .args(["collect", "--repo-id", id, "--phase", phase])
            .output()
            .unwrap(),
        0,
    )
}

fn target_config(path: &Path, target: &Path) {
    fs::create_dir_all(path.join(".cargo")).unwrap();
    fs::write(
        path.join(".cargo/config.toml"),
        format!("[build]\ntarget-dir = {target:?}\n"),
    )
    .unwrap();
}

#[cfg(unix)]
fn budget_fixture() -> (Fixture, Fixture, PathBuf, Vec<PathBuf>) {
    let f = Fixture::new();
    let second = Fixture::new();
    for fixture in [&f, &second] {
        fixture.rust_source("#[test] fn good() {}");
        fixture.commit();
    }
    let mut manifest = f.manifest(
        &[
            ("A1", "focused", &[]),
            ("A2", "focused", &[]),
            ("B1", "focused", &[]),
            ("C1", "focused", &[]),
        ],
        test_check(&["good"], &[]),
    );
    let other = f.path.join("third");
    git(
        &f.repo,
        &["worktree", "add", "-b", "third", other.to_str().unwrap()],
    );
    let peer = second.manifest(&[("B1", "focused", &[])], test_check(&["good"], &[]));
    let mut peer = peer["repos"][0].clone();
    peer["id"] = json!("server");
    manifest["repos"].as_array_mut().unwrap().push(peer);
    for (item, group) in manifest["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(["A", "A", "B", "C"])
    {
        item["group"] = json!(group);
    }
    manifest["items"][2]["repo"] = json!("server");
    manifest["items"][2]["dependencies"] =
        json!([{"item":"A1","at":"combine","requires":"handoff"}]);
    manifest["items"][3]["branch"] = json!("third");
    f.write_batch("batch.json", &manifest);
    f.write_batch(
        "local.json",
        &json!({
            "schema":"ifg.collab.local/1","batch_id":"focused",
            "repos":{"cli":{"root":f.repo,"remote":"origin"},"server":{"root":second.repo,"remote":"origin"}},
            "worktrees":{"A1":f.repo,"A2":f.repo,"B1":second.repo,"C1":other}
        }),
    );

    let targets: Vec<_> = ["target-a", "target-b", "target-c"]
        .into_iter()
        .map(|name| f.path.join(name))
        .collect();
    for (checkout, target) in [&f.repo, &second.repo, &other].into_iter().zip(&targets) {
        fs::create_dir(target).unwrap();
        target_config(checkout, target);
    }
    (f, second, other, targets)
}

#[cfg(unix)]
#[test]
fn shared_filesystem_budget_counts_groups_once_and_respects_priority() {
    use std::os::unix::fs::MetadataExt;
    const GIB: u64 = 1024 * 1024 * 1024;
    let (f, _second, _other, _targets) = budget_fixture();
    collect(&f, "cli", "before");
    let path = f.path.join("budget.json");
    let device = fs::metadata(&f.path).unwrap().dev().to_string();
    let input = json!({
        "schema":"ifg.collab.resource-budget-input/1",
        "order":["B","C","A"],
        "filesystems":{device.clone():{
            "reserve_bytes":8*GIB,"unspent_commitment_bytes":4*GIB,"available_bytes":30*GIB,
            "observed_at":"2020-01-01T01:02:03.123456789Z",
        }},
        "estimates":{"A":10*GIB,"B":8*GIB,"C":7*GIB},
    });
    let partial = with_budget(&f, &input);
    assert_eq!(
        partial["resources"]["build_budget"]["selected_groups"],
        json!(["A", "C"])
    );
    assert!(
        partial["resources"]["build_budget"]["groups"]["B"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("BUILD_PATHS_NOT_COLLECTED"))
    );
    let live = with_budget(
        &f,
        &json!({
            "schema":"ifg.collab.resource-budget-input/1",
            "filesystems":{device.clone():{"reserve_bytes":17,"unspent_commitment_bytes":19}},
            "estimates":{"A":1,"C":1},
        }),
    );
    let observed = &live["resources"]["build_budget"]["filesystems"][&device];
    assert_eq!(observed["source"], "local_statvfs");
    assert_eq!(
        observed["budget_bytes"],
        observed["available_bytes"]
            .as_u64()
            .unwrap()
            .saturating_sub(36)
    );
    let legacy = parse(resources(&f).arg("--advice").output().unwrap(), 0);
    assert!(legacy["resources"].get("build_budget").is_none());
    assert!(legacy["resources"]["capacity_now"].is_null());
    assert!(path.is_file());
}

#[cfg(unix)]
#[test]
fn budget_uses_one_device_across_repositories_and_rejects_nested_paths_by_default() {
    use std::os::unix::fs::MetadataExt;
    const GIB: u64 = 1024 * 1024 * 1024;
    let (f, second, other, targets) = budget_fixture();
    collect(&f, "cli", "before");
    collect(&f, "server", "before");
    let device = fs::metadata(&f.path).unwrap().dev().to_string();
    let mut input = json!({
        "schema":"ifg.collab.resource-budget-input/1",
        "required_first":["A"],"order":["A","B","C"],
        "filesystems":{device.clone():{
            "reserve_bytes":8*GIB,"unspent_commitment_bytes":4*GIB,"available_bytes":30*GIB,
            "observed_at":"2020-01-01T01:02:03.123456789Z",
        }},
        "estimates":{"A":10*GIB,"B":8*GIB,"C":7*GIB},
    });
    let report = with_budget(&f, &input);
    let budget = &report["resources"]["build_budget"];
    assert_eq!(budget["selected_groups"], json!(["A", "B"]), "{budget}");
    assert_eq!(budget["groups"]["A"]["items"], json!(["A1", "A2"]));
    assert_eq!(budget["filesystems"].as_object().unwrap().len(), 1);
    assert_eq!(budget["filesystems"][&device]["remaining_bytes"], 0);
    assert_eq!(
        budget["filesystems"][&device]["eligible_groups_shortfall_bytes"],
        7 * GIB
    );
    assert_eq!(
        budget["filesystems"][&device]["observed_at"],
        input["filesystems"][&device]["observed_at"]
    );
    assert_eq!(report["revalidation"]["platform"]["status"], "unavailable");
    let summary = resources(&f)
        .args(["--summary", "--budget"])
        .arg(f.path.join("budget.json"))
        .output()
        .unwrap();
    assert_success(&summary);
    let text = String::from_utf8_lossy(&summary.stdout);
    for expected in [
        "subset_fits",
        "[A, B]",
        "remaining 0",
        "Platform evidence unavailable",
        "A1/focused, A2/focused",
    ] {
        assert!(text.contains(expected), "{text}");
    }

    target_config(&second.repo, &targets[0].join("nested"));
    let stale = with_budget(&f, &input);
    assert_eq!(
        stale["resources"]["build_budget"]["groups"]["B"]["status"],
        "measure_or_confirm_inputs"
    );
    collect(&f, "server", "after");
    let nested = with_budget(&f, &input);
    assert_eq!(
        nested["resources"]["build_budget"]["selected_groups"],
        json!(["C"])
    );
    for group in ["A", "B"] {
        assert_eq!(
            nested["resources"]["build_budget"]["groups"][group]["status"],
            "isolate_writable_directories"
        );
    }
    input["directory_owners"] = json!({targets[0].to_str().unwrap():"A"});
    let owned = with_budget(&f, &input);
    assert_eq!(
        owned["resources"]["build_budget"]["selected_groups"],
        json!(["A", "C"])
    );
    assert_eq!(
        owned["resources"]["build_budget"]["filesystems"][&device]["remaining_bytes"],
        GIB
    );
    let path = f.path.join("budget.json");
    fs::write(
        path,
        r#"{"schema":"ifg.collab.resource-budget-input/1","order":[],"order":["A"]}"#,
    )
    .unwrap();
    let invalid = resources(&f)
        .args(["--advice", "--budget"])
        .arg(f.path.join("budget.json"))
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert!(other.is_dir());
}

#[cfg(unix)]
#[test]
fn peak_history_requires_three_independent_intervals_and_preserves_snapshot_endpoints() {
    use std::os::unix::fs::MetadataExt;
    let f = Fixture::new();
    f.rust_source("#[test] fn good() {}");
    f.commit();
    f.manifest(&[("B1", "focused", &[])], test_check(&["good"], &[]));
    let device = fs::metadata(&f.path).unwrap().dev();
    let before = collect(&f, "cli", "before");
    let class = json!({"purpose":"branch","check_type":"cargo","build_config":"debug-j3","toolchain":"fixture","cache_state":"warm"});
    let input = json!({
        "schema":"ifg.collab.resource-budget-input/1",
        "filesystems":{device.to_string():{"available_bytes":100,"observed_at":"2020-01-01T00:00:00Z"}},
        "sample_classes":{"B":class},
    });
    let make_sample = |id: &str, minute: u8, amount: u64| {
        let timestamp = |second| format!("2020-01-01T01:{minute:02}:{second:02}.123456789Z");
        json!({
            "schema":"ifg.collab.resource-peak-input/1","sample_id":id,"filesystem":device,"class":class,
            "started_at":timestamp(1),"finished_at":timestamp(3),
            "readings":[{"observed_at":timestamp(0),"available_bytes":100},
              {"observed_at":timestamp(2),"available_bytes":100-amount},
              {"observed_at":timestamp(4),"available_bytes":98}],
        })
    };
    let import = |sample: &Value| {
        let file = f.path.join("peak.json");
        fs::write(&file, sample.to_string()).unwrap();
        resources(&f)
            .args([
                "collect",
                "--repo-id",
                "cli",
                "--phase",
                "after",
                "--peak-sample",
            ])
            .arg(file)
            .output()
            .unwrap()
    };
    let first = parse(import(&make_sample("run-1", 0, 10)), 0);
    assert_eq!(first["incremental_bytes"], 10);
    assert_eq!(first["started_at"], "2020-01-01T01:00:01.123456789Z");
    assert!(!import(&make_sample("duplicate-time", 0, 20))
        .status
        .success());
    parse(import(&make_sample("run-2", 1, 20)), 0);
    let partial = with_budget(&f, &input);
    let group = &partial["resources"]["build_budget"]["groups"]["B"];
    assert_eq!(group["status"], "measure_or_confirm_inputs");
    assert_eq!(group["estimates"][0]["sample_count"], 2);
    assert!(group["estimates"][0]["incremental_bytes"].is_null());
    let mut endpoints_only = make_sample("not-a-peak", 2, 40);
    endpoints_only["readings"].as_array_mut().unwrap().remove(1);
    assert!(!import(&endpoints_only).status.success());
    parse(import(&make_sample("run-3", 2, 15)), 0);
    let comparable = with_budget(&f, &input);
    let group = &comparable["resources"]["build_budget"]["groups"]["B"];
    assert_eq!(group["status"], "selected", "{comparable}");
    assert_eq!(group["estimates"][0]["sample_count"], 3);
    assert_eq!(group["estimates"][0]["incremental_bytes"], 20);
    let mut cold = input;
    cold["sample_classes"]["B"]["cache_state"] = json!("cold");
    assert_eq!(
        with_budget(&f, &cold)["resources"]["build_budget"]["groups"]["B"]["estimates"][0]
            ["sample_count"],
        0
    );
    let legacy = parse(resources(&f).output().unwrap(), 0);
    assert_eq!(legacy["repositories"]["cli"]["before"], before);
    assert!(legacy["repositories"]["cli"]["after"].is_null());
}

#[test]
fn revalidation_reports_a_shared_path_under_the_combined_gate() {
    let f = Fixture::new();
    let path = "crates/ifg/tests/batch_p22/budget.rs";
    let mut manifest = f.manifest(&[("A1", "docs", &[]), ("B1", "docs", &[])], docs_check());
    let second = f.path.join("worktree-b");
    git(
        &f.repo,
        &["worktree", "add", "-b", "topic-b", second.to_str().unwrap()],
    );
    manifest["items"][0]["group"] = json!("A");
    manifest["items"][1]["branch"] = json!("topic-b");
    f.write_batch("batch.json", &manifest);
    f.write_batch(
        "local.json",
        &json!({
            "schema":"ifg.collab.local/1","batch_id":"focused",
            "repos":{"cli":{"root":f.repo,"remote":"origin"}},
            "worktrees":{"A1":f.repo,"B1":second}
        }),
    );
    for checkout in [&f.repo, &second] {
        let file = checkout.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            file,
            "independent edit
",
        )
        .unwrap();
    }
    let result = parse(resources(&f).arg("--advice").output().unwrap(), 0);
    let plan = &result["revalidation"]["plan"];
    assert_eq!(
        plan["shared_inputs"],
        json!([{
            "scope":"combined_candidate","repository":"cli","path":path,"groups":["A","B"],
            "items":["A1","B1"],"reason":"MULTIPLE_GROUPS_TOUCH_SAME_PATH",
            "next_action":"verify_shared_behavior_on_combined_candidate","gate":"final_candidate_validation"
        }])
    );
    let branch = plan["branch"].as_array().unwrap();
    assert_eq!(branch.len(), 2);
    for row in branch {
        assert_eq!(row["scope"], "branch_evidence_revalidation");
        assert!(row["checks"][0]["suggested_targets"]
            .as_array()
            .unwrap()
            .contains(&json!("ifg:collab_checks")));
    }
}
