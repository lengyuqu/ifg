use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use tempfile::TempDir;

use super::super::{Relation, Worktree};
use super::{collect, collect_selected, Snapshot};
use crate::error::EXIT_USAGE;

const OID: &str = "1111111111111111111111111111111111111111";

fn manifest(identity: &str, base: &str) -> Value {
    json!({
        "schema": "ifg.collab.batch/1",
        "batch_id": "round",
        "title": "Round",
        "revision": 1,
        "repos": [{"id": "repo", "kind": "git", "identity": identity,
            "target_ref": "refs/heads/main", "base_oid": base}],
        "checks": [{"id": "verify", "kind": "test", "accepts": ["local_review"],
            "expected": {"selection": "regressions"}}],
        "items": [{"id": "A1", "group": "A", "repo": "repo", "branch": "feature/item",
            "title": "Item", "required": true, "delivery": "remote", "required_checks": ["verify"]}]
    })
}

fn write_json(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn review(selections: Value) -> Value {
    json!({"schema": "ifg.collab.review/1", "batch_id": "round", "revision": 1,
        "selections": selections, "acknowledgements": []})
}

fn selection(item: &str, attempt: &str, candidate: &str) -> Value {
    json!({"item_id": item, "attempt_id": attempt, "candidate_oid": candidate,
        "delivery_digest": "sha256:aaaa"})
}

fn usage(dir: &Path) {
    let error = collect(dir, true).unwrap_err();
    assert_eq!(error.exit_code(), EXIT_USAGE, "{error:?}");
    assert!(!error.to_string().contains("private-value"));
    assert!(!error
        .to_string()
        .contains(&dir.to_string_lossy().to_string()));
}

#[test]
fn validates_manifest_and_preserves_dependency_gaps_for_evaluation() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("batch.json");
    assert_eq!(collect(dir.path(), true).unwrap_err().exit_code(), 8);
    let baseline = manifest("github.com/example/project", OID);

    let mut batch = baseline.clone();
    batch["items"][0]["dependencies"] = json!([
        {"item": "missing", "at": "combine", "requires": "handoff"},
        {"item": "A1", "at": "combine", "requires": "combine"}
    ]);
    write_json(&file, &batch);
    let snapshot = collect(dir.path(), true).unwrap();
    assert_eq!(snapshot.batch.items[0].dependencies.len(), 2);
    assert!(snapshot.facts["A1"].delivery.is_null());

    for (field, bad) in [
        ("schema", json!("ifg.collab.batch/9")),
        ("revision", json!(0)),
        (
            "items",
            json!([baseline["items"][0].clone(), baseline["items"][0].clone()]),
        ),
        ("checks", json!([])),
    ] {
        let mut batch = baseline.clone();
        batch[field] = bad;
        write_json(&file, &batch);
        usage(dir.path());
    }
    for (field, bad) in [
        ("paths", json!(["src/../../private-value"])),
        ("id", json!("C:\\private-value")),
        ("branch", json!("feature/*")),
        ("required_checks", json!([])),
        ("repo", json!("private-value")),
    ] {
        let mut batch = baseline.clone();
        batch["items"][0][field] = bad;
        write_json(&file, &batch);
        usage(dir.path());
    }
}

#[test]
fn validates_local_bindings_without_exposing_their_contents() {
    let dir = tempfile::tempdir().unwrap();
    write_json(
        &dir.path().join("batch.json"),
        &manifest("github.com/example/project", OID),
    );
    let local = dir.path().join("local.json");
    for repos in [
        json!({"missing": {"root": dir.path(), "remote": "origin"}}),
        json!({"repo": {"root": "private-value", "remote": "origin"}}),
        json!({"repo": {"root": dir.path(), "remote": "-private-value"}}),
    ] {
        write_json(
            &local,
            &json!({"schema": "ifg.collab.local/1", "batch_id": "round", "repos": repos}),
        );
        usage(dir.path());
    }
}

