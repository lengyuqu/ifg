use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::super::{Batch, Dependency, Facts, Relation, Snapshot, Worktree};
use super::evaluate;

const AT: &str = "2026-12-29T01:08:00Z";
const A1: &str = "3333333333333333333333333333333333333333";
const A2: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B1: &str = "5555555555555555555555555555555555555555";
const B2: &str = "7777777777777777777777777777777777777777";
const C1: &str = "8888888888888888888888888888888888888888";
const OLD: &str = "6666666666666666666666666666666666666666";

fn run(check: &str, repo: &str, oid: &str, outcome: &str) -> Value {
    json!({
        "id": format!("{check}-first"), "check_id": check,
        "subject": {"repo": repo, "oid": oid}, "source": "agent_report",
        "outcome": outcome, "observed_at": "2026-12-29T01:00:00Z",
        "details": {"selection": check, "worktree": "clean", "passed": 5, "failed": 0, "skipped": 0, "exit_code": 0},
    })
}

fn delivery(snapshot: &mut Snapshot, item: &str, candidate: &str, records: Vec<Value>) {
    let delivery = json!({
        "schema": "ifg.collab.delivery/1", "batch_id": snapshot.batch.batch_id,
        "revision": snapshot.batch.revision, "item_id": item, "attempt_id": "try-1",
        "declared_status": "done", "candidate_oid": candidate, "evidence": records,
    });
    let digest = format!(
        "sha256:{:x}",
        Sha256::digest(serde_json::to_vec(&delivery).unwrap())
    );
    let selection = json!({
        "item_id": item, "attempt_id": "try-1", "candidate_oid": candidate, "delivery_digest": digest,
    });
    let selections = snapshot.review["selections"].as_array_mut().unwrap();
    selections.retain(|previous| previous["item_id"] != item);
    selections.push(selection);
    let acks = snapshot.review["acknowledgements"].as_array_mut().unwrap();
    acks.retain(|previous| previous["item_id"] != item);
    acks.extend(records.iter().map(|run| {
        json!({
            "item_id": item, "attempt_id": "try-1", "delivery_digest": digest,
            "evidence_id": run["id"], "check_id": run["check_id"], "decision": "accepted",
            "reviewer": "coordinator", "reviewed_at": "2026-12-29T01:05:00Z",
            "basis": "Matched the observed scope and commit.",
        })
    }));
    let facts = snapshot.facts.entry(item.to_string()).or_default();
    facts.delivery = delivery;
    facts.digest = Some(digest);
}

