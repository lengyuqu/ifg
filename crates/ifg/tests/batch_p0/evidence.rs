use super::*;

fn submit(f: &Fixture, item: &str, run: &str) -> String {
    id(
        &parse(f.leaf("submit", item, &["--run-id", run]), 0),
        "attempt_id",
    )
}

fn preview(f: &Fixture, item: &str, attempt: &str) -> Value {
    parse(f.leaf("review", item, &["--attempt", attempt]), 0)
}

fn accept(f: &Fixture, item: &str, attempt: &str) {
    let plan = preview(f, item, attempt);
    assert_eq!(plan["verdict"], "ready", "{plan}");
    parse(
        f.leaf(
            "review",
            item,
            &[
                "--attempt",
                attempt,
                "--accept",
                &id(&plan, "review_digest"),
                "--reason",
                "Confirmed the full run",
            ],
        ),
        0,
    );
}

fn integration(f: &Fixture) -> Value {
    let output = f
        .command()
        .args(["batch", "integration", "--batch"])
        .arg(&f.batch)
        .arg("--offline")
        .output()
        .unwrap();
    assert!(matches!(output.status.code(), Some(0 | 1)), "{output:?}");
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["stages"][0].clone()
}

fn check_status(f: &Fixture, item: &str, code: i32) -> Value {
    let verified = f.verify(item, code);
    verified["items"][0]["checks"][0]["verdict"].clone()
}

