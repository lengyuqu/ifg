//! A single round across two ordinary Git repositories needs no forge login.
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn git(dir: &Path, args: &[&str]) -> String {
    let run = Command::new("git")
        .current_dir(dir)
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
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8(run.stdout).unwrap().trim().to_owned()
}

fn batch(dir: &Path, command: &str, args: &[&str], expected: i32) -> Value {
    let output = assert_cmd::Command::cargo_bin("ifg")
        .unwrap()
        .current_dir(dir)
        .env_remove("IRONFORGE_PAT")
        .env_remove("IRONFORGE_URL")
        .env("IRONFORGE_CONFIG_DIR", dir.join("empty"))
        .args(["--no-input", "collab", command, "--batch", "."])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(expected),
        "{args:?} {} {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn record(
    dir: &Path,
    review: &mut Value,
    id: &str,
    repo: &str,
    candidate: &str,
    tested: &str,
    outcome: &str,
) {
    let subject = json!({"repo":repo,"oid":tested});
    let evidence_id = format!("{id}-1");
    let mut details = json!({"selection":id,"worktree":"clean"});
    if outcome == "passed" && id != "B2" {
        details["passed"] = json!(5);
        details["failed"] = json!(0);
        details["skipped"] = json!(0);
    }
    if outcome == "passed" {
        details["exit_code"] = json!(0);
    }
    let data = serde_json::to_vec(&json!({
        "schema":"ifg.collab.delivery/1","batch_id":"round-17","revision":1,
        "item_id":id,"attempt_id":"first","candidate_oid":candidate,"declared_status":"done",
        "evidence":[{"id":evidence_id,"check_id":id,"source":"agent_report",
        "outcome":outcome,"subject":subject,"observed_at":"2026-01-01T01:00:00Z","details":details}]
    }))
    .unwrap();
    let path = dir.join("deliveries").join(id);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("first.json"), &data).unwrap();
    let digest = format!("sha256:{:x}", Sha256::digest(data));
    for key in ["selections", "acknowledgements"] {
        review[key]
            .as_array_mut()
            .unwrap()
            .retain(|row| row["item_id"] != id);
    }
    review["selections"].as_array_mut().unwrap().push(json!({
        "item_id":id,"candidate_oid":candidate,"attempt_id":"first","delivery_digest":digest
    }));
    if outcome == "passed" {
        review["acknowledgements"].as_array_mut().unwrap().push(json!({
            "item_id":id,"attempt_id":"first","delivery_digest":digest,"evidence_id":evidence_id,
            "check_id":id,"decision":"accepted","reviewer":"lead","reviewed_at":"2026-01-01T01:01:00Z",
            "basis":"verified in isolation"
        }));
    }
    fs::write(dir.join("review.json"), review.to_string()).unwrap();
}