#[test]
fn uses_only_explicitly_selected_delivery_and_digests_its_exact_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let deliveries = dir.path().join("deliveries/A1");
    fs::create_dir_all(&deliveries).unwrap();
    write_json(
        &dir.path().join("batch.json"),
        &manifest("github.com/example/project", OID),
    );
    fs::write(deliveries.join("run-1.json"), b"{}").unwrap();
    fs::write(deliveries.join("run-2.json"), b"{\"newer\":true}").unwrap();
    let facts = &collect(dir.path(), true).unwrap().facts["A1"];
    assert!(facts.delivery.is_null());
    assert!(facts.digest.is_none());

    let file = dir.path().join("review.json");
    write_json(&file, &review(json!([selection("A1", "run-1", OID)])));
    let facts = &collect(dir.path(), true).unwrap().facts["A1"];
    assert_eq!(facts.delivery, json!({}));
    assert_eq!(
        facts.digest.as_deref(),
        Some("sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a")
    );

    write_json(
        &file,
        &review(json!([
            selection("A1", "run-1", OID),
            selection("A1", "run-2", OID)
        ])),
    );
    assert!(collect(dir.path(), true).unwrap().facts["A1"]
        .digest
        .is_none());
    write_json(&file, &review(json!([selection("A1", "unwritten", OID)])));
    assert!(collect(dir.path(), true).unwrap().facts["A1"]
        .issues
        .iter()
        .any(|code| code == "DELIVERY_MISSING"));
}

#[test]
fn rejects_duplicate_keys_and_bad_selection_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let batch_file = dir.path().join("batch.json");
    let baseline = manifest("github.com/example/project", OID);
    let batch = serde_json::to_string(&baseline).unwrap();
    fs::write(
        &batch_file,
        batch.replace(
            "\"selection\":\"regressions\"",
            "\"selection\":\"regressions\",\"selection\":\"private-value\"",
        ),
    )
    .unwrap();
    usage(dir.path());
    write_json(&batch_file, &baseline);

    let review_file = dir.path().join("review.json");
    for record in [
        selection("A1", "../private-value", OID),
        selection("private-value", "run", OID),
    ] {
        write_json(&review_file, &review(json!([record])));
        usage(dir.path());
    }
    fs::write(
        &review_file,
        br#"{"schema":"ifg.collab.review/1","selections":[],"selections":[]}"#,
    )
    .unwrap();
    usage(dir.path());

    let deliveries = dir.path().join("deliveries/A1");
    fs::create_dir_all(&deliveries).unwrap();
    write_json(&review_file, &review(json!([selection("A1", "run", OID)])));
    fs::write(
        deliveries.join("run.json"),
        br#"{"evidence":[{"same":1,"same":2}]}"#,
    )
    .unwrap();
    let facts = &collect(dir.path(), true).unwrap().facts["A1"];
    assert!(facts.issues.iter().any(|code| code == "DELIVERY_INVALID"));
    assert!(facts.digest.is_none());
}

#[test]
fn rejects_oversized_records_and_refuses_symlinked_records() {
    let dir = tempfile::tempdir().unwrap();
    let batch_file = dir.path().join("batch.json");
    fs::File::create(&batch_file)
        .unwrap()
        .set_len(4 * 1024 * 1024 + 1)
        .unwrap();
    usage(dir.path());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("private-value.json");
        write_json(&secret, &manifest("github.com/example/project", OID));
        fs::remove_file(&batch_file).unwrap();
        symlink(&secret, &batch_file).unwrap();
        usage(dir.path());
        fs::remove_file(&batch_file).unwrap();
        write_json(&batch_file, &manifest("github.com/example/project", OID));

        let deliveries = dir.path().join("deliveries");
        symlink(outside.path(), &deliveries).unwrap();
        write_json(
            &dir.path().join("review.json"),
            &review(json!([selection("A1", "run", OID)])),
        );
        let facts = &collect(dir.path(), true).unwrap().facts["A1"];
        assert!(facts.issues.iter().any(|code| code == "DELIVERY_INVALID"));

        fs::remove_file(&deliveries).unwrap();
        fs::create_dir_all(deliveries.join("A1")).unwrap();
        symlink(&secret, deliveries.join("A1/run.json")).unwrap();
        let facts = &collect(dir.path(), true).unwrap().facts["A1"];
        assert!(facts.issues.iter().any(|code| code == "DELIVERY_INVALID"));
        assert!(facts.digest.is_none());
    }
}