fn fixture() -> Snapshot {
    let batch: Batch = serde_json::from_value(json!({
        "schema": "ifg.collab.batch/1", "batch_id": "round-17", "revision": 1, "title": "Three groups",
        "repos": [
            {"id": "srv", "kind": "git", "identity": "github.com/acme/ironforge", "target_ref": "refs/heads/main", "base_oid": "1".repeat(40)},
            {"id": "cli", "kind": "git", "identity": "github.com/acme/ifg", "target_ref": "refs/heads/main", "base_oid": "2".repeat(40)},
        ],
        "checks": [
            {"id": "search-http", "kind": "test", "accepts": ["local_review"], "expected": {"selection": "search-http", "database": "postgres-17"}},
            {"id": "search-cli", "kind": "test", "accepts": ["local_review"], "expected": {"selection": "search-cli"}},
            {"id": "project-query", "kind": "test", "accepts": ["local_review"], "expected": {"selection": "project-query"}},
            {"id": "manual-links", "kind": "docs", "accepts": ["local_review"], "expected": {"selection": "manual-links"}},
            {"id": "cli-output", "kind": "test", "accepts": ["local_review"], "expected": {"selection": "cli-output"}},
        ],
        "items": [
            {"id": "A1", "group": "A", "repo": "srv", "title": "Search API", "branch": "feature/search", "required": true, "delivery": "remote",
             "required_checks": ["search-http"]},
            {"id": "A2", "group": "A", "repo": "cli", "title": "Search CLI", "branch": "feature/search", "required": true, "delivery": "remote",
             "required_checks": ["search-cli"], "dependencies": [{"item": "A1", "at": "combine", "requires": "handoff"}]},
            {"id": "B1", "group": "B", "repo": "srv", "title": "Queries", "branch": "feature/project-query", "required": true, "delivery": "remote",
             "required_checks": ["project-query"]},
            {"id": "B2", "group": "B", "repo": "cli", "title": "Docs", "branch": "docs/projects", "required": true, "delivery": "remote",
             "required_checks": ["manual-links"]},
            {"id": "C1", "group": "C", "repo": "cli", "title": "Output", "branch": "feature/output", "required": true, "delivery": "remote",
             "required_checks": ["cli-output"]},
        ],
    })).unwrap();
    let mut snapshot = Snapshot {
        batch,
        review: json!({
            "schema": "ifg.collab.review/1", "batch_id": "round-17", "revision": 1,
            "selections": [], "acknowledgements": [],
        }),
        ..Snapshot::default()
    };
    let mut api = run("search-http", "srv", A1, "passed");
    api["subject"]["database"] = json!("postgres-17");
    let mut docs = run("manual-links", "cli", B2, "passed");
    docs["details"] = json!({"selection": "manual-links"});
    let mut running = run("cli-output", "cli", C1, "running");
    running["details"] = json!({"selection": "cli-output"});
    for (item, candidate, record) in [
        ("A1", A1, api),
        ("A2", A2, run("search-cli", "cli", A2, "passed")),
        ("B1", B1, run("project-query", "srv", OLD, "passed")),
        ("B2", B2, docs),
        ("C1", C1, running),
    ] {
        snapshot.facts.insert(
            item.into(),
            Facts {
                remote_oid: Some(candidate.into()),
                relation: Relation::Equal,
                ..Facts::default()
            },
        );
        delivery(&mut snapshot, item, candidate, vec![record]);
    }
    let a1 = snapshot.facts.get_mut("A1").unwrap();
    a1.local_oid = Some(A1.into());
    a1.worktree = Worktree::Clean;
    a1.remote_oid = Some(OLD.into());
    a1.relation = Relation::CandidateAhead;
    snapshot
}

fn report(snapshot: &Snapshot, stage: &str, selected: &[&str]) -> Value {
    let selected: Vec<_> = selected.iter().map(|name| (*name).into()).collect();
    evaluate(snapshot, "verify", stage, &selected, AT).unwrap()
}

fn item<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap()
}

