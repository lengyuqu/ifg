use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        // The shallow-clone fixture uses two disposable repositories. Keep
        // transport local to the fixture's Git subprocess, never the CLI.
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn oid(root: &Path, reference: &str) -> String {
    git(root, &["rev-parse", reference])
}

struct Repo {
    root: PathBuf,
    remote: PathBuf,
    base: String,
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    batch: Value,
    local: Value,
    review: Value,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        Self {
            _temp: temp,
            root,
            batch: json!({
                "schema":"ifg.collab.batch/1","batch_id":"round-preflight","revision":1,
                "title":"Preflight fixtures","repos":[],"items":[],"checks":[{
                    "id":"test","kind":"test","accepts":["local_review"],"expected":{"selection":"test"}
                }]
            }),
            local: json!({
                "schema":"ifg.collab.local/1","batch_id":"round-preflight",
                "worktrees":{},"repos":{}
            }),
            review: json!({
                "schema":"ifg.collab.review/1","batch_id":"round-preflight","revision":1,
                "selections":[],"acknowledgements":[]
            }),
        }
    }

    fn repo(&mut self, id: &str, files: &[(&str, &str)]) -> Repo {
        let root = self.root.join(id);
        let remote = self.root.join(format!("{id}-origin"));
        fs::create_dir(&root).unwrap();
        fs::create_dir(&remote).unwrap();
        git(&root, &["init", "-q", "--template=", "-b", "main"]);
        git(&remote, &["init", "-q", "--template=", "--bare"]);
        git(
            &root,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        edit(&root, files);
        let base = commit(&root);
        self.batch["repos"].as_array_mut().unwrap().push(json!({
            "id":id,"kind":"git","identity":remote,"target_ref":"refs/heads/main","base_oid":base
        }));
        self.local["repos"][id] = json!({"root":root,"remote":"origin"});
        Repo { root, remote, base }
    }

    fn worktree(&self, repo: &Repo, branch: &str, starting: &str) -> PathBuf {
        let path = self.root.join(format!("worktree-{branch}"));
        git(
            &repo.root,
            &[
                "worktree",
                "add",
                "-qb",
                branch,
                path.to_str().unwrap(),
                starting,
            ],
        );
        path
    }

    fn item(&mut self, id: &str, repo: &str, branch: &str, worktree: &Path, declared: &[&str]) {
        self.batch["items"].as_array_mut().unwrap().push(json!({
            "id":id,"repo":repo,"branch":branch,"group":id,"title":id,
            "delivery":"local","required":true,"required_checks":["test"],"paths":declared
        }));
        self.local["worktrees"][id] = json!(worktree);
    }

    fn save(&self) {
        self.write("batch.json", &self.batch);
        self.write("local.json", &self.local);
    }

    fn write(&self, path: &str, value: &Value) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    }

    fn record(&mut self, item: &str, candidate: &str) {
        let path = format!("deliveries/{item}/first.json");
        self.write(
            &path,
            &json!({
                "schema":"ifg.collab.delivery/1","batch_id":"round-preflight","revision":1,
                "item_id":item,"attempt_id":"first","candidate_oid":candidate,"evidence":[]
            }),
        );
        let data = fs::read(self.root.join(path)).unwrap();
        let selections = self.review["selections"].as_array_mut().unwrap();
        selections.retain(|selection| selection["item_id"] != item);
        selections.push(json!({
            "item_id":item,"attempt_id":"first","candidate_oid":candidate,
            "delivery_digest":format!("sha256:{:x}", Sha256::digest(data))
        }));
        self.write("review.json", &self.review);
    }

    fn command(&self, args: &[&str]) -> assert_cmd::Command {
        let mut command = cargo_bin_cmd!("ifg");
        command
            .current_dir(&self.root)
            .env_remove("IRONFORGE_PAT")
            .env_remove("IRONFORGE_URL")
            .env("IRONFORGE_CONFIG_DIR", self.root.join("unused-config"))
            .args(["--no-input", "collab", "batch", "preflight", "--batch", "."])
            .args(args);
        command
    }

    fn report(&self, args: &[&str], exit: i32) -> Value {
        report(self.command(args).output().unwrap(), exit)
    }
}

fn report(output: Output, exit: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn edit(root: &Path, files: &[(&str, &str)]) {
    for (name, value) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value).unwrap();
    }
}

