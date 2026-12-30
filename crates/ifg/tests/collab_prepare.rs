use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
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
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn output_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{error}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    })
}

fn status(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    srv: PathBuf,
    cli: PathBuf,
    spec: PathBuf,
    batch: PathBuf,
    trees: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for id in ["srv", "cli"] {
            git(&root, &["init", "-b", "main", id]);
            let path = root.join(id);
            fs::write(path.join("README.md"), format!("{id}\n")).unwrap();
            git(&path, &["add", "README.md"]);
            git(&path, &["commit", "-m", "initial"]);
            git(
                &path,
                &[
                    "remote",
                    "add",
                    "origin",
                    &format!("https://github.com/fixture/{id}.git"),
                ],
            );
        }
        Self {
            _dir: dir,
            srv: root.join("srv"),
            cli: root.join("cli"),
            spec: root.join("round.json"),
            batch: root.join("batch"),
            trees: root.join("trees"),
            root,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut command = assert_cmd::Command::cargo_bin("ifg").unwrap();
        command
            .current_dir(&self.root)
            .env_remove("IRONFORGE_PAT")
            .env_remove("IRONFORGE_URL")
            .env("IRONFORGE_CONFIG_DIR", self.root.join("empty-config"))
            .arg("--no-input")
            .args(args)
            .output()
            .unwrap()
    }

    fn init(&self, preset: &str, extra: &[&str]) -> Output {
        let cli = format!("cli={}", self.cli.display());
        let srv = format!("srv={}", self.srv.display());
        let mut args = vec![
            "collab",
            "batch",
            "init",
            "--preset",
            preset,
            "--id",
            "round-18",
            "--out",
            self.spec.to_str().unwrap(),
            "--record-root",
            self.root.to_str().unwrap(),
            "--worktree-root",
            self.trees.to_str().unwrap(),
            "--repo-root",
            &cli,
        ];
        if preset == "dual-repo" {
            args.extend(["--repo-root", &srv]);
        }
        args.extend(extra);
        self.run(&args)
    }

    fn prepare(&self, extra: &[&str]) -> Output {
        let mut args = vec![
            "collab",
            "batch",
            "prepare",
            "--spec",
            self.spec.to_str().unwrap(),
            "--batch",
            self.batch.to_str().unwrap(),
        ];
        args.extend(extra);
        self.run(&args)
    }

    fn preview(&self) -> Value {
        let result = self.prepare(&[]);
        status(&result, 0);
        output_json(&result)
    }

    fn apply(&self, preview: &Value) -> Output {
        self.prepare(&["--apply", preview["plan_digest"].as_str().unwrap()])
    }

    fn update_spec(&self, update: impl FnOnce(&mut Value)) {
        let mut spec = read(&self.spec);
        update(&mut spec);
        fs::write(&self.spec, serde_json::to_vec(&spec).unwrap()).unwrap();
    }

    fn worktree(&self, name: &str) -> PathBuf {
        self.trees.join("round-18").join(name)
    }
}