struct GitFixture {
    _temp: TempDir,
    dir: PathBuf,
    root: PathBuf,
    remote: PathBuf,
    base: String,
    candidate: String,
}

impl GitFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        let root = parent.join("checkout");
        let remote = parent.join("remote.git");
        let dir = parent.join("round");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&dir).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        let base = commit(&root, "base");
        git(&root, &["switch", "-q", "-c", "feature/item"]);
        let candidate = commit(&root, "candidate");
        git(
            &parent,
            &[
                "clone",
                "-q",
                "--bare",
                root.to_str().unwrap(),
                remote.to_str().unwrap(),
            ],
        );
        let remote_url = url::Url::from_file_path(&remote).unwrap();
        git(&root, &["remote", "add", "trusted", remote_url.as_str()]);
        let fixture = Self {
            _temp: temp,
            dir,
            root,
            remote,
            base,
            candidate,
        };
        fixture.bind(&fixture.root);
        fixture.select(&fixture.candidate);
        fixture
    }

    fn bind(&self, worktree: &Path) {
        write_json(
            &self.dir.join("batch.json"),
            &manifest(self.remote.to_str().unwrap(), &self.base),
        );
        write_json(
            &self.dir.join("local.json"),
            &json!({
                "schema": "ifg.collab.local/1", "batch_id": "round",
                "repos": {"repo": {"root": self.root, "remote": "trusted"}},
                "worktrees": {"A1": worktree}
            }),
        );
    }

    fn select(&self, candidate: &str) {
        let deliveries = self.dir.join("deliveries/A1");
        fs::create_dir_all(&deliveries).unwrap();
        write_json(
            &deliveries.join("run.json"),
            &json!({"candidate_oid": candidate}),
        );
        write_json(
            &self.dir.join("review.json"),
            &review(json!([selection("A1", "run", candidate)])),
        );
    }

    fn read(&self, offline: bool) -> Snapshot {
        collect(&self.dir, offline).unwrap()
    }
}