fn commit(root: &Path) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "fixture"]);
    oid(root, "HEAD")
}

fn issue(repo: &Value, code: &str) -> bool {
    repo["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| issue["code"] == code)
}

#[test]
fn deduplicates_shared_heads_and_compares_actual_paths_within_each_repository() {
    let mut fixture = Fixture::new();
    let cli = fixture.repo("cli", &[("api/openapi.yaml", "a\nb\nc\nd\ne\nf\n")]);
    let srv = fixture.repo("srv", &[("app.txt", "base\n")]);
    let a = fixture.worktree(&cli, "branch-a", "main");
    let b = fixture.worktree(&cli, "branch-b", "main");
    let c = fixture.worktree(&srv, "branch-c", "main");
    edit(&a, &[("api/openapi.yaml", "A\nb\nc\nd\ne\nf\n")]);
    edit(&b, &[("api/openapi.yaml", "a\nb\nc\nd\ne\nF\n")]);
    edit(&c, &[("app.txt", "server\n")]);
    for worktree in [&a, &b, &c] {
        commit(worktree);
    }
    fixture.item("A1", "cli", "branch-a", &a, &["scope-a"]);
    fixture.item("A2", "cli", "branch-a", &a, &["scope-a"]);
    fixture.item("B1", "cli", "branch-b", &b, &["scope-b"]);
    fixture.item("C1", "srv", "branch-c", &c, &["app.txt"]);
    fixture.item("C2", "srv", "branch-c", &c, &["app.txt"]);
    fixture.batch["items"][2]["dependencies"] =
        json!([{"item":"C1","at":"combine","requires":"handoff"}]);
    fixture.save();

    let report = fixture.report(&["--offline"], 0);
    assert_eq!(report["verdict"], "preview");
    assert_eq!(
        report["dependencies"],
        json!([{
            "item":"B1","repo":"cli","prerequisite":"C1","prerequisite_repo":"srv",
            "at":"combine","requires":"handoff"
        }])
    );
    let cli = &report["repositories"][0];
    let srv = &report["repositories"][1];
    assert_eq!(cli["heads"].as_array().unwrap().len(), 2);
    assert_eq!(srv["heads"].as_array().unwrap().len(), 1);
    assert_eq!(
        cli["items"].as_object().unwrap().len() + srv["items"].as_object().unwrap().len(),
        5
    );
    assert_eq!(cli["ordered_steps"][0]["items"], json!(["A1", "A2"]));
    assert_eq!(srv["ordered_steps"][0]["items"], json!(["C1", "C2"]));
    assert_eq!(srv["pairs"], json!([]));
    assert_eq!(cli["pairs"].as_array().unwrap().len(), 1);
    let pair = &cli["pairs"][0];
    assert_eq!(pair["declared_overlap"], json!([]));
    assert_eq!(pair["actual_overlap"], json!(["api/openapi.yaml"]));
    assert_eq!(pair["merge"]["status"], "clean");
    assert_eq!(
        cli["items"]["A1"]["undeclared_paths"],
        json!(["api/openapi.yaml"])
    );
    assert!(cli["follow_up_checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|check| {
            check["check"] == "api_contract" && check["items"] == json!(["A1", "A2", "B1"])
        }));
}

#[test]
fn strict_uses_current_selected_commits_and_reports_target_advancement_and_containment() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("file", "base\n")]);
    let a = fixture.worktree(&repo, "branch-a", "main");
    edit(&a, &[("file", "first\n")]);
    let first = commit(&a);
    let b = fixture.worktree(&repo, "branch-b", "branch-a");
    edit(&b, &[("file", "second\n")]);
    let second = commit(&b);
    fixture.item("A", "cli", "branch-a", &a, &["file"]);
    fixture.item("B", "cli", "branch-b", &b, &["file"]);
    fixture.save();

    let early = fixture.report(&["--strict"], 1);
    assert!(issue(&early["repositories"][0], "DELIVERY_NOT_SELECTED"));
    assert_eq!(
        early["repositories"][0]["ordered_steps"][1]["status"],
        "clean"
    );
    fixture.record("A", &first);
    fixture.record("B", &second);
    let selected = fixture.report(&["--strict"], 0);
    let initial = &selected["repositories"][0];
    assert_eq!(initial["target_oid"], repo.base);
    assert_eq!(initial["pairs"], json!([]));
    assert_eq!(initial["containments"][0]["ancestor_oid"], first);
    assert_eq!(initial["containments"][0]["descendant_oid"], second);

    git(&repo.root, &["merge", "--ff-only", "branch-b"]);
    let moved = fixture.report(&["--strict"], 0);
    let changed = &moved["repositories"][0];
    assert_eq!(changed["target_oid"], second);
    assert_eq!(changed["target_change"], "advanced");
    assert_eq!(changed["target_changed_paths"], json!(["file"]));
    assert_eq!(
        changed["ordered_steps"][0]["merge"]["reason"],
        "ALREADY_CONTAINED"
    );

    edit(&a, &[("file", "head moved\n")]);
    commit(&a);
    let moved = fixture.report(&["--strict"], 1);
    assert!(issue(&moved["repositories"][0], "CANDIDATE_MOVED"));
}