#[test]
fn dual_repo_preview_is_read_only_and_apply_exposes_p0_bindings() {
    let fixture = Fixture::new();
    let init = fixture.init("dual-repo", &["--owner", "B=cli-owner"]);
    status(&init, 0);
    assert_eq!(output_json(&init)["items"], 5);
    let before = [
        git(&fixture.srv, &["show-ref"]),
        git(&fixture.cli, &["show-ref"]),
        git(&fixture.cli, &["worktree", "list", "--porcelain"]),
    ];
    let preview = fixture.preview();
    assert_eq!(preview["verdict"], "ready");
    assert_eq!(preview["writes_performed"], false);
    assert_eq!(preview["items"], 5);
    assert_eq!(preview["worktrees"].as_array().unwrap().len(), 3);
    assert_eq!(
        preview["briefs"],
        json!(["p1/briefs/A.md", "p1/briefs/B.md", "p1/briefs/C.md"])
    );
    assert!(!fixture.batch.exists());
    assert!(!fixture.trees.exists());
    assert_eq!(before[0], git(&fixture.srv, &["show-ref"]));
    assert_eq!(before[1], git(&fixture.cli, &["show-ref"]));
    assert_eq!(
        before[2],
        git(&fixture.cli, &["worktree", "list", "--porcelain"])
    );

    let applied = fixture.apply(&preview);
    status(&applied, 0);
    let applied = output_json(&applied);
    assert_eq!(applied["verdict"], "applied");
    assert_eq!(applied["writes_performed"], true);
    for row in applied["worktrees"].as_array().unwrap() {
        assert_eq!(row["observation"]["state"], "verified");
        assert_eq!(row["observation"]["locked"], false);
        assert_eq!(row["observation"]["head"], row["resource"]["start"]);
    }
    let order = read(&fixture.batch.join("p1/order.json"));
    assert_eq!(order["repos"], json!({"srv":["A1"], "cli":["B1","C1"]}));
    let local = read(&fixture.batch.join("local.json"));
    assert_eq!(local["worktrees"]["B1"], local["worktrees"]["B2"]);
    assert_eq!(local["worktrees"]["C1"], local["worktrees"]["C2"]);
    let manifest = read(&fixture.batch.join("batch.json"));
    assert_eq!(
        manifest["items"][2]["dependencies"],
        json!([{"item":"A1", "at":"combine", "requires":"handoff"}])
    );
    let brief = fs::read_to_string(fixture.batch.join("p1/briefs/B.md")).unwrap();
    assert!(brief.contains("cli-owner"));
    assert!(brief.contains("ifg --version"));
    assert!(brief.contains("ifg collab batch check --help"));
    assert_eq!(preview["cli_version"], env!("CARGO_PKG_VERSION"));
    assert!(preview["cli_executable"].is_string());
    assert!(brief.contains("requires A1 handoff"));
    let p0 = fixture.run(&[
        "collab",
        "resume",
        "--batch",
        fixture.batch.to_str().unwrap(),
        "--offline",
    ]);
    status(&p0, 0);
    let p0 = output_json(&p0);
    assert!(!p0.to_string().contains("REPO_UNAVAILABLE"));
    assert!(!p0.to_string().contains("WORKTREE_UNBOUND"));

    let replay = fixture.apply(&preview);
    status(&replay, 0);
    assert_eq!(output_json(&replay)["writes_performed"], false);
}

#[test]
fn single_repo_init_accepts_code_tasks_and_imports_p0_without_overwriting() {
    let fixture = Fixture::new();
    let incomplete = fixture.run(&["collab", "batch", "init", "--preset", "single-repo"]);
    status(&incomplete, 2);
    assert!(!fixture.spec.exists());
    let wrong = fixture.init("single-repo", &["--item-path", "B1=src/lib.rs"]);
    status(&wrong, 2);
    assert!(!fixture.spec.exists());
    let init = fixture.init(
        "single-repo",
        &[
            "--item-title",
            "B1=Add discovery checks",
            "--item-path",
            "B1=src/lib.rs",
            "--item-path",
            "B1=tests/discovery.rs",
            "--item-test",
            "B1=ifg:collab_discovery",
        ],
    );
    status(&init, 0);
    assert_eq!(output_json(&init)["items"], 3);
    let source = read(&fixture.spec);
    let item = &source["manifest"]["items"][1];
    assert_eq!(item["paths"], json!(["src/lib.rs", "tests/discovery.rs"]));
    assert_eq!(
        item["required_checks"],
        json!(["test-ifg-collab_discovery"])
    );
    assert_eq!(
        source["manifest"]["checks"][1]["expected"]["selection"],
        "ifg:collab_discovery"
    );
    let original = fs::read(&fixture.spec).unwrap();
    status(&fixture.init("single-repo", &[]), 2);
    assert_eq!(fs::read(&fixture.spec).unwrap(), original);
    let manifest = fixture.root.join("import.json");
    fs::write(&manifest, source["manifest"].to_string()).unwrap();
    let imported = fixture.root.join("new-spec.json");
    let result = fixture.run(&[
        "collab",
        "batch",
        "init",
        "--import",
        manifest.to_str().unwrap(),
        "--out",
        imported.to_str().unwrap(),
        "--repo-root",
        &format!("cli={}", fixture.cli.display()),
        "--record-root",
        fixture.root.to_str().unwrap(),
        "--worktree-root",
        fixture.trees.to_str().unwrap(),
    ]);
    status(&result, 0);
    assert_eq!(read(&imported)["manifest"], source["manifest"]);
}