fn has_reason(row: &Value, code: &str) -> bool {
    row["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|reason| reason["code"] == code)
}

#[test]
fn three_groups_five_items_and_four_states() {
    let mut snapshot = fixture();
    let initial = report(&snapshot, "combine", &[]);
    assert_eq!(
        initial["counts"],
        json!({
            "required": 5, "located": 5, "complete": 4, "ready": 1, "blocked": 2,
            "stale": 1, "unknown": 1, "optional": 0,
        })
    );
    assert_eq!(initial["verdict"], "blocked");
    assert_eq!(initial["complete"], false);
    assert!(has_reason(item(&initial, "A1"), "LOCAL_AHEAD"));
    assert!(has_reason(item(&initial, "A2"), "DEPENDENCY_BLOCKED"));
    assert_eq!(item(&initial, "A2")["own_verdict"], "ready");
    assert_eq!(
        item(&initial, "A2")["root_causes"],
        json!([{"item": "A1", "stage": "handoff"}])
    );
    assert!(has_reason(item(&initial, "B1"), "EVIDENCE_OUTDATED"));
    assert!(has_reason(item(&initial, "C1"), "RESULT_UNKNOWN"));
    assert_eq!(report(&snapshot, "handoff", &[])["counts"]["ready"], 2);

    let a1 = snapshot.facts.get_mut("A1").unwrap();
    a1.remote_oid = Some(A1.into());
    a1.relation = Relation::Equal;
    let after_push = report(&snapshot, "combine", &[]);
    assert_eq!(after_push["counts"]["ready"], 3);
    assert_eq!(after_push["verdict"], "stale");
    delivery(
        &mut snapshot,
        "B1",
        B1,
        vec![run("project-query", "srv", B1, "passed")],
    );
    let confirmed = report(&snapshot, "combine", &[]);
    assert_eq!(confirmed["counts"]["ready"], 4);
    assert_eq!(confirmed["verdict"], "unknown");
    delivery(
        &mut snapshot,
        "C1",
        C1,
        vec![run("cli-output", "cli", C1, "passed")],
    );
    let all = report(&snapshot, "combine", &[]);
    assert_eq!(all["counts"]["ready"], 5);
    assert_eq!(all["verdict"], "ready");
    assert_eq!(all["complete"], true);
    assert_eq!(all, report(&snapshot, "combine", &[]));
}

#[test]
fn subset_orders_and_uses_the_requested_dependency_stage() {
    let snapshot = fixture();
    let handoff = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(handoff["verdict"], "ready");
    assert_eq!(
        handoff["scope"],
        json!({"kind": "subset", "known": true, "selected": ["A2"], "added_dependencies": []})
    );
    let combine = report(&snapshot, "combine", &["A2"]);
    assert_eq!(combine["verdict"], "blocked");
    assert_eq!(combine["scope"]["added_dependencies"], json!(["A1"]));
    assert_eq!(combine["items"][0]["id"], "A1");
    assert_eq!(combine["items"][0]["evaluated_stage"], "handoff");
    assert_eq!(combine["counts"]["required"], 2);
    assert_eq!(report(&snapshot, "combine", &["B2"])["verdict"], "ready");
    assert!(matches!(
        evaluate(&snapshot, "verify", "combine", &["wrong-id".into()], AT),
        Err(crate::error::AppError::NotFound(_))
    ));
    assert!(matches!(
        evaluate(&snapshot, "verify", "combine", &[String::new()], AT),
        Err(crate::error::AppError::Usage(_))
    ));
}

#[test]
fn failures_need_a_later_linked_retest_of_the_original_coverage() {
    let mut snapshot = fixture();
    snapshot.batch.checks[1]
        .expected
        .insert("required_cases".into(), json!(["a", "b"]));
    let mut failed = run("search-cli", "cli", A2, "failed");
    failed["details"]["passed"] = json!(4);
    failed["details"]["covered_cases"] = json!(["a", "b", "c"]);
    failed["details"]["failed"] = json!(1);
    let mut passed = run("search-cli", "cli", A2, "passed");
    passed["id"] = json!("retry");
    passed["observed_at"] = json!("2026-12-29T01:02:00Z");
    passed["details"]["covered_cases"] = json!(["a", "b", "c"]);
    delivery(
        &mut snapshot,
        "A2",
        A2,
        vec![failed.clone(), passed.clone()],
    );
    let no_link = report(&snapshot, "handoff", &["A2"]);
    assert!(has_reason(item(&no_link, "A2"), "EVIDENCE_CONFLICT"));
    passed["supersedes"] = failed["id"].clone();
    passed["details"]["covered_cases"] = json!(["a", "b"]);
    delivery(
        &mut snapshot,
        "A2",
        A2,
        vec![failed.clone(), passed.clone()],
    );
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "blocked");
    passed["details"]["covered_cases"] = json!(["a", "b", "c"]);
    delivery(&mut snapshot, "A2", A2, vec![failed, passed]);
    let after = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(after["verdict"], "ready");
    assert_eq!(item(&after, "A2")["checks"][0]["evidence_id"], "retry");
    assert_eq!(
        item(&after, "A2")["checks"][0]["observations"][0]["verdict"],
        "blocked"
    );
}

#[test]
fn wrong_digest_and_duplicate_candidates_are_conflicts() {
    let mut snapshot = fixture();
    snapshot.facts.get_mut("A2").unwrap().digest = Some("f".repeat(64));
    let changed = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(changed["verdict"], "blocked");
    assert!(has_reason(item(&changed, "A2"), "CANDIDATE_CONFLICT"));
    assert_eq!(item(&changed, "A2")["checks"][0]["source"], Value::Null);
    let first = snapshot.review["selections"][1].clone();
    snapshot.review["selections"]
        .as_array_mut()
        .unwrap()
        .push(first);
    assert!(has_reason(
        item(&report(&snapshot, "handoff", &["A2"]), "A2"),
        "CANDIDATE_CONFLICT"
    ));
}