#[test]
fn rejects_multiple_selected_commits_for_one_branch_and_cross_repository_order() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("file", "base\n")]);
    let other = fixture.repo("srv", &[("file", "base\n")]);
    let a = fixture.worktree(&repo, "branch-a", "main");
    let c = fixture.worktree(&other, "branch-c", "main");
    edit(&a, &[("file", "first\n")]);
    let first = commit(&a);
    edit(&a, &[("file", "second\n")]);
    let second = commit(&a);
    fixture.item("A1", "cli", "branch-a", &a, &["file"]);
    fixture.item("A2", "cli", "branch-a", &a, &["file"]);
    fixture.item("C", "srv", "branch-c", &c, &["file"]);
    fixture.save();
    fixture.record("A1", &first);
    fixture.record("A2", &second);

    let report = fixture.report(&[], 0);
    let cli = &report["repositories"][0];
    assert_eq!(cli["verdict"], "blocked");
    assert!(issue(cli, "SAME_BRANCH_MULTIPLE_CANDIDATES"));
    assert_eq!(cli["heads"].as_array().unwrap().len(), 2);
    fixture.write(
        "order.json",
        &json!({
            "schema":"ifg.collab.preflight-order/1","repos":{"cli":["C"],"srv":["A1"]}
        }),
    );
    let rejected = fixture
        .command(&["--order", "order.json"])
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(2));
    assert!(rejected.stdout.is_empty());
}

#[test]
fn reports_ordered_conflict_even_when_every_pair_merges_cleanly() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("file", "a\nb\nc\nd\ne\nf\n")]);
    let versions = [
        ("A", "branch-a", "a\nb\nd\ne\nf\n"),
        ("B", "branch-b", "a\nc\nb\nc\nd\ne\n"),
        ("C", "branch-c", "a\nc\nb\nc\nd\ne\nf\n"),
        ("D", "branch-d", "a\nb\nc\nd\ne\nf\n"),
    ];
    for (item, branch, text) in versions {
        let worktree = fixture.worktree(&repo, branch, "main");
        let head = if item == "D" {
            oid(&worktree, "HEAD")
        } else {
            edit(&worktree, &[("file", text)]);
            commit(&worktree)
        };
        fixture.item(item, "cli", branch, &worktree, &["file"]);
        fixture.record(item, &head);
    }
    fixture.save();
    fixture.write(
        "p1/order.json",
        &json!({
            "schema":"ifg.collab.preflight-order/1","repos":{"cli":["A","B","C","D"]}
        }),
    );
    let report = fixture.report(&["--strict"], 1);
    assert_eq!(report["order_source"], "prepared");
    let cli = &report["repositories"][0];
    let pairs = cli["pairs"].as_array().unwrap();
    assert_eq!(pairs.len(), 3);
    assert!(
        pairs.iter().all(|pair| pair["merge"]["status"] == "clean"),
        "{pairs:?}"
    );
    let steps = cli["ordered_steps"].as_array().unwrap();
    assert_eq!(steps[1]["status"], "clean");
    assert_eq!(steps[2]["status"], "conflict");
    assert_eq!(steps[2]["items"], json!(["C"]));
    assert_eq!(steps[2]["previous_items"], json!(["A", "B"]));
    assert_eq!(steps[2]["merge"]["conflict_paths"], json!(["file"]));
    assert_eq!(steps[3]["status"], "not_run");
    assert!(steps[3]["merge"].is_null());

    fixture.write(
        "manual.json",
        &json!({
            "schema":"ifg.collab.preflight-order/1","repos":{"cli":["B","C","A","D"]}
        }),
    );
    let alternate = fixture.report(&["--strict", "--order", "manual.json"], 0);
    assert_eq!(alternate["order_source"], "explicit");
}