#[test]
fn stale_digest_and_manifest_revision_cannot_overwrite_prepared_resources() {
    let fixture = Fixture::new();
    status(&fixture.init("dual-repo", &[]), 0);
    let preview = fixture.preview();
    git(
        &fixture.cli,
        &["commit", "--allow-empty", "-m", "target advanced"],
    );
    let stale = fixture.apply(&preview);
    status(&stale, 1);
    assert!(String::from_utf8_lossy(&stale.stderr).contains("PLAN_CHANGED"));
    assert!(!fixture.batch.exists());
    let preview = fixture.preview();
    status(&fixture.apply(&preview), 0);

    let b = fixture.worktree("B-cli");
    git(&b, &["commit", "--allow-empty", "-m", "feature advanced"]);
    let head = git(&b, &["rev-parse", "HEAD"]);
    fs::write(b.join("untracked"), "keep me").unwrap();
    fs::write(b.join("README.md"), "staged\n").unwrap();
    git(&b, &["add", "README.md"]);
    let staged = git(&b, &["diff", "--cached"]);
    fixture.update_spec(|spec| spec["manifest"]["title"] = json!("Changed title"));
    let conflict = fixture.prepare(&[]);
    status(&conflict, 1);
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("without a new revision"));
    fixture.update_spec(|spec| {
        spec["manifest"]["revision"] = json!(2);
        spec["manifest"]["previous_revision"] = json!(1);
        spec["manifest"]["change_note"] = json!("Update the title");
    });
    let revised = fixture.preview();
    assert_ne!(revised["plan_digest"], preview["plan_digest"]);
    let reapplied = fixture.apply(&revised);
    status(&reapplied, 0);
    let archived = fs::read_dir(fixture.batch.join("p1/plans"))
        .unwrap()
        .count();
    assert_eq!(archived, 2);
    let worktree = &output_json(&reapplied)["worktrees"][1]["observation"];
    assert_eq!(worktree["dirty"], true);
    assert_eq!(worktree["advanced"], true);
    assert_eq!(git(&b, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&b, &["diff", "--cached"]), staged);
    assert_eq!(fs::read_to_string(b.join("untracked")).unwrap(), "keep me");
    assert_eq!(read(&fixture.batch.join("batch.json"))["revision"], 2);
}

#[test]
fn repository_alias_branch_and_worktree_path_conflicts_do_not_write() {
    let fixture = Fixture::new();
    status(&fixture.init("dual-repo", &[]), 0);
    let original = fs::read(&fixture.spec).unwrap();
    fixture.update_spec(|spec| {
        spec["repos"]["srv"]["root"] = spec["repos"]["cli"]["root"].clone();
        spec["manifest"]["repos"][0]["identity"] = spec["manifest"]["repos"][1]["identity"].clone();
        spec["manifest"]["repos"][0]["base_oid"] = spec["manifest"]["repos"][1]["base_oid"].clone();
    });
    let invalid = fixture.prepare(&[]);
    status(&invalid, 2);
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("repository aliases"));
    fs::write(&fixture.spec, &original).unwrap();
    fixture.update_spec(|spec| {
        let branch = spec["manifest"]["items"][1]["branch"].clone();
        spec["manifest"]["items"][3]["branch"] = branch.clone();
        spec["manifest"]["items"][4]["branch"] = branch;
    });
    let invalid = fixture.prepare(&[]);
    status(&invalid, 2);
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("B1, B2 and C1"));
    fs::write(&fixture.spec, &original).unwrap();
    fixture.update_spec(|spec| spec["worktree_dirs"] = json!({"A1":"../outside"}));
    let invalid = fixture.prepare(&[]);
    status(&invalid, 2);
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("unsafe worktree directory"));
    fs::write(&fixture.spec, &original).unwrap();
    fixture.update_spec(|spec| spec["worktree_dirs"] = json!({"A1":"Example", "B1":"example"}));
    let invalid = fixture.prepare(&[]);
    status(&invalid, 2);
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("worktree collision"));
    assert!(!fixture.batch.exists());
    assert!(!fixture.trees.exists());
}