#[test]
fn unconfirmed_revoked_and_forged_sources_cannot_pass() {
    let mut snapshot = fixture();
    let acknowledged = snapshot.review["acknowledgements"].as_array_mut().unwrap();
    let mut revoked = acknowledged[1].clone();
    revoked["decision"] = json!("revoked");
    revoked["reviewed_at"] = json!("2026-12-29T01:06:00Z");
    acknowledged.push(revoked);
    let unknown = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(unknown["verdict"], "unknown");
    assert!(has_reason(item(&unknown, "A2"), "EVIDENCE_UNCONFIRMED"));
    let mut forged = run("search-cli", "cli", A2, "passed");
    forged["source"] = json!("platform");
    delivery(&mut snapshot, "A2", A2, vec![forged]);
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "unknown");
}

#[test]
fn unknown_observations_survive_a_stronger_blocking_verdict() {
    let mut snapshot = fixture();
    let facts = snapshot.facts.get_mut("A2").unwrap();
    facts.worktree = Worktree::Dirty;
    facts.relation = Relation::Offline;
    let unknown = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(unknown["verdict"], "blocked");
    assert_eq!(unknown["complete"], false);
    let row = item(&unknown, "A2");
    assert!(has_reason(row, "REMOTE_OFFLINE"));
    assert!(has_reason(row, "UNDELIVERED_CHANGES"));
    let facts = snapshot.facts.get_mut("A2").unwrap();
    facts.worktree = Worktree::Clean;
    facts.relation = Relation::Equal;
    facts.issues.push("OBSERVATION_CHANGED".into());
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "unknown");
}

#[test]
fn empty_required_scope_and_optional_dependencies() {
    let mut snapshot = fixture();
    for item in &mut snapshot.batch.items {
        item.required = false;
    }
    let optional = report(&snapshot, "combine", &[]);
    assert_eq!(optional["verdict"], "blocked");
    assert_eq!(optional["counts"]["required"], 0);
    assert_eq!(optional["counts"]["optional"], 5);
    assert!(has_reason(&optional, "EMPTY_REQUIRED_SCOPE"));
    snapshot.batch.items[1].required = true;
    let depends = report(&snapshot, "combine", &["A2"]);
    assert_eq!(depends["counts"]["required"], 2);
    assert_eq!(item(&depends, "A1")["required"], true);
    snapshot.batch.items.clear();
    assert!(has_reason(
        &report(&snapshot, "combine", &[]),
        "EMPTY_REQUIRED_SCOPE"
    ));
}

#[test]
fn stage_cycles_and_dangling_references_are_local_to_their_scope() {
    let mut snapshot = fixture();
    snapshot.batch.items[1].dependencies[0].requires = "combine".into();
    snapshot.batch.items[0].dependencies.push(Dependency {
        item: "A2".into(),
        at: "combine".into(),
        requires: "combine".into(),
    });
    let cyclic = report(&snapshot, "combine", &["A2"]);
    assert_eq!(cyclic["verdict"], "blocked");
    assert!(has_reason(item(&cyclic, "A1"), "DEPENDENCY_CYCLE"));
    assert!(has_reason(item(&cyclic, "A2"), "DEPENDENCY_CYCLE"));
    assert_eq!(item(&cyclic, "A2")["handoff_verdict"], "ready");
    assert_eq!(report(&snapshot, "combine", &["B2"])["verdict"], "ready");
    snapshot.batch.items[1].dependencies[0].item = "missing-item".into();
    let dangling = report(&snapshot, "combine", &["A2"]);
    assert!(has_reason(item(&dangling, "A2"), "DEPENDENCY_MISSING"));
}

#[test]
fn replacement_preserves_the_gate_and_cancellation_cannot_satisfy_a_dependency() {
    let mut snapshot = fixture();
    snapshot.batch.items[0].disposition = Some("replaced".into());
    snapshot.batch.items[0].reason = Some("Scope moved to documentation".into());
    snapshot.batch.items[0].replaced_by = Some("B2".into());
    snapshot.batch.items[3].required = false;
    let replaced = report(&snapshot, "combine", &["A2"]);
    assert_eq!(replaced["verdict"], "ready");
    assert_eq!(replaced["counts"]["required"], 2);
    assert_eq!(item(&replaced, "B2")["evaluated_stage"], "handoff");
    assert_eq!(item(&replaced, "A1")["disposition"], "replaced");
    snapshot.batch.items[3].disposition = Some("cancelled".into());
    let cancelled = report(&snapshot, "combine", &["A2"]);
    assert_eq!(cancelled["verdict"], "blocked");
    assert!(has_reason(item(&cancelled, "A1"), "DEPENDENCY_INACTIVE"));
}