fn object_files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, directory: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, files);
            } else {
                files.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files);
    files
}

#[test]
fn captures_staged_rename_unstaged_and_untracked_paths_without_modifying_git_state() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("old", "move\n"), ("file", "base\n")]);
    let a = fixture.worktree(&repo, "branch-a", "main");
    fixture.item("A", "cli", "branch-a", &a, &["file"]);
    fixture.save();
    fixture.record("A", &repo.base);
    git(&a, &["mv", "old", "new"]);
    edit(&repo.root, &[(".git/info/exclude", "local-ignore\n")]);
    edit(&a, &[("local-ignore", "ignored\n")]);
    edit(
        &a,
        &[("file", "local edit\n"), ("untracked file", "untracked\n")],
    );

    let index = git(
        &a,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    );
    let index_before = fs::read(&index).unwrap();
    let refs_before = git(&repo.root, &["show-ref", "--head"]);
    let objects = repo.root.join(".git/objects");
    let objects_before = object_files(&objects);
    let observed = fixture.report(&[], 0);
    let item = &observed["repositories"][0]["items"]["A"];
    assert_eq!(
        item["worktree_paths"],
        json!(["file", "new", "old", "untracked file"])
    );
    assert_eq!(
        item["undeclared_paths"],
        json!(["new", "old", "untracked file"])
    );
    assert_eq!(item["worktree_dirty"], true);
    assert_eq!(observed["verdict"], "preview");

    let strict = fixture.report(&["--strict"], 1);
    assert!(issue(&strict["repositories"][0], "UNDELIVERED_CHANGES"));
    assert_eq!(fs::read(&index).unwrap(), index_before);
    assert_eq!(git(&repo.root, &["show-ref", "--head"]), refs_before);
    assert_eq!(object_files(&objects), objects_before);
    assert_eq!(fs::read_to_string(a.join("file")).unwrap(), "local edit\n");
    assert_eq!(fs::read_to_string(a.join("new")).unwrap(), "move\n");
    assert_eq!(
        fs::read_to_string(a.join("untracked file")).unwrap(),
        "untracked\n"
    );
}

#[test]
fn treats_missing_commit_and_shallow_history_as_unknown() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("file", "base\n")]);
    let a = fixture.worktree(&repo, "branch-a", "main");
    fixture.item("A", "cli", "branch-a", &a, &["file"]);
    fixture.record("A", &"1".repeat(repo.base.len()));
    fixture.save();
    let missing = fixture.report(&["--strict", "--offline"], 1);
    assert_eq!(
        missing["repositories"][0]["ordered_steps"][0]["status"],
        "unknown"
    );

    git(&repo.root, &["push", "-q", "origin", "main"]);
    git(&repo.remote, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let shallow = fixture.root.join("shallow");
    let url = url::Url::from_directory_path(&repo.remote).unwrap();
    git(
        &fixture.root,
        &[
            "clone",
            "-q",
            "--depth=1",
            url.as_str(),
            shallow.to_str().unwrap(),
        ],
    );
    git(&shallow, &["checkout", "-qb", "branch-a"]);
    fixture.local["repos"]["cli"]["root"] = json!(shallow);
    fixture.local["worktrees"]["A"] = json!(shallow);
    fixture.local["repos"]["cli"]["remote"] = json!("origin");
    fixture.record("A", &repo.base);
    fixture.save();
    let report = fixture.report(&["--strict", "--offline"], 1);
    assert!(
        issue(&report["repositories"][0], "SHALLOW_HISTORY"),
        "{report}"
    );
}