#[test]
fn dependency_cycles_and_unowned_shared_paths_are_rejected() {
    let fixture = Fixture::new();
    status(&fixture.init("dual-repo", &[]), 0);
    let original = fs::read(&fixture.spec).unwrap();
    fixture.update_spec(|spec| {
        spec["manifest"]["items"][0]["dependencies"] =
            json!([{"item":"B2", "at":"combine", "requires":"combine"}]);
        spec["manifest"]["items"][2]["dependencies"] =
            json!([{"item":"A1", "at":"combine", "requires":"combine"}]);
    });
    let invalid = fixture.prepare(&[]);
    status(&invalid, 2);
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("dependency cycle"));
    fs::write(&fixture.spec, original).unwrap();
    fixture.update_spec(|spec| {
        spec["manifest"]["items"][3]["paths"] = json!(["docs/group-b1.md"]);
    });
    let invalid = fixture.prepare(&[]);
    status(&invalid, 2);
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("SHARED_PATH_OWNER_REQUIRED"));
    fixture
        .update_spec(|spec| spec["shared_paths"] = json!({"cli:docs/group-b1.md":"coordinator"}));
    let preview = fixture.preview();
    status(&fixture.apply(&preview), 0);
    assert!(fs::read_to_string(fixture.batch.join("p1/briefs/B.md"))
        .unwrap()
        .contains("owner coordinator"));
}

#[test]
fn busy_batch_and_unknown_existing_branch_preserve_user_content() {
    let fixture = Fixture::new();
    status(&fixture.init("dual-repo", &[]), 0);
    let preview = fixture.preview();
    fs::create_dir(&fixture.batch).unwrap();
    let lock = File::create(fixture.batch.join(".ifg-p1.lock")).unwrap();
    lock.try_lock().unwrap();
    let busy = fixture.apply(&preview);
    status(&busy, 1);
    assert!(String::from_utf8_lossy(&busy.stderr).contains("RESOURCE_BUSY"));
    assert!(!fixture.batch.join("p1").exists());
    drop(lock);

    let external = fixture.root.join("external");
    git(
        &fixture.srv,
        &[
            "worktree",
            "add",
            "-b",
            "collab/round-18/a",
            external.to_str().unwrap(),
        ],
    );
    fs::write(external.join("README.md"), "index content").unwrap();
    git(&external, &["add", "README.md"]);
    fs::write(external.join("untracked"), "untouched").unwrap();
    let before = git(&external, &["status", "--porcelain"]);
    let blocked = fixture.preview();
    assert_eq!(blocked["verdict"], "blocked");
    assert!(blocked["worktrees"][0]["observation"]["reason"]
        .as_str()
        .unwrap()
        .contains("UNKNOWN_BRANCH_OWNER"));
    status(&fixture.apply(&blocked), 1);
    assert_eq!(git(&external, &["status", "--porcelain"]), before);
    assert_eq!(
        fs::read_to_string(external.join("untracked")).unwrap(),
        "untouched"
    );
    assert!(!fixture.batch.join("p1").exists());
}