#[test]
fn three_groups_recover_five_items_and_only_recheck_changed_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let mut plan = json!({"schema":"ifg.collab.batch/1","batch_id":"round-17","revision":1,
        "title":"Two repos","repos":[],"items":[],"checks":[]});
    let mut local =
        json!({"schema":"ifg.collab.local/1","batch_id":"round-17","repos":{},"worktrees":{}});
    let mut review = json!({"schema":"ifg.collab.review/1","batch_id":"round-17","revision":1,"selections":[],"acknowledgements":[]});
    let mut heads = std::collections::BTreeMap::new();
    for repo in ["srv", "cli"] {
        let root = dir.join(repo);
        git(&dir, &["init", "-b", "main", repo]);
        git(&root, &["commit", "--allow-empty", "-m", "base"]);
        let base = git(&root, &["rev-parse", "HEAD"]);
        let remote = dir.join(format!("{repo}.git"));
        git(&dir, &["clone", "--bare", repo, remote.to_str().unwrap()]);
        git(
            &root,
            &["remote", "add", "github", remote.to_str().unwrap()],
        );
        plan["repos"].as_array_mut().unwrap().push(json!({
            "id":repo,"kind":"git","identity":remote,"base_oid":base,"target_ref":"refs/heads/main"
        }));
        local["repos"][repo] = json!({"root":root,"remote":"github"});
    }
    for (id, repo, branch) in [
        ("A1", "srv", "topic"),
        ("A2", "cli", "topic"),
        ("B1", "srv", "query"),
        ("B2", "cli", "manual"),
        ("C1", "cli", "output"),
    ] {
        let root = dir.join(repo);
        let tree = dir.join(id);
        git(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                branch,
                tree.to_str().unwrap(),
                "main",
            ],
        );
        let old = git(&tree, &["rev-parse", "HEAD"]);
        if id == "A1" {
            git(&tree, &["push", "github", branch]);
        }
        git(&tree, &["commit", "--allow-empty", "-m", id]);
        let head = git(&tree, &["rev-parse", "HEAD"]);
        if id != "A1" {
            git(&tree, &["push", "github", branch]);
        }
        local["worktrees"][id] = json!(tree);
        plan["checks"].as_array_mut().unwrap().push(json!({"id":id,
            "kind":if id=="B2" {"docs"} else {"test"},"accepts":["local_review"],"expected":{"selection":id}}));
        let mut item = json!({"id":id,"group":&id[..1],"title":id,"repo":repo,
            "branch":branch,"required":true,"delivery":"remote","required_checks":[id]});
        if id == "A2" {
            item["dependencies"] = json!([{"item":"A1","at":"combine","requires":"handoff"}]);
        }
        plan["items"].as_array_mut().unwrap().push(item);
        record(
            &dir,
            &mut review,
            id,
            repo,
            &head,
            if id == "B1" { &old } else { &head },
            if id == "C1" { "running" } else { "passed" },
        );
        heads.insert(id, head);
    }
    fs::write(dir.join("batch.json"), plan.to_string()).unwrap();
    fs::write(dir.join("local.json"), local.to_string()).unwrap();
    let refs =
        || ["srv", "cli", "srv.git", "cli.git"].map(|repo| git(&dir.join(repo), &["show-ref"]));
    let before = refs();
    let initial = batch(&dir, "resume", &[], 0);
    assert_eq!(
        initial["counts"],
        json!({"required":5,"located":5,"complete":4,"ready":1,"blocked":2,"stale":1,"unknown":1,"optional":0}),
        "{initial}"
    );
    assert_eq!(initial["items"][1]["own_verdict"], "ready");
    assert_eq!(initial["items"][1]["verdict"], "blocked");
    let strict = batch(&dir, "verify", &["--json"], 1);
    assert_eq!(initial["items"], strict["items"]);
    assert!(!initial.to_string().contains(dir.to_str().unwrap()));
    assert_eq!(
        batch(&dir, "verify", &["--item", "A2", "--stage", "handoff"], 0)["counts"]["required"],
        1
    );
    assert_eq!(
        batch(&dir, "verify", &["--item", "A2"], 1)["counts"]["required"],
        2
    );
    assert_eq!(
        batch(&dir, "verify", &["--stage", "handoff"], 1)["counts"]["ready"],
        2
    );
    assert_eq!(refs(), before);
    git(&dir.join("A1"), &["push", "github", "topic"]);
    let advanced = batch(&dir, "verify", &[], 1);
    assert_eq!(advanced["verdict"], "stale", "{advanced}");
    assert_eq!(advanced["counts"]["ready"], 3);
    record(
        &dir,
        &mut review,
        "B1",
        "srv",
        &heads["B1"],
        &heads["B1"],
        "passed",
    );
    assert_eq!(batch(&dir, "verify", &[], 1)["verdict"], "unknown");
    record(
        &dir,
        &mut review,
        "C1",
        "cli",
        &heads["C1"],
        &heads["C1"],
        "passed",
    );
    let all = batch(&dir, "verify", &[], 0);
    assert_eq!(all["counts"]["ready"], 5);
    assert_eq!(all["complete"], true);
    assert_ne!(batch(&dir, "verify", &["--offline"], 1)["verdict"], "ready");
    fs::write(dir.join("A1/uncommitted"), "local work").unwrap();
    let dirty = batch(&dir, "verify", &[], 1);
    assert_ne!(dirty["items"][0]["verdict"], "ready");
    assert_eq!(
        fs::read_to_string(dir.join("A1/uncommitted")).unwrap(),
        "local work"
    );
}