fn git(root: &Path, args: &[&str]) -> String {
    let result = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=fixture",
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
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

fn commit(root: &Path, message: &str) -> String {
    git(root, &["commit", "-q", "--allow-empty", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

#[test]
fn captures_live_ref_checkout_and_offline_without_mutating_git() {
    let f = GitFixture::new();
    // Also record an index entry so any optional Git index rewrite is visible.
    fs::write(f.root.join("fixture.txt"), "tracked").unwrap();
    git(&f.root, &["add", "fixture.txt"]);
    let staged = fs::read(f.root.join(".git/index")).unwrap();
    let refs = git(&f.remote, &["show-ref"]);

    let online = f.read(false);
    let facts = &online.facts["A1"];
    assert_eq!(facts.relation, Relation::Equal, "{facts:?}");
    assert_eq!(facts.worktree, Worktree::Dirty);
    assert_eq!(facts.local_oid.as_deref(), Some(f.candidate.as_str()));
    assert_eq!(facts.remote_oid, facts.local_oid);
    assert_eq!(facts.target_oid.as_deref(), Some(f.base.as_str()));
    assert_eq!(f.read(false).facts["A1"].issues, facts.issues);
    assert_eq!(git(&f.remote, &["show-ref"]), refs);
    assert_eq!(fs::read(f.root.join(".git/index")).unwrap(), staged);

    let offline = f.read(true);
    let facts = &offline.facts["A1"];
    assert_eq!(facts.relation, Relation::Offline);
    assert_eq!(facts.worktree, Worktree::Dirty);
    assert!(facts.remote_oid.is_none());
    assert!(facts.target_oid.is_none());
}

#[test]
fn differentiates_candidate_ancestry_missing_ref_and_incomplete_history() {
    let f = GitFixture::new();
    git(
        &f.remote,
        &["update-ref", "refs/heads/feature/item", &f.base],
    );
    let facts = &f.read(false).facts["A1"];
    assert_eq!(facts.relation, Relation::CandidateAhead);
    assert!(facts.issues.iter().any(|code| code == "LOCAL_HEAD_AHEAD"));
    git(
        &f.remote,
        &["update-ref", "refs/heads/feature/item", &f.candidate],
    );
    f.select(&f.base);
    assert_eq!(f.read(false).facts["A1"].relation, Relation::RemoteAhead);
    git(&f.root, &["update-ref", "refs/heads/feature/item", &f.base]);
    assert!(f.read(false).facts["A1"]
        .issues
        .iter()
        .any(|code| code == "LOCAL_HEAD_BEHIND"));
    git(
        &f.root,
        &["update-ref", "refs/heads/feature/item", &f.candidate],
    );

    let empty_tree = git(&f.remote, &["rev-parse", "refs/heads/main^{tree}"]);
    let other = git(
        &f.remote,
        &["commit-tree", &empty_tree, "-p", &f.base, "-m", "other"],
    );
    git(
        &f.remote,
        &["update-ref", "refs/heads/feature/item", &other],
    );
    f.select(&f.candidate);
    let facts = &f.read(false).facts["A1"];
    assert_eq!(facts.relation, Relation::Incomplete);
    assert_eq!(facts.remote_oid.as_deref(), Some(other.as_str()));

    // Make the independent commit available in the local object store.
    fs::write(
        f.root.join(".git/objects/info/alternates"),
        f.remote.join("objects").to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(f.read(false).facts["A1"].relation, Relation::Diverged);

    git(&f.remote, &["update-ref", "-d", "refs/heads/feature/item"]);
    git(
        &f.root,
        &[
            "update-ref",
            "refs/remotes/trusted/feature/item",
            &f.candidate,
        ],
    );
    let facts = &f.read(false).facts["A1"];
    assert_eq!(facts.relation, Relation::Missing);
    assert!(facts.remote_oid.is_none());
    assert!(f.read(true).facts["A1"].remote_oid.is_none());
}

#[test]
fn rechecks_identity_and_distinguishes_unbound_wrong_and_unrelated_worktrees() {
    let f = GitFixture::new();
    let linked = f.root.with_file_name("linked");
    git(
        &f.root,
        &["worktree", "add", "-q", linked.to_str().unwrap(), "main"],
    );
    f.bind(&linked);
    let facts = &f.read(false).facts["A1"];
    assert_eq!(facts.worktree, Worktree::WrongBranch);
    assert!(facts.local_oid.is_none());

    let unrelated = f.root.with_file_name("unrelated");
    fs::create_dir(&unrelated).unwrap();
    git(&unrelated, &["init", "-q", "-b", "feature/item"]);
    commit(&unrelated, "another repo");
    f.bind(&unrelated);
    assert_eq!(f.read(false).facts["A1"].worktree, Worktree::Unrelated);

    f.bind(&f.root);
    git(
        &f.root,
        &[
            "remote",
            "set-url",
            "trusted",
            "https://example.invalid/private-value.git",
        ],
    );
    let facts = &f.read(false).facts["A1"];
    assert!(facts
        .issues
        .iter()
        .any(|code| code == "REPO_IDENTITY_MISMATCH"));
    assert!(facts.remote_oid.is_none());
    assert_eq!(facts.worktree, Worktree::Unavailable);

    fs::remove_file(f.dir.join("local.json")).unwrap();
    let facts = &f.read(false).facts["A1"];
    assert_eq!(facts.worktree, Worktree::Unbound);
    assert!(facts.issues.iter().any(|code| code == "REPO_UNBOUND"));
}

#[test]
fn subset_reads_only_stage_prerequisites_and_validates_selection_first() {
    let dir = tempfile::tempdir().unwrap();
    let mut batch = manifest("github.com/example/project", OID);
    let mut prerequisite = batch["items"][0].clone();
    prerequisite["id"] = json!("A2");
    prerequisite["dependencies"] = json!([
        {"item": "A3", "at": "combine", "requires": "handoff"},
        {"item": "A4", "at": "handoff", "requires": "handoff"}
    ]);
    let mut excluded = batch["items"][0].clone();
    excluded["id"] = json!("A3");
    let mut transitive = batch["items"][0].clone();
    transitive["id"] = json!("A4");
    batch["items"][0]["dependencies"] = json!([
        {"item": "A2", "at": "combine", "requires": "handoff"}
    ]);
    batch["items"]
        .as_array_mut()
        .unwrap()
        .extend([prerequisite, excluded, transitive]);
    write_json(&dir.path().join("batch.json"), &batch);
    let review_file = dir.path().join("review.json");
    write_json(&review_file, &review(json!([selection("A3", "run", OID)])));

    let requested = ["A1".to_owned()];
    let handoff = collect_selected(dir.path(), true, "handoff", &requested).unwrap();
    assert_eq!(
        handoff.facts.keys().map(String::as_str).collect::<Vec<_>>(),
        ["A1"]
    );
    let combine = collect_selected(dir.path(), true, "combine", &requested).unwrap();
    assert_eq!(
        combine.facts.keys().map(String::as_str).collect::<Vec<_>>(),
        ["A1", "A2", "A4"]
    );
    assert_eq!(combine.batch.items.len(), 4);
    assert_eq!(combine.review["selections"][0]["item_id"], "A3");

    fs::write(review_file, b"not valid JSON").unwrap();
    assert_eq!(
        collect_selected(dir.path(), true, "combine", &["absent".into()])
            .unwrap_err()
            .exit_code(),
        8
    );
}

#[test]
fn matches_ironforge_http_binding_with_a_deployment_prefix() {
    let f = GitFixture::new();
    let mut batch = manifest("forge.invalid:8443/services/forge/acme/project", &f.base);
    batch["repos"][0]["kind"] = json!("ironforge");
    batch["repos"][0]["repo_id"] = json!(42);
    write_json(&f.dir.join("batch.json"), &batch);
    git(
        &f.root,
        &[
            "remote",
            "set-url",
            "trusted",
            "https://forge.invalid:8443/services/forge/git/acme/project.git",
        ],
    );
    let facts = &f.read(true).facts["A1"];
    assert_eq!(facts.worktree, Worktree::Clean);
    assert_eq!(facts.relation, Relation::Offline);

    for (remote, valid) in [
        (
            "https://forge.invalid:8443/services/forge/acme/project.git",
            true,
        ),
        (
            "https://forge.invalid:8443/services/forge/acme/project",
            true,
        ),
        (
            "https://forge.invalid:8444/services/forge/acme/project.git",
            false,
        ),
        (
            "https://wrong.invalid:8443/services/forge/acme/project.git",
            false,
        ),
        (
            "https://forge.invalid:8443/services/forge/acme/other.git",
            false,
        ),
        ("https://forge.invalid:8443/acme/project.git", false),
    ] {
        git(&f.root, &["remote", "set-url", "trusted", remote]);
        let facts = &f.read(true).facts["A1"];
        assert_eq!(facts.worktree == Worktree::Clean, valid, "{remote}");
    }
    git(
        &f.root,
        &[
            "remote",
            "set-url",
            "trusted",
            "https://forge.invalid:8443/other/forge/git/acme/project.git",
        ],
    );
    let facts = &f.read(true).facts["A1"];
    assert!(facts
        .issues
        .iter()
        .any(|code| code == "REPO_IDENTITY_MISMATCH"));
    assert_eq!(facts.worktree, Worktree::Unavailable);
}