#[test]
fn resumable_branch_and_checkout_receipts_recover_before_publication() {
    let fixture = Fixture::new();
    status(&fixture.init("dual-repo", &[]), 0);
    let preview = fixture.preview();
    git(
        &fixture.srv,
        &["config", "filter.fixture.process", "unavailable-filter"],
    );
    let partial = fixture.apply(&preview);
    status(&partial, 2);
    let partial = output_json(&partial);
    assert_eq!(partial["writes_performed"], true);
    assert_eq!(
        partial["worktrees"][0]["observation"]["state"],
        "branch_created"
    );
    assert!(!fixture.batch.join("batch.json").exists());
    let receipts = fixture.batch.join("p1/actions");
    let saved = fs::read_dir(&receipts)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let token = read(&saved)["token"].as_str().unwrap().to_owned();
    git(
        &fixture.srv,
        &["config", "--unset", "filter.fixture.process"],
    );
    let a = fixture.worktree("A-srv");
    git(
        &fixture.srv,
        &[
            "worktree",
            "add",
            "--lock",
            "--reason",
            &token,
            a.to_str().unwrap(),
            "collab/round-18/a",
        ],
    );
    fs::write(a.join("first-agent-note"), "preserve").unwrap();
    assert_eq!(
        fixture.preview()["worktrees"][0]["observation"]["state"],
        "worktree_created"
    );
    status(&fixture.apply(&preview), 0);
    assert_eq!(read(&saved)["state"], "verified");
    assert_eq!(
        fs::read_to_string(a.join("first-agent-note")).unwrap(),
        "preserve"
    );
    assert_eq!(fs::read_dir(&receipts).unwrap().count(), 3);
    fs::remove_file(fixture.batch.join("batch.json")).unwrap();
    fs::remove_file(fixture.batch.join("local.json")).unwrap();
    status(&fixture.apply(&preview), 0);
    assert!(fixture.batch.join("local.json").exists());
    assert!(fixture.batch.join("batch.json").exists());
    assert_eq!(fs::read_dir(&receipts).unwrap().count(), 3);
}

#[cfg(unix)]
#[test]
fn rejects_symlink_paths_and_bypasses_configured_checkout_hooks() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let fixture = Fixture::new();
    status(&fixture.init("dual-repo", &[]), 0);
    let outside = fixture.root.join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, &fixture.trees).unwrap();
    let refusal = fixture.prepare(&[]);
    status(&refusal, 2);
    assert!(String::from_utf8_lossy(&refusal.stderr).contains("unsafe link"));
    fs::remove_file(&fixture.trees).unwrap();
    let hooks = fixture.root.join("hooks");
    fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("post-checkout");
    fs::write(&hook, "#!/bin/sh\nprintf called > hook-marker\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    git(
        &fixture.srv,
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    let preview = fixture.preview();
    fs::create_dir(&fixture.batch).unwrap();
    let target = outside.join("lock-target");
    fs::write(&target, "preserve").unwrap();
    symlink(&target, fixture.batch.join(".ifg-p1.lock")).unwrap();
    let result = fixture.apply(&preview);
    status(&result, 1);
    assert_eq!(fs::read_to_string(&target).unwrap(), "preserve");
    assert!(!fixture.batch.join("p1").exists());
    fs::remove_file(fixture.batch.join(".ifg-p1.lock")).unwrap();
    status(&fixture.apply(&preview), 0);
    assert!(!fixture.worktree("A-srv").join("hook-marker").exists());
    assert_eq!(fs::read_dir(outside).unwrap().count(), 1);
}