#[test]
fn accepted_delivery_tracks_new_failures_and_requires_an_acknowledged_full_retry() {
    let f = Fixture::new();
    let flag = f.path.join("online");
    let fail_narrow = f.path.join("fail-narrow");
    fs::write(&flag, "").unwrap();
    f.rust_source(&format!(
        "#[test] fn availability() {{ assert!(std::path::Path::new({flag:?}).exists()); }}
         #[test] fn arithmetic() {{ assert!(!std::path::Path::new({fail_narrow:?}).exists()); }}"
    ));
    f.commit();
    f.manifest(
        &[("B1", "focused", &[])],
        test_check(&["availability", "arithmetic"], &[]),
    );
    let first = id(&f.run("B1", "focused", &[], 0), "run_id");
    let attempt = submit(&f, "B1", &first);
    accept(&f, "B1", &attempt);
    assert_eq!(check_status(&f, "B1", 0), "ready");
    assert_eq!(integration(&f)["verdict"], "ready");

    fs::write(&fail_narrow, "").unwrap();
    f.run("B1", "focused", &["--case", "arithmetic"], 1);
    fs::remove_file(&fail_narrow).unwrap();
    assert_eq!(check_status(&f, "B1", 0), "ready");
    assert_eq!(preview(&f, "B1", &attempt)["verdict"], "ready");

    fs::remove_file(&flag).unwrap();
    let config = f.repo.join(".cargo/config.toml");
    fs::create_dir(config.parent().unwrap()).unwrap();
    fs::write(&config, "[build]\nincremental = false\n").unwrap();
    f.run("B1", "focused", &[], 1);
    fs::remove_file(config).unwrap();
    assert_eq!(check_status(&f, "B1", 0), "ready");
    assert_eq!(preview(&f, "B1", &attempt)["verdict"], "ready");

    let original_head = git(&f.repo, &["rev-parse", "HEAD"]);
    git(
        &f.repo,
        &["commit", "--allow-empty", "-m", "other candidate"],
    );
    f.run("B1", "focused", &[], 1);
    git(&f.repo, &["reset", "--keep", &original_head]);
    assert_eq!(check_status(&f, "B1", 0), "ready");

    let failure = f.run("B1", "focused", &[], 1);
    let failed_id = id(&failure, "run_id");
    assert_eq!(failure["run"]["result"]["result"]["counts"]["failed"], 1);
    let review_before = fs::read(f.batch.join("review.json")).unwrap();
    let inventory_before = fs::read(f.batch.join("p1/runs/epoch.json")).unwrap();
    assert_eq!(preview(&f, "B1", &attempt)["verdict"], "blocked");
    assert_eq!(check_status(&f, "B1", 1), "blocked");
    let resumed = parse(
        f.command()
            .args(["resume", "--batch"])
            .arg(&f.batch)
            .arg("--offline")
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(resumed["items"][0]["checks"][0]["verdict"], "blocked");
    assert_eq!(integration(&f)["verdict"], "blocked");
    assert_eq!(
        fs::read(f.batch.join("review.json")).unwrap(),
        review_before
    );
    assert_eq!(
        fs::read(f.batch.join("p1/runs/epoch.json")).unwrap(),
        inventory_before
    );

    fs::write(&flag, "").unwrap();
    f.run("B1", "focused", &["--case", "availability"], 0);
    let unlinked = id(&f.run("B1", "focused", &[], 0), "run_id");
    assert_eq!(
        parse(f.leaf("submit", "B1", &["--run-id", &unlinked]), 1)["verdict"],
        "blocked"
    );
    assert_eq!(check_status(&f, "B1", 1), "blocked");
    let retry = id(
        &f.run("B1", "focused", &["--supersedes", &failed_id], 0),
        "run_id",
    );
    let repaired = submit(&f, "B1", &retry);
    assert_eq!(check_status(&f, "B1", 1), "blocked");
    accept(&f, "B1", &repaired);
    assert_eq!(check_status(&f, "B1", 0), "ready");

    let original = f.batch.join("p1/runs").join(&retry).join("result.json");
    let bytes = fs::read(&original).unwrap();
    fs::remove_file(&original).unwrap();
    assert_eq!(preview(&f, "B1", &repaired)["verdict"], "unknown");
    assert_eq!(check_status(&f, "B1", 1), "unknown");
    assert_eq!(integration(&f)["verdict"], "unknown");
    fs::write(&original, "invalid JSON").unwrap();
    assert_eq!(check_status(&f, "B1", 1), "unknown");
    // A valid original in the wrong slot must also be rejected.
    let conflict = f.batch.join("p1/runs").join(&first).join("result.json");
    fs::copy(conflict, &original).unwrap();
    assert_eq!(check_status(&f, "B1", 1), "unknown");
    #[cfg(unix)]
    {
        fs::remove_file(&original).unwrap();
        let outside = f.path.join("untrusted-result.json");
        fs::write(&outside, &bytes).unwrap();
        std::os::unix::fs::symlink(outside, &original).unwrap();
        assert_eq!(check_status(&f, "B1", 1), "unknown");
        fs::remove_file(&original).unwrap();
    }
    fs::write(original, bytes).unwrap();
    assert_eq!(check_status(&f, "B1", 0), "ready");
}

#[test]
fn preserves_sibling_selection_and_legacy_manual_evidence() {
    use sha2::{Digest, Sha256};

    let f = Fixture::new();
    let flag = f.path.join("online");
    fs::write(&flag, "").unwrap();
    f.rust_source(&format!(
        "#[test] fn availability() {{ assert!(std::path::Path::new({flag:?}).exists()); }}"
    ));
    fs::write(f.repo.join("README.md"), "# Updated\n").unwrap();
    f.commit();

    let mut checks = test_check(&["availability"], &[])
        .as_array()
        .unwrap()
        .clone();
    checks.extend(docs_check().as_array().unwrap().iter().cloned());
    checks.push(json!({
        "id": "manual", "kind": "manual", "accepts": ["manual"],
        "expected": {"selection": "inspect"}
    }));
    f.manifest(
        &[
            ("B1", "focused", &["crates/ifg"]),
            ("B2", "docs", &["README.md"]),
            ("B3", "manual", &["Cargo.toml", "Cargo.lock"]),
        ],
        json!(checks),
    );

    let test = id(&f.run("B1", "focused", &[], 0), "run_id");
    accept(&f, "B1", &submit(&f, "B1", &test));
    let docs = id(&f.run("B2", "docs", &[], 0), "run_id");
    let docs_attempt = submit(&f, "B2", &docs);
    accept(&f, "B2", &docs_attempt);

    let head = git(&f.repo, &["rev-parse", "HEAD"]);
    let manual = json!({
        "schema": "ifg.collab.delivery/1", "batch_id": "focused", "revision": 1,
        "item_id": "B3", "attempt_id": "first", "candidate_oid": head, "declared_status": "done",
        "evidence": [{
            "id": "manual-1", "check_id": "manual", "source": "manual",
            "outcome": "passed", "subject": {"repo": "cli", "oid": head},
            "observed_at": "2026-01-01T01:00:00Z", "details": {"selection": "inspect"}
        }]
    })
    .to_string();
    let manual_dir = f.batch.join("deliveries/B3");
    fs::create_dir(&manual_dir).unwrap();
    fs::write(manual_dir.join("first.json"), manual.as_bytes()).unwrap();
    let digest = format!("sha256:{:x}", Sha256::digest(manual));
    let mut review: Value =
        serde_json::from_slice(&fs::read(f.batch.join("review.json")).unwrap()).unwrap();
    review["selections"].as_array_mut().unwrap().push(json!({
        "item_id": "B3", "candidate_oid": head, "attempt_id": "first", "delivery_digest": digest
    }));
    review["acknowledgements"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "item_id": "B3", "attempt_id": "first", "delivery_digest": digest,
            "evidence_id": "manual-1", "check_id": "manual", "decision": "accepted",
            "reviewer": "Coordinator", "basis": "Witnessed the inspection",
            "reviewed_at": "2026-01-01T01:01:00Z"
        }));
    f.write_batch("review.json", &review);
    assert_eq!(integration(&f)["verdict"], "ready");

    fs::remove_file(&flag).unwrap();
    let failure = id(&f.run("B1", "focused", &[], 1), "run_id");
    assert_eq!(check_status(&f, "B1", 1), "blocked");
    assert_eq!(check_status(&f, "B2", 0), "ready");
    assert_eq!(check_status(&f, "B3", 0), "ready");
    fs::write(
        f.batch.join("p1/runs").join(failure).join("result.json"),
        "{}",
    )
    .unwrap();
    assert_eq!(check_status(&f, "B1", 1), "unknown");
    assert_eq!(preview(&f, "B2", &docs_attempt)["verdict"], "ready");
    assert_eq!(check_status(&f, "B2", 0), "ready");
    assert_eq!(check_status(&f, "B3", 0), "ready");
}