#[test]
fn only_checks_bound_to_the_target_become_stale_when_it_moves() {
    let mut snapshot = fixture();
    let target = "2".repeat(40);
    snapshot.facts.get_mut("A2").unwrap().target_oid = Some(OLD.into());
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "ready");
    snapshot.batch.checks[1]
        .expected
        .insert("base_oid".into(), json!(target));
    let mut record = run("search-cli", "cli", A2, "passed");
    record["subject"]["base_oid"] = json!(target);
    delivery(&mut snapshot, "A2", A2, vec![record]);
    let moved = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(moved["verdict"], "stale");
    assert!(has_reason(item(&moved, "A2"), "BASE_CHANGED"));
    snapshot.facts.get_mut("A2").unwrap().target_oid = None;
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "unknown");
}

#[test]
fn local_only_deliveries_still_require_the_right_clean_worktree() {
    let mut snapshot = fixture();
    snapshot.batch.items[1].delivery = "local".into();
    snapshot.batch.items[1].require_remote_for_combine = true;
    let facts = snapshot.facts.get_mut("A2").unwrap();
    facts.relation = Relation::Offline;
    facts.local_oid = Some(A2.into());
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "unknown");
    snapshot.facts.get_mut("A2").unwrap().worktree = Worktree::Clean;
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "ready");
    snapshot.batch.items[1].dependencies.clear();
    assert_eq!(report(&snapshot, "combine", &["A2"])["verdict"], "unknown");
}

fn ironforge(snapshot: &mut Snapshot, item: &str, candidate: &str, task: &str) {
    let row = snapshot
        .batch
        .items
        .iter_mut()
        .find(|row| row.id == item)
        .unwrap();
    row.task_id = Some(task.to_string());
    let facts = snapshot.facts.get_mut(item).unwrap();
    facts.task = json!({"id": task, "branch": row.branch, "status": "done", "version": 3});
    facts.completion = json!({
        "task_id": task, "task_version": 3, "declared_status": "done",
        "observed_branch_head": candidate, "defined": null,
        "conditions": [{"id": "ci_passed_for_commit", "status": "unknown", "evidence": []}],
    });
    facts.dependencies = json!({"task_id": task, "graph_version": 0, "dependencies": [], "blocked_by": [],
        "status_source": "declared"});
}

fn pipeline(candidate: &str, status: &str) -> Value {
    json!({"pipeline_id": 4, "commit_sha": candidate, "verification": "verified_reference", "status": status})
}

#[test]
fn default_ci_not_required_but_current_failure_blocks() {
    let mut snapshot = fixture();
    ironforge(&mut snapshot, "A2", A2, "task-2");
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "ready");
    let facts = snapshot.facts.get_mut("A2").unwrap();
    facts.completion["conditions"][0]["status"] = json!("unsatisfied");
    facts.completion["conditions"][0]["evidence"] = json!([pipeline(A2, "failed")]);
    let failed = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(failed["verdict"], "blocked");
    assert!(has_reason(item(&failed, "A2"), "CI_FAILED"));
    snapshot.facts.get_mut("A2").unwrap().completion["conditions"][0]["evidence"] =
        json!([pipeline(OLD, "failed")]);
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "ready");
}

#[test]
fn platform_checks_bind_task_head_condition_and_pipeline() {
    let mut snapshot = fixture();
    ironforge(&mut snapshot, "A2", A2, "task-2");
    snapshot.batch.checks[1].kind = "platform".into();
    snapshot.batch.checks[1].accepts = vec!["platform".into()];
    snapshot.batch.checks[1]
        .expected
        .insert("selection".into(), json!("custom-ci"));
    snapshot.batch.checks[1]
        .expected
        .insert("pipeline_id".into(), json!(4));
    let facts = snapshot.facts.get_mut("A2").unwrap();
    facts.completion["defined"] = json!({
        "condition_set_version": 2,
        "conditions": [{"id": "custom-ci", "type": "ci_passed_for_commit", "params": {"commit_sha": A2},
            "status": "satisfied", "evidence": [pipeline(A2, "success")]}],
    });
    let current = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(current["verdict"], "ready");
    assert_eq!(item(&current, "A2")["checks"][0]["source"], "platform");
    snapshot.facts.get_mut("A2").unwrap().completion["defined"]["conditions"][0]["evidence"] =
        json!([pipeline(OLD, "success")]);
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "stale");
    snapshot.facts.get_mut("A2").unwrap().completion["task_version"] = json!(2);
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "unknown");
}