#[cfg(unix)]
#[test]
fn custom_merge_drivers_filters_and_hooks_never_execute() {
    use std::os::unix::fs::PermissionsExt;

    let mut fixture = Fixture::new();
    let repo = fixture.repo(
        "cli",
        &[
            ("file", "base\n"),
            (".gitattributes", "file merge=custom filter=custom\n"),
        ],
    );
    let a = fixture.worktree(&repo, "branch-a", "main");
    let b = fixture.worktree(&repo, "branch-b", "main");
    edit(&a, &[("file", "first\n")]);
    edit(&b, &[("file", "second\n")]);
    commit(&a);
    commit(&b);
    fixture.item("A", "cli", "branch-a", &a, &["file"]);
    fixture.item("B", "cli", "branch-b", &b, &["file"]);
    fixture.save();
    let marker = fixture.root.join("driver-executed");
    let command = format!("touch '{}'", marker.display());
    git(&repo.root, &["config", "merge.custom.driver", &command]);
    git(&repo.root, &["config", "filter.custom.clean", &command]);
    git(&repo.root, &["config", "core.fsmonitor", &command]);
    let hook = format!("#!/bin/sh\n{command}\n");
    for name in ["post-checkout", "post-merge", "reference-transaction"] {
        let path = format!(".git/hooks/{name}");
        edit(&repo.root, &[(&path, &hook)]);
        fs::set_permissions(repo.root.join(path), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let report = fixture.report(&[], 0);
    let cli = &report["repositories"][0];
    assert_eq!(cli["pairs"][0]["merge"]["reason"], "CUSTOM_MERGE_REVIEW");
    assert_eq!(cli["ordered_steps"][1]["status"], "unknown");
    assert!(issue(cli, "WORKTREE_CHANGES_INCOMPLETE"));
    assert!(!marker.exists());
}

#[cfg(unix)]
fn git_shim(fixture: &Fixture, script: &str) -> assert_cmd::Command {
    use std::os::unix::fs::PermissionsExt;

    let shim_dir = fixture.root.join("shim");
    fs::create_dir(&shim_dir).unwrap();
    let shim = shim_dir.join("git");
    fs::write(
        &shim,
        format!("#!/bin/sh\n{script}\nPATH=\"$IFG_TEST_ORIGINAL_PATH\" exec git \"$@\"\n"),
    )
    .unwrap();
    fs::set_permissions(shim, fs::Permissions::from_mode(0o755)).unwrap();
    let original = std::env::var_os("PATH").unwrap();
    let path =
        std::env::join_paths(std::iter::once(shim_dir).chain(std::env::split_paths(&original)))
            .unwrap();
    let mut command = fixture.command(&[]);
    command
        .env("PATH", path)
        .env("IFG_TEST_ORIGINAL_PATH", original);
    command
}

#[cfg(unix)]
#[test]
fn retries_a_moving_target_once_then_returns_unknown() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("file", "base\n")]);
    let a = fixture.worktree(&repo, "branch-a", "main");
    edit(&a, &[("file", "candidate\n")]);
    let candidate = commit(&a);
    fixture.item("A", "cli", "branch-a", &a, &["file"]);
    fixture.save();

    let observations = fixture.root.join("observations");
    let script = r#"
case " $* " in
    *" refs/heads/main^{commit} "*)
        read -r observed < "$IFG_TEST_COUNT"
        observed=$((observed + 1))
        printf '%s\n' "$observed" > "$IFG_TEST_COUNT"
        if [ $((observed % 2)) -eq 0 ]; then
            next=$IFG_TEST_CANDIDATE
        else
            next=$IFG_TEST_BASE
        fi
        PATH="$IFG_TEST_ORIGINAL_PATH" git update-ref refs/heads/main "$next" || exit 128
        ;;
esac
"#;
    fs::write(&observations, "0\n").unwrap();
    let output = git_shim(&fixture, script)
        .env("IFG_TEST_COUNT", &observations)
        .env("IFG_TEST_CANDIDATE", candidate)
        .env("IFG_TEST_BASE", &repo.base)
        .output()
        .unwrap();
    let report = report(output, 0);
    let cli = &report["repositories"][0];
    assert_eq!(cli["verdict"], "unknown");
    assert!(issue(cli, "OBSERVATION_CHANGED"));
    assert_eq!(cli["ordered_steps"], json!([]));
    assert_eq!(fs::read_to_string(observations).unwrap(), "3\n");
}

