use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use serde_json::{json, Value};

use super::super::checks::review::RunEvidence;
use super::super::{Check, Facts, Item};
use super::platform::Platform;
use super::{digest, field, identifier, oid, same_oid, timestamp, Decision, Review, Verdict};

pub(super) struct CheckResult {
    pub decision: Decision,
    pub report: Value,
}

impl CheckResult {
    pub fn missing(id: &str, verdict: Verdict, code: &str) -> Self {
        let mut decision = Decision::default();
        decision.add(verdict, json!({"code": code, "check_id": id}));
        Self::new(id, decision, None, None, Vec::new())
    }

    pub fn new(
        id: &str,
        decision: Decision,
        source: Option<&str>,
        evidence_id: Option<&str>,
        observations: Vec<Value>,
    ) -> Self {
        let report = json!({
            "id": id, "verdict": decision.verdict.name(), "source": source,
            "evidence_id": evidence_id, "observations": observations,
        });
        Self { decision, report }
    }
}

struct Run<'a> {
    record: &'a Value,
    decision: Decision,
    id: Option<&'a str>,
    subject_oid: Option<&'a str>,
    time: Option<SystemTime>,
    source: Option<&'static str>,
    applicable: bool,
}

impl Run<'_> {
    fn observation(&self) -> Value {
        json!({
            "evidence_id": self.id, "source": self.source,
            "declared_source": field(self.record, "source").filter(|source| matches!(*source,
                "agent_report" | "local_review" | "manual" | "platform")),
            "outcome": field(self.record, "outcome").filter(|outcome| matches!(*outcome,
                "passed" | "failed" | "running" | "cancelled" | "skipped" | "unknown")),
            "evidence_oid": self.subject_oid, "verdict": self.decision.verdict.name(),
            "reasons": self.decision.reasons,
        })
    }
}

pub(super) fn evaluate(
    check: &Check,
    item: &Item,
    facts: &Facts,
    candidate: Option<&str>,
    review: &Review<'_>,
    accepted_delivery: bool,
    platform: &Platform<'_>,
) -> CheckResult {
    if check.kind == "platform" {
        return platform.check(check);
    }
    if accepted_delivery {
        match facts.run_evidence.get(&check.id) {
            Some(RunEvidence::Unknown) => {
                return CheckResult::missing(
                    &check.id,
                    Verdict::Unknown,
                    "RUN_RECORD_UNVERIFIABLE",
                );
            }
            Some(RunEvidence::Failed(ids)) => {
                let mut decision = Decision::default();
                decision.add(
                    Verdict::Blocked,
                    json!({
                        "code": "DELIVERY_RUN_FAILED", "check_id": check.id, "run_ids": ids,
                    }),
                );
                return CheckResult::new(&check.id, decision, None, None, Vec::new());
            }
            None => {}
        }
    }
    if !matches!(check.kind.as_str(), "test" | "docs" | "build" | "manual")
        || check
            .expected
            .get("selection")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        return CheckResult::missing(&check.id, Verdict::Blocked, "CHECK_POLICY_INVALID");
    }
    if !accepted_delivery {
        return CheckResult::missing(&check.id, Verdict::Unknown, "EVIDENCE_UNAVAILABLE");
    }
    let evidence = facts.delivery["evidence"]
        .as_array()
        .expect("validated delivery evidence");
    let mut ids = BTreeMap::new();
    for record in evidence {
        if let Some(id) = field(record, "id") {
            *ids.entry(id).or_insert(0usize) += 1;
        }
    }
    let acknowledgements = review.value["acknowledgements"]
        .as_array()
        .expect("validated review");
    let mut runs = Vec::new();
    for record in evidence {
        if field(record, "check_id") == Some(&check.id) {
            let id = field(record, "id").filter(|id| identifier(id));
            let source = id.and_then(|id| {
                let approved = approved(
                    record,
                    id,
                    check,
                    item,
                    facts,
                    acknowledgements,
                    review.observed_at,
                );
                approved.and_then(|source| {
                    check
                        .accepts
                        .iter()
                        .any(|accepted| accepted == source)
                        .then_some(source)
                })
            });
            let mut run = evaluate_run(record, check, item, facts, candidate, id, source);
            if id.is_none_or(|id| ids.get(id) != Some(&1)) {
                run.decision.add(
                    Verdict::Unknown,
                    json!({"code": "EVIDENCE_ID_CONFLICT", "check_id": check.id}),
                );
                run.source = None;
            }
            runs.push(run);
        }
    }
    if runs.is_empty() {
        return CheckResult::missing(&check.id, Verdict::Unknown, "EVIDENCE_MISSING");
    }

    let mut effective = Vec::new();
    let has_current = runs.iter().any(|run| run.applicable);
    for run in &runs {
        if (has_current && !run.applicable && run.decision.verdict == Verdict::Stale)
            || runs
                .iter()
                .any(|replacement| supersedes(check, replacement, run))
        {
            continue;
        }
        effective.push(run);
    }
    let mut decision = Decision::default();
    for run in &effective {
        decision.extend(&run.decision);
    }
    if effective
        .iter()
        .any(|run| run.decision.verdict == Verdict::Ready)
        && effective
            .iter()
            .any(|run| run.decision.verdict == Verdict::Blocked)
    {
        decision.add(
            Verdict::Blocked,
            json!({"code": "EVIDENCE_CONFLICT", "check_id": check.id}),
        );
    }
    let primary = effective
        .iter()
        .copied()
        .max_by_key(|run| (run.decision.verdict, run.time));
    CheckResult::new(
        &check.id,
        decision,
        primary.and_then(|run| run.source),
        primary.and_then(|run| run.id),
        runs.iter().map(Run::observation).collect(),
    )
}