#[test]
fn platform_dependency_declarations_do_not_attest_to_handoff() {
    let mut snapshot = fixture();
    ironforge(&mut snapshot, "A2", A2, "task-2");
    ironforge(&mut snapshot, "C1", C1, "task-output");
    let dependency =
        json!({"task_id": "task-2", "depends_on_task_id": "task-output", "status": "done"});
    snapshot.facts.get_mut("A2").unwrap().dependencies["dependencies"] = json!([dependency]);
    let pending = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(pending["verdict"], "unknown");
    assert_eq!(pending["scope"]["added_dependencies"], json!(["C1"]));
    assert!(has_reason(item(&pending, "A2"), "DEPENDENCY_UNKNOWN"));
    let facts = snapshot.facts.get_mut("A2").unwrap();
    facts.dependencies["dependencies"][0]["depends_on_task_id"] = json!("unmapped");
    facts.dependencies["dependencies"][0]["status"] = json!("running");
    facts.dependencies["blocked_by"] = json!(["unmapped"]);
    let blocked = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(blocked["verdict"], "blocked");
    assert!(has_reason(
        item(&blocked, "A2"),
        "PLATFORM_DEPENDENCY_BLOCKED"
    ));
    assert!(has_reason(
        item(&blocked, "A2"),
        "PLATFORM_DEPENDENCY_UNMAPPED"
    ));
}