#[test]
fn prepare_accepts_server_targets_but_rejects_unrunnable_preset_selections() {
    let fixture = Fixture::new();
    status(
        &fixture.init("dual-repo", &["--item-test", "A1=ifg:missing_test"]),
        2,
    );
    assert!(!fixture.spec.exists());
    let generated = fixture.init(
        "dual-repo",
        &[
            "--item-path",
            "A1=crates/rg-http/src/api/collab_groups.rs",
            "--item-test",
            "A1=rg-http:collab_groups_tests",
            "--item-test",
            "A1=rg-mcp:collab_mcp",
        ],
    );
    status(&generated, 0);
    let spec = read(&fixture.spec);
    assert_eq!(
        spec["manifest"]["items"][0]["required_checks"],
        json!(["test-rg-http-collab_groups_tests", "test-rg-mcp-collab_mcp"])
    );
}

#[test]
fn dual_repo_batches_flow_from_preparation_through_review_and_ordered_preflight() {
    let f = Fixture::new();
    status(&f.init("dual-repo", &[]), 0);
    status(&f.apply(&f.preview()), 0);
    let dir = f.batch.to_str().unwrap();
    let local = read(&f.batch.join("local.json"));
    let manifest = read(&f.batch.join("batch.json"));
    let batch = |verb: &str, extra: &[&str]| {
        let mut args = vec!["collab", "batch", verb, "--batch", dir];
        args.extend_from_slice(extra);
        let out = f.run(&args);
        status(&out, 0);
        output_json(&out)
    };

    // Use the actual paths and check IDs generated by init. Each group
    // commits once and each delivery independently references its run.
    for items in [&["B1", "B2"][..], &["C1", "C2"], &["A1"]] {
        let root = local["worktrees"][items[0]].as_str().unwrap();
        let tree = Path::new(root);
        fs::create_dir_all(tree.join("docs")).unwrap();
        for item in items {
            assert_eq!(local["worktrees"][*item], root);
            let row = manifest["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == *item)
                .unwrap();
            fs::write(
                tree.join(row["paths"][0].as_str().unwrap()),
                format!("# {item}\n"),
            )
            .unwrap();
        }
        git(tree, &["add", "docs"]);
        git(tree, &["commit", "-m", "Document this group"]);
        let preview = batch("check", &["--item", items[0]]);
        let check = &preview["impact"]["declared_checks"][0];
        assert_eq!(check["runnable"], true);
        let run = batch(
            "check",
            &[
                "--item",
                items[0],
                "--run",
                check["check_id"].as_str().unwrap(),
                "--trust-worktree",
                root,
            ],
        );
        for item in items {
            let submit = batch(
                "submit",
                &["--item", item, "--run-id", run["run_id"].as_str().unwrap()],
            );
            let attempt = submit["attempt_id"].as_str().unwrap();
            let review = batch("review", &["--item", item, "--attempt", attempt]);
            batch(
                "review",
                &[
                    "--item",
                    item,
                    "--attempt",
                    attempt,
                    "--accept",
                    review["review_digest"].as_str().unwrap(),
                    "--reviewer",
                    "Coordinator",
                    "--reason",
                    "Checked the scoped docs run",
                ],
            );
        }
        if items[0] == "B1" {
            for (stage, code) in [("handoff", 0), ("combine", 1)] {
                let out = f.run(&[
                    "collab",
                    "verify",
                    "--batch",
                    dir,
                    "--offline",
                    "--stage",
                    stage,
                    "--item",
                    "B2",
                ]);
                status(&out, code);
                assert_eq!(output_json(&out)["verdict"] == "ready", code == 0);
            }
        }
    }
    let verified = f.run(&["collab", "verify", "--batch", dir, "--offline"]);
    status(&verified, 0);
    assert_eq!(output_json(&verified)["counts"]["ready"], 5);
    let report = batch("preflight", &["--strict", "--offline"]);
    assert_eq!(report["order_source"], "prepared");
    assert_eq!(report["verdict"], "clean");
    let pairs: usize = report["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|repo| repo["pairs"].as_array().unwrap().len())
        .sum();
    assert_eq!(pairs, 1);
}

#[path = "batch_p12/dispatch.rs"]
mod p12_dispatch;

#[path = "batch_p0/binding.rs"]
mod p0_binding;