fn approved(
    record: &Value,
    evidence_id: &str,
    check: &Check,
    item: &Item,
    facts: &Facts,
    acknowledgements: &[Value],
    observed_at: SystemTime,
) -> Option<&'static str> {
    let expected_digest = facts.digest.as_deref().and_then(digest)?;
    let observed = timestamp(field(record, "observed_at")?)?;
    let mut newest = None;
    let mut accepted = false;
    for ack in acknowledgements {
        if field(ack, "item_id") != Some(&item.id)
            || field(ack, "attempt_id") != field(&facts.delivery, "attempt_id")
            || field(ack, "evidence_id") != Some(evidence_id)
            || field(ack, "check_id") != Some(&check.id)
            || !field(ack, "delivery_digest")
                .and_then(digest)
                .is_some_and(|value| value.eq_ignore_ascii_case(expected_digest))
        {
            continue;
        }
        let reviewed = timestamp(field(ack, "reviewed_at")?)?;
        if reviewed < observed
            || reviewed > observed_at
            || field(ack, "reviewer").is_none_or(|name| name.trim().is_empty())
        {
            return None;
        }
        let decision = match field(ack, "decision") {
            Some("accepted")
                if field(ack, "basis").is_some_and(|basis| !basis.trim().is_empty()) =>
            {
                true
            }
            Some("revoked" | "rejected") => false,
            _ => return None,
        };
        if newest.is_none_or(|time| reviewed > time) {
            newest = Some(reviewed);
            accepted = decision;
        } else if newest == Some(reviewed) {
            accepted &= decision;
        }
    }
    if !accepted {
        return None;
    }
    match (check.kind.as_str(), field(record, "source")) {
        ("manual", Some("manual")) => Some("manual"),
        ("manual", _) => None,
        (_, Some("agent_report" | "local_review")) => Some("local_review"),
        _ => None,
    }
}