#[cfg(unix)]
fn merge_git_failure(fault: &str, expected: &str) {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("base", "base\n")]);
    for (id, branch) in [("A", "branch-a"), ("B", "branch-b")] {
        let worktree = fixture.worktree(&repo, branch, "main");
        edit(&worktree, &[(id, "candidate\n")]);
        fixture.record(id, &commit(&worktree));
        fixture.item(id, "cli", branch, &worktree, &[id]);
    }
    fixture.save();
    let before = object_files(&repo.root.join(".git/objects"));
    let script = format!(
        r#"
case " $* " in
    *" merge-tree "*)
        if [ ! -e "$IFG_TEST_MARKER" ]; then
            : > "$IFG_TEST_MARKER"
            {fault}
        fi
        ;;
esac
"#
    );
    let output = git_shim(&fixture, &script)
        .arg("--strict")
        .env("IFG_TEST_MARKER", fixture.root.join("fault-injected"))
        .output()
        .unwrap();
    let report = report(output, 1);
    let cli = &report["repositories"][0];
    assert_eq!(cli["verdict"], "unknown");
    assert_eq!(cli["pairs"][0]["merge"]["status"], "unknown");
    assert_eq!(cli["pairs"][0]["merge"]["reason"], expected);
    assert_eq!(cli["ordered_steps"][1]["status"], "clean");
    assert_eq!(object_files(&repo.root.join(".git/objects")), before);
}

#[cfg(unix)]
#[test]
fn distinguishes_temporary_storage_failures_from_conflicts() {
    merge_git_failure(
        "echo 'error: No space left on device' >&2; exit 128",
        "TEMP_STORAGE_FULL",
    );
}

#[cfg(unix)]
#[test]
fn distinguishes_timeout_from_conflicts_and_continues_the_report() {
    merge_git_failure("sleep 60; exit 128", "GIT_TIMEOUT");
}

#[test]
fn leaves_shared_index_bytes_and_mtime_unchanged() {
    use std::time::{Duration, SystemTime};

    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("tracked", "base\n")]);
    let worktree = fixture.worktree(&repo, "branch-a", "main");
    fixture.item("A", "cli", "branch-a", &worktree, &["tracked"]);
    fixture.save();

    git(&worktree, &["update-index", "--split-index"]);
    let shared_index = worktree.join(git(&worktree, &["rev-parse", "--shared-index-path"]));
    let timestamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::options()
        .write(true)
        .open(&shared_index)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(timestamp))
        .unwrap();
    let original = fs::read(&shared_index).unwrap();
    let safety_timestamp = fs::metadata(&shared_index).unwrap().modified().unwrap();
    edit(&worktree, &[("tracked", "local edit\n")]);

    let report = fixture.report(&[], 0);
    let cli = &report["repositories"][0];
    assert_eq!(
        cli["items"]["A"]["worktree_paths"],
        json!(["tracked"]),
        "{cli}"
    );
    assert_eq!(fs::read(&shared_index).unwrap(), original);
    assert_eq!(
        fs::metadata(shared_index).unwrap().modified().unwrap(),
        safety_timestamp
    );
}

#[test]
fn isolated_merge_uses_builtin_attributes_from_the_left_input() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo(
        "cli",
        &[("file", "base\n"), (".gitattributes", "file merge=union\n")],
    );
    let mut commits = Vec::new();
    for (id, branch, contents) in [("A", "branch-a", "first\n"), ("B", "branch-b", "second\n")] {
        let worktree = fixture.worktree(&repo, branch, "main");
        edit(&worktree, &[("file", contents)]);
        let oid = commit(&worktree);
        fixture.record(id, &oid);
        fixture.item(id, "cli", branch, &worktree, &["file"]);
        commits.push(oid);
    }
    fixture.save();
    let expected = git(
        &repo.root,
        &[
            &format!("--attr-source={}", commits[0]),
            "merge-tree",
            "--write-tree",
            &commits[0],
            &commits[1],
        ],
    );
    let report = fixture.report(&["--strict"], 0);
    let cli = &report["repositories"][0];
    assert_eq!(cli["pairs"][0]["merge"]["status"], "clean");
    assert_eq!(cli["ordered_steps"][1]["merge"]["result_tree"], expected);
}

#[path = "batch_p12/integration.rs"]
mod p12_integration;

#[path = "batch_p0/scope.rs"]
mod p0_scope;

#[path = "batch_p21/compact.rs"]
mod p21_compact;

#[path = "batch_p22/snapshot.rs"]
mod p22_snapshot;