#[test]
fn checkout_ahead_of_delivered_commit_is_blocking_and_behind_is_only_a_warning() {
    let mut snapshot = fixture();
    let local = snapshot.facts.get_mut("A2").unwrap();
    local.worktree = Worktree::Clean;
    local.local_oid = Some(OLD.into());
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "unknown");

    snapshot.facts.get_mut("A2").unwrap().issues = vec!["LOCAL_HEAD_AHEAD".into()];
    let ahead = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(ahead["verdict"], "blocked");
    assert!(has_reason(item(&ahead, "A2"), "LOCAL_HEAD_AHEAD"));

    snapshot.facts.get_mut("A2").unwrap().issues = vec!["LOCAL_HEAD_BEHIND".into()];
    let behind = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(behind["verdict"], "ready");
    assert!(behind["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|warning| warning["code"] == "LOCAL_HEAD_BEHIND"));
}

#[test]
fn a_recorded_scope_conflict_invalidates_readiness_and_completeness() {
    let mut snapshot = fixture();
    snapshot
        .facts
        .get_mut("A2")
        .unwrap()
        .issues
        .push("SCOPE_CONFLICT".into());
    let conflict = report(&snapshot, "handoff", &["A2"]);
    assert_eq!(conflict["verdict"], "blocked");
    assert_eq!(conflict["scope"]["known"], false);
    assert_eq!(conflict["complete"], false);
    assert!(has_reason(&conflict, "SCOPE_CONFLICT"));
}

#[test]
fn passed_test_claims_still_need_execution_and_required_cases() {
    let mut snapshot = fixture();
    let mut record = run("search-cli", "cli", A2, "passed");
    record["details"]["passed"] = json!(0);
    delivery(&mut snapshot, "A2", A2, vec![record.clone()]);
    let zero = report(&snapshot, "handoff", &["A2"]);
    assert!(has_reason(item(&zero, "A2"), "CHECK_NOT_EXECUTED"));

    record["details"]["passed"] = json!(2);
    record["details"]["skipped"] = json!(1);
    record["details"]["covered_cases"] = json!(["one", "two"]);
    record["details"]["skipped_cases"] = json!(["two"]);
    snapshot.batch.checks[1]
        .expected
        .insert("required_cases".into(), json!(["one", "two"]));
    snapshot.batch.checks[1]
        .expected
        .insert("optional_cases".into(), json!(["two"]));
    delivery(&mut snapshot, "A2", A2, vec![record]);
    let skipped = report(&snapshot, "handoff", &["A2"]);
    assert!(has_reason(
        item(&skipped, "A2"),
        "CHECK_COVERAGE_INCOMPLETE"
    ));
}

#[test]
fn optional_item_uses_only_its_effective_required_stage() {
    let mut snapshot = fixture();
    snapshot.batch.items[0].required = false;
    snapshot.batch.items[0].delivery = "local".into();
    snapshot.batch.items[0].require_remote_for_combine = true;
    let combined = report(&snapshot, "combine", &[]);
    let prerequisite = item(&combined, "A1");
    assert_eq!(prerequisite["evaluated_stage"], "handoff");
    assert_eq!(prerequisite["required"], true);
    assert_eq!(prerequisite["verdict"], "ready");
    assert_eq!(item(&combined, "A2")["verdict"], "ready");

    snapshot.batch.items[0].required_checks.clear();
    let missing_policy = report(&snapshot, "combine", &["A2"]);
    assert!(has_reason(
        item(&missing_policy, "A1"),
        "CHECK_POLICY_MISSING"
    ));
    assert_eq!(missing_policy["verdict"], "blocked");
}

#[test]
fn passing_docs_and_builds_cannot_override_execution_facts() {
    let mut snapshot = fixture();
    for kind in ["docs", "build"] {
        snapshot.batch.checks[3].kind = kind.into();
        let mut record = run("manual-links", "cli", B2, "passed");
        record["details"] = json!({"selection":"manual-links","exit_code":0});
        delivery(&mut snapshot, "B2", B2, vec![record.clone()]);
        assert_eq!(report(&snapshot, "handoff", &["B2"])["verdict"], "ready");
        for (key, value, expected) in [
            ("exit_code", json!(1), "blocked"),
            ("failed", json!(2), "blocked"),
            ("worktree", json!("dirty"), "stale"),
            ("exit_code", json!("0"), "unknown"),
        ] {
            let mut invalid = record.clone();
            invalid["details"][key] = value;
            delivery(&mut snapshot, "B2", B2, vec![invalid]);
            assert_eq!(
                report(&snapshot, "handoff", &["B2"])["verdict"],
                expected,
                "{kind} / {key}"
            );
        }
    }
}

#[test]
fn case_lists_must_agree_with_test_counts_and_each_other() {
    let mut snapshot = fixture();
    let policy = &mut snapshot.batch.checks[1].expected;
    policy.insert("required_cases".into(), json!(["one", "two"]));
    policy.insert("optional_cases".into(), json!(["extra"]));
    let mut record = run("search-cli", "cli", A2, "passed");
    record["details"]["passed"] = json!(2);
    record["details"]["covered_cases"] = json!(["one", "two"]);
    record["details"]["skipped"] = json!(1);
    record["details"]["skipped_cases"] = json!(["extra"]);
    delivery(&mut snapshot, "A2", A2, vec![record.clone()]);
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "ready");
    for (field, value) in [
        ("passed", json!(1)),
        ("skipped", json!(0)),
        ("covered_cases", json!(["one", "two", "two"])),
        ("skipped_cases", json!(["extra", "extra"])),
    ] {
        let mut invalid = record.clone();
        invalid["details"][field] = value;
        delivery(&mut snapshot, "A2", A2, vec![invalid]);
        assert_eq!(
            report(&snapshot, "handoff", &["A2"])["verdict"],
            "blocked",
            "{field}"
        );
    }
    record["details"]["passed"] = json!(3);
    record["details"]["covered_cases"] = json!(["one", "two", "extra"]);
    delivery(&mut snapshot, "A2", A2, vec![record]);
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "blocked");
}

#[test]
fn linked_smaller_retest_does_not_replace_an_unnamed_suite_failure() {
    let mut snapshot = fixture();
    let mut failed = run("search-cli", "cli", A2, "failed");
    failed["details"]["failed"] = json!(1);
    let mut retry = run("search-cli", "cli", A2, "passed");
    retry["id"] = json!("retry");
    retry["supersedes"] = failed["id"].clone();
    retry["observed_at"] = json!("2026-12-29T01:02:00Z");
    retry["details"]["passed"] = json!(1);
    delivery(&mut snapshot, "A2", A2, vec![failed.clone(), retry.clone()]);
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "blocked");
    retry["details"]["passed"] = json!(6);
    delivery(&mut snapshot, "A2", A2, vec![failed, retry]);
    assert_eq!(report(&snapshot, "handoff", &["A2"])["verdict"], "ready");
}