fn evaluate_run<'a>(
    record: &'a Value,
    check: &Check,
    item: &Item,
    facts: &Facts,
    candidate: Option<&str>,
    id: Option<&'a str>,
    source: Option<&'static str>,
) -> Run<'a> {
    let subject = &record["subject"];
    let details = &record["details"];
    let time = field(record, "observed_at").and_then(timestamp);
    let subject_oid = field(subject, "oid").filter(|value| oid(value));
    let mut decision = Decision::default();
    let reason = |code| json!({"code": code, "check_id": check.id, "evidence_id": id});
    if !subject.is_object() || !details.is_object() || time.is_none() {
        decision.add(Verdict::Unknown, reason("EVIDENCE_INVALID"));
    }
    match (field(subject, "repo"), subject_oid, candidate) {
        (Some(repo), Some(observed), Some(candidate)) if repo == item.repo => {
            if !same_oid(observed, candidate) {
                decision.add(
                    Verdict::Stale,
                    json!({
                        "code": "EVIDENCE_OUTDATED", "check_id": check.id, "evidence_oid": observed,
                    }),
                );
            }
        }
        (Some(_), Some(_), Some(_)) => {
            decision.add(Verdict::Stale, reason("EVIDENCE_OUTDATED"));
        }
        _ => decision.add(Verdict::Unknown, reason("EVIDENCE_SUBJECT_UNKNOWN")),
    }

    for (key, expected) in &check.expected {
        if matches!(key.as_str(), "required_cases" | "optional_cases") {
            continue;
        }
        let actual = match (subject.get(key), details.get(key)) {
            (Some(left), Some(right)) if left != right => {
                decision.add(Verdict::Unknown, reason("EVIDENCE_INPUT_CONFLICT"));
                continue;
            }
            (left, right) => left.or(right).filter(|value| !value.is_null()),
        };
        match actual {
            None => decision.add(Verdict::Unknown, reason("EVIDENCE_INPUT_UNKNOWN")),
            Some(actual) if actual != expected => {
                decision.add(Verdict::Stale, reason("EVIDENCE_OUTDATED"))
            }
            Some(_) => {}
        }
        if matches!(key.as_str(), "base_oid" | "target_oid") {
            match (
                actual.and_then(Value::as_str),
                facts.target_oid.as_deref().filter(|value| oid(value)),
            ) {
                (Some(actual), Some(observed)) if same_oid(actual, observed) => {}
                (Some(actual), Some(_)) if oid(actual) => {
                    decision.add(Verdict::Stale, reason("BASE_CHANGED"))
                }
                _ => decision.add(Verdict::Unknown, reason("TARGET_UNAVAILABLE")),
            }
        }
    }
    let applicable = decision.verdict == Verdict::Ready;
    if source.is_none() {
        decision.add(Verdict::Unknown, reason("EVIDENCE_UNCONFIRMED"));
    }
    let (verdict, code) = match field(record, "outcome") {
        Some("running" | "unknown") | None => (Verdict::Unknown, "RESULT_UNKNOWN"),
        Some("failed") => (Verdict::Blocked, "CHECK_FAILED"),
        Some("cancelled") => (Verdict::Blocked, "CHECK_CANCELLED"),
        Some("skipped") => (Verdict::Blocked, "CHECK_SKIPPED"),
        Some("passed") => passed_result(check, details),
        Some(_) => (Verdict::Unknown, "RESULT_UNKNOWN"),
    };
    if !matches!(verdict, Verdict::Ready | Verdict::Blocked)
        || (verdict == Verdict::Blocked && applicable && source.is_some())
    {
        decision.add(verdict, reason(code));
    }
    Run {
        record,
        decision,
        id,
        subject_oid,
        time,
        source,
        applicable,
    }
}

fn cases(value: &Value) -> Option<BTreeSet<&str>> {
    value.as_array()?.iter().map(Value::as_str).collect()
}

// Documentation and build checks do not require test counts. If the record
// does include execution facts, they must agree with the claimed success.
fn passed_result(check: &Check, details: &Value) -> (Verdict, &'static str) {
    if check.kind == "manual" {
        return (Verdict::Ready, "");
    }
    if details["failed"].as_u64().is_some_and(|failed| failed > 0)
        || details["exit_code"].as_i64().is_some_and(|code| code != 0)
    {
        return (Verdict::Blocked, "CHECK_FAILED");
    }
    if details.get("exit_code").is_some_and(|v| !v.is_i64())
        || details.get("failed").is_some_and(|v| !v.is_u64())
    {
        return (Verdict::Unknown, "RESULT_UNKNOWN");
    }
    match field(details, "worktree") {
        Some("dirty") => return (Verdict::Stale, "EVIDENCE_WORKTREE_DIRTY"),
        Some("clean") => {}
        _ if check.kind == "test" || details.get("worktree").is_some() => {
            return (Verdict::Unknown, "RESULT_UNKNOWN");
        }
        _ => {}
    }
    if check.kind != "test" {
        return (Verdict::Ready, "");
    }
    if details["passed"] == 0 || details["compile_only"] == true {
        return (Verdict::Blocked, "CHECK_NOT_EXECUTED");
    }
    let (Some(passed), Some(skipped), Some(0), Some(0)) = (
        details["passed"].as_u64(),
        details["skipped"].as_u64(),
        details["failed"].as_u64(),
        details["exit_code"].as_i64(),
    ) else {
        return (Verdict::Unknown, "RESULT_UNKNOWN");
    };
    if details.get("compile_only").is_some_and(|v| !v.is_boolean()) {
        return (Verdict::Unknown, "RESULT_UNKNOWN");
    }
    match validate_coverage(check, details, passed, skipped) {
        Ok(()) => (Verdict::Ready, ""),
        Err(code) => (Verdict::Blocked, code),
    }
}

fn case_names(value: Option<&Value>) -> Option<BTreeSet<&str>> {
    let Some(value) = value else {
        return Some(BTreeSet::new());
    };
    let names = cases(value)?;
    (names.len() == value.as_array()?.len() && names.iter().all(|name| !name.trim().is_empty()))
        .then_some(names)
}

fn validate_coverage(
    check: &Check,
    details: &Value,
    passed: u64,
    skipped: u64,
) -> Result<(), &'static str> {
    const INVALID: &str = "CHECK_POLICY_INVALID";
    const INCOMPLETE: &str = "CHECK_COVERAGE_INCOMPLETE";
    let required = case_names(check.expected.get("required_cases")).ok_or(INVALID)?;
    let optional = case_names(check.expected.get("optional_cases")).ok_or(INVALID)?;
    let covered = case_names(details.get("covered_cases")).ok_or(INCOMPLETE)?;
    let omitted = case_names(details.get("skipped_cases")).ok_or(INCOMPLETE)?;
    if covered.len() as u64 > passed
        || omitted.len() as u64 != skipped
        || !required.is_subset(&covered)
        || !omitted.is_subset(&optional)
        || !omitted.is_disjoint(&covered)
    {
        return Err(INCOMPLETE);
    }
    Ok(())
}

fn supersedes(check: &Check, new: &Run<'_>, old: &Run<'_>) -> bool {
    if new.decision.verdict != Verdict::Ready
        || !old.applicable
        || old.decision.verdict == Verdict::Ready
        || !new.time.zip(old.time).is_some_and(|(new, old)| new > old)
        || new.record["subject"] != old.record["subject"]
    {
        return false;
    }
    let Some(id) = old.id else {
        return false;
    };
    let links = &new.record["supersedes"];
    if links.as_str() != Some(id) && !cases(links).is_some_and(|ids| ids.contains(id)) {
        return false;
    }
    let old_details = &old.record["details"];
    let new_details = &new.record["details"];
    // Named cases can be a partial list. Even with the same selection, a
    // narrower passing run cannot account for all previously executed cases.
    if check.kind == "test" {
        let executed = old_details["passed"]
            .as_u64()
            .unwrap_or(0)
            .saturating_add(old_details["failed"].as_u64().unwrap_or(0));
        if new_details["passed"]
            .as_u64()
            .is_none_or(|passed| passed < executed)
        {
            return false;
        }
    }
    let coverage = &old_details["covered_cases"];
    if !coverage.is_null() {
        let Some(old_cases) = cases(coverage) else {
            return false;
        };
        if cases(&new_details["covered_cases"])
            .is_none_or(|new_cases| !old_cases.is_subset(&new_cases))
        {
            return false;
        }
    }
    // An explicit selection always remains binding, even when no individual
    // cases were listed for the failed attempt.
    old_details["selection"] == new_details["selection"]
}
