//! Evaluate a read-only observation against the selected batch policy.

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use serde_json::{json, Value};

use super::{Batch, Facts, Item, Relation, Repo, Snapshot, Worktree};
use crate::error::AppError;

mod evidence;
mod graph;
mod platform;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Verdict {
    #[default]
    Ready,
    Unknown,
    Stale,
    Blocked,
}

impl Verdict {
    fn name(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Unknown => "unknown",
            Self::Stale => "stale",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Clone, Default)]
struct Decision {
    verdict: Verdict,
    incomplete: bool,
    reasons: Vec<Value>,
}

impl Decision {
    fn add(&mut self, verdict: Verdict, reason: Value) {
        self.verdict = self.verdict.max(verdict);
        self.incomplete |= verdict == Verdict::Unknown;
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
    }

    fn code(&mut self, verdict: Verdict, code: &str) {
        self.add(verdict, json!({"code": code}));
    }

    fn extend(&mut self, other: &Self) {
        self.verdict = self.verdict.max(other.verdict);
        self.incomplete |= other.incomplete;
        for reason in &other.reasons {
            if !self.reasons.contains(reason) {
                self.reasons.push(reason.clone());
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Handoff,
    Combine,
}

impl Stage {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "handoff" => Some(Self::Handoff),
            "combine" => Some(Self::Combine),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Handoff => "handoff",
            Self::Combine => "combine",
        }
    }
}

fn field<'a>(record: &'a Value, name: &str) -> Option<&'a str> {
    record.get(name)?.as_str()
}

fn identifier(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 128
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

fn oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text.bytes().all(|byte| byte.is_ascii_hexdigit())
        && text.bytes().any(|byte| byte != b'0')
}

fn same_oid(left: &str, right: &str) -> bool {
    oid(left) && oid(right) && left.eq_ignore_ascii_case(right)
}

fn digest(text: &str) -> Option<&str> {
    let hex = text.strip_prefix("sha256:").unwrap_or(text);
    (hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(hex)
}

fn timestamp(text: &str) -> Option<SystemTime> {
    let rest = text.get(19..)?;
    if text.as_bytes().get(10) != Some(&b'T')
        || (!rest.ends_with(['Z', 'z']) && !rest.contains(['+', '-']))
    {
        return None;
    }
    crate::time::parse_rfc3339(text)
}

fn valid_revision(record: &Value, batch: &Batch) -> bool {
    record["revision"]
        .as_u64()
        .is_some_and(|revision| (1..=batch.revision).contains(&revision))
}

fn disposition(item: &Item) -> &str {
    item.disposition.as_deref().unwrap_or("active")
}

pub fn evaluate(
    snapshot: &Snapshot,
    command: &str,
    stage: &str,
    selected: &[String],
    observed_at: &str,
) -> Result<Value, AppError> {
    let stage = Stage::parse(stage).ok_or_else(|| AppError::Usage("invalid batch stage".into()))?;
    let batch = &snapshot.batch;
    let indexes: BTreeMap<_, _> = batch
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| (item.id.as_str(), index))
        .collect();
    let explicit: BTreeSet<_> = selected
        .iter()
        .map(|id| {
            if id.trim().is_empty() {
                return Err(AppError::Usage("empty batch item selection".into()));
            }
            indexes
                .get(id.as_str())
                .copied()
                .ok_or_else(|| AppError::NotFound("batch item was not found".into()))
        })
        .collect::<Result<_, _>>()?;
    let requested: BTreeSet<_> = if selected.is_empty() {
        (0..batch.items.len()).collect()
    } else {
        explicit
    };
    let repos: BTreeMap<_, _> = batch
        .repos
        .iter()
        .map(|repo| (repo.id.as_str(), repo))
        .collect();
    let observed = timestamp(observed_at)
        .ok_or_else(|| AppError::Usage("invalid batch observation time".into()))?;
    let review = Review::new(&snapshot.review, batch, observed);
    let fallback = Facts::default();
    let facts: Vec<_> = batch
        .items
        .iter()
        .map(|item| snapshot.facts.get(&item.id).unwrap_or(&fallback))
        .collect();
    let selected_candidates: Vec<_> = batch
        .items
        .iter()
        .map(|item| review.selection(&item.id))
        .collect();
    let mut branches = BTreeMap::<_, Vec<_>>::new();
    for (index, item) in batch.items.iter().enumerate() {
        if disposition(item) == "active" {
            branches
                .entry((&item.repo, &item.branch))
                .or_default()
                .push(index);
        }
    }

    let mut warnings = Vec::new();
    let mut evaluations = Vec::new();
    for (index, item) in batch.items.iter().enumerate() {
        let repo = repos.get(item.repo.as_str()).copied();
        let current = facts[index];
        let peer_candidates = branches
            .get(&(&item.repo, &item.branch))
            .into_iter()
            .flatten()
            .filter(|&&peer| peer != index)
            .map(|&peer| {
                selected_candidates[peer]
                    .ok()
                    .flatten()
                    .and_then(|v| field(v, "candidate_oid"))
            });
        let mut evaluation = Own::new(
            item,
            repo,
            batch,
            current,
            &review,
            selected_candidates[index],
        );
        if let Some(candidate) = evaluation.candidate {
            for peer in peer_candidates {
                match peer {
                    Some(peer) if same_oid(peer, candidate) => {}
                    Some(_) => evaluation
                        .handoff
                        .code(Verdict::Blocked, "CANDIDATE_CONFLICT"),
                    None => evaluation
                        .handoff
                        .code(Verdict::Unknown, "SHARED_CANDIDATE_UNCONFIRMED"),
                }
            }
        }
        evaluations.push(evaluation);
    }

    let graph = graph::Graph::new(batch, &indexes, &evaluations);
    let report_scope = graph.scope(&requested, stage);
    let results = graph.resolve(&report_scope, &evaluations);
    let mut items = Vec::new();
    let mut required = 0;
    let mut located = 0;
    let mut complete_count = 0;
    let mut ready = 0;
    let mut blocked = 0;
    let mut stale = 0;
    let mut unknown = 0;
    let mut optional = 0;
    let mut unresolved_replacements = Vec::new();
    let mut scope_conflict = false;
    let mut overall = Verdict::Ready;
    for (index, item) in batch.items.iter().enumerate() {
        let Some(evaluated_stage) = report_scope.stage(index) else {
            continue;
        };
        let own = &evaluations[index];
        let result = results.get(index, evaluated_stage);
        let decision = &result.decision;
        let is_required = report_scope.required(index) && disposition(item) == "active";
        if is_required {
            scope_conflict |= facts[index]
                .issues
                .iter()
                .any(|issue| issue == "SCOPE_CONFLICT");
            required += 1;
            located += usize::from(own.located);
            complete_count += usize::from(!decision.incomplete);
            overall = overall.max(decision.verdict);
            match decision.verdict {
                Verdict::Ready => ready += 1,
                Verdict::Blocked => blocked += 1,
                Verdict::Stale => stale += 1,
                Verdict::Unknown => unknown += 1,
            }
        } else if disposition(item) == "active" {
            optional += 1;
        } else if disposition(item) == "replaced"
            && report_scope.required(index)
            && result
                .dependencies
                .iter()
                .any(|entry| entry["verdict"] != "ready")
        {
            overall = overall.max(decision.verdict);
            if decision.reasons.iter().any(|reason| {
                matches!(
                    field(reason, "code"),
                    Some("DEPENDENCY_CYCLE" | "DEPENDENCY_MISSING" | "DEPENDENCY_INACTIVE")
                )
            }) {
                unresolved_replacements.push(&item.id);
            }
        }
        for warning in &own.warnings {
            let warning = json!({"code": warning, "item": item.id});
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
        let handoff = results.get(index, Stage::Handoff);
        items.push(json!({
            "id": item.id, "group": item.group, "repo": item.repo,
            "owner": item.owner.as_deref().filter(|owner| identifier(owner)),
            "disposition": disposition(item), "replaced_by": item.replaced_by,
            "task_id": item.task_id, "declared_status": own.declared_status,
            "evaluated_stage": evaluated_stage.name(), "required": is_required,
            "located": own.located, "complete": !decision.incomplete,
            "own_verdict": result.own.name(), "handoff_verdict": handoff.decision.verdict.name(),
            "verdict": decision.verdict.name(), "candidate_oid": own.candidate,
            "local_oid": facts[index].local_oid.as_deref().filter(|value| oid(value)),
            "remote_oid": facts[index].remote_oid.as_deref().filter(|value| oid(value)),
            "target_oid": facts[index].target_oid.as_deref().filter(|value| oid(value)),
            "checks": own.checks, "platform": own.platform.report,
            "dependencies": result.dependencies, "root_causes": result.roots,
            "reasons": decision.reasons,
            "next_action": next_action(decision),
        }));
    }
    let mut reasons = Vec::new();
    for item in &unresolved_replacements {
        reasons.push(json!({"code": "REPLACEMENT_UNRESOLVED", "item": item}));
    }
    if scope_conflict {
        reasons.push(json!({"code": "SCOPE_CONFLICT"}));
    }
    let known = !batch.items.is_empty() && unresolved_replacements.is_empty() && !scope_conflict;
    if required == 0 {
        reasons.push(json!({"code": "EMPTY_REQUIRED_SCOPE"}));
        overall = Verdict::Blocked;
    }
    let complete = known && required > 0 && complete_count == required;
    Ok(json!({
        "schema": "ifg.collab.report/1", "command": command, "observed_at": observed_at,
        "batch_id": batch.batch_id, "revision": batch.revision, "stage": stage.name(),
        "scope": {
            "kind": if selected.is_empty() { "batch" } else { "subset" }, "known": known,
            "selected": batch.items.iter().enumerate().filter(|(index, _)| requested.contains(index))
                .map(|(_, item)| &item.id).collect::<Vec<_>>(),
            "added_dependencies": batch.items.iter().enumerate()
                .filter(|(index, _)| !requested.contains(index) && report_scope.stage(*index).is_some())
                .map(|(_, item)| &item.id).collect::<Vec<_>>(),
        },
        "complete": complete, "verdict": overall.name(),
        "counts": {"required": required, "located": located, "complete": complete_count,
            "ready": ready, "blocked": blocked, "stale": stale, "unknown": unknown, "optional": optional},
        "reasons": reasons, "warnings": warnings, "items": items,
    }))
}

fn next_action(decision: &Decision) -> Option<&'static str> {
    let reason = decision.reasons.first()?;
    Some(match field(reason, "code")? {
        "LOCAL_AHEAD" | "REMOTE_MISSING" => "review_push",
        "PLATFORM_BINDING_PENDING" | "PLATFORM_PUBLICATION_INCOMPLETE" => "publish_dispatch",
        "REMOTE_MISSING_AT_TARGET" => "review_delivery",
        "NOT_DELIVERED" | "DELIVERY_MISSING" | "CANDIDATE_CONFLICT" => "select_candidate",
        "DEPENDENCY_BLOCKED" | "DEPENDENCY_UNKNOWN" | "DEPENDENCY_STALE" => "await_dependency",
        "EVIDENCE_OUTDATED"
        | "BASE_CHANGED"
        | "CANDIDATE_MOVED"
        | "CHECK_FAILED"
        | "DELIVERY_RUN_FAILED" => "recheck_scope",
        "UNDELIVERED_CHANGES"
        | "WORKTREE_UNAVAILABLE"
        | "WORKTREE_WRONG_BRANCH"
        | "LOCAL_HEAD_AHEAD"
        | "LOCAL_HEAD_DIVERGED"
        | "LOCAL_HEAD_HISTORY_INCOMPLETE" => "review_worktree",
        _ => "locate_result",
    })
}

struct Review<'a> {
    value: &'a Value,
    selections: BTreeMap<&'a str, Vec<&'a Value>>,
    valid: bool,
    observed_at: SystemTime,
}

impl<'a> Review<'a> {
    fn new(value: &'a Value, batch: &Batch, observed_at: SystemTime) -> Self {
        let valid = field(value, "schema") == Some("ifg.collab.review/1")
            && field(value, "batch_id") == Some(batch.batch_id.as_str())
            && valid_revision(value, batch)
            && value["selections"].is_array()
            && value["acknowledgements"].is_array();
        let mut selections = BTreeMap::<_, Vec<_>>::new();
        if valid {
            for selection in value["selections"].as_array().into_iter().flatten() {
                if let Some(id) = field(selection, "item_id") {
                    selections.entry(id).or_default().push(selection);
                }
            }
        }
        Self {
            value,
            selections,
            valid,
            observed_at,
        }
    }

    fn selection(&self, id: &str) -> Result<Option<&'a Value>, &'static str> {
        if !self.value.is_null() && !self.valid {
            return Err("REVIEW_INVALID");
        }
        match self.selections.get(id).map(Vec::as_slice) {
            None => Ok(None),
            Some([selection])
                if field(selection, "attempt_id").is_some_and(identifier)
                    && field(selection, "candidate_oid").is_some_and(oid)
                    && field(selection, "delivery_digest")
                        .and_then(digest)
                        .is_some() =>
            {
                Ok(Some(selection))
            }
            _ => Err("CANDIDATE_CONFLICT"),
        }
    }
}

#[derive(Default)]
struct Own<'a> {
    handoff: Decision,
    combine: Decision,
    located: bool,
    candidate: Option<&'a str>,
    declared_status: Option<&'a str>,
    checks: Vec<Value>,
    warnings: Vec<&'static str>,
    platform: platform::Platform<'a>,
}

impl<'a> Own<'a> {
    fn new(
        item: &Item,
        repo: Option<&Repo>,
        batch: &Batch,
        facts: &'a Facts,
        review: &Review<'a>,
        selection: Result<Option<&'a Value>, &'static str>,
    ) -> Self {
        let mut own = Self::default();
        if disposition(item) != "active" {
            return own;
        }
        let Some(repo) = repo else {
            own.handoff.code(Verdict::Blocked, "REPO_UNKNOWN");
            return own;
        };
        own.candidate = selection
            .ok()
            .flatten()
            .and_then(|record| field(record, "candidate_oid"));
        own.located = facts.local_oid.as_deref().is_some_and(oid)
            || facts.remote_oid.as_deref().is_some_and(oid);
        for issue in &facts.issues {
            match issue.as_str() {
                "DELIVERY_MISSING" => own.handoff.code(Verdict::Blocked, issue),
                "TARGET_UNAVAILABLE" => own.warnings.push("TARGET_UNAVAILABLE"),
                "LOCAL_HEAD_BEHIND" => own.warnings.push("LOCAL_HEAD_BEHIND"),
                "LOCAL_HEAD_AHEAD" | "LOCAL_HEAD_DIVERGED" => own.handoff.code(
                    if item.delivery == "remote" {
                        Verdict::Blocked
                    } else {
                        Verdict::Stale
                    },
                    issue,
                ),
                "SCOPE_CONFLICT" => {
                    own.handoff.code(Verdict::Blocked, issue);
                    own.handoff.incomplete = true;
                }
                _ if identifier(issue) => own.handoff.code(Verdict::Unknown, issue),
                _ => own
                    .handoff
                    .code(Verdict::Unknown, "OBSERVATION_UNAVAILABLE"),
            }
        }
        let accepted_delivery = match selection {
            Err(code) => {
                own.handoff.code(
                    if code == "REVIEW_INVALID" {
                        Verdict::Unknown
                    } else {
                        Verdict::Blocked
                    },
                    code,
                );
                false
            }
            Ok(None) => {
                own.handoff.code(Verdict::Blocked, "NOT_DELIVERED");
                false
            }
            Ok(Some(selection)) => own.delivery_matches(item, batch, facts, review, selection),
        };
        own.declared_status = accepted_delivery
            .then(|| field(&facts.delivery, "declared_status"))
            .flatten()
            .filter(|status| identifier(status));
        own.platform = platform::Platform::observe(item, facts, own.candidate);
        own.located |= own.platform.located;
        if own.declared_status.is_none() {
            own.declared_status = own.platform.declared_status;
        }
        own.handoff.extend(&own.platform.decision);
        if let Some(warning) = own.platform.warning {
            own.warnings.push(warning);
        }
        if let Some(code) = facts.publication_issue {
            own.combine.code(
                if code == "PLATFORM_BINDING_PENDING" {
                    Verdict::Blocked
                } else {
                    Verdict::Unknown
                },
                code,
            );
        } else if accepted_delivery
            && item.required
            && repo.kind == "ironforge"
            && batch.platform_binding == Some(super::PlatformBinding::Required)
            && item.task_id.is_some()
            && facts.delivery.get("p1_run_ids").is_some()
            && facts.delivery["revision"]
                .as_u64()
                .is_some_and(|rev| rev < batch.revision)
        {
            // The published binding changes the manifest covered by a sealed run.
            // Manual handoffs retain their original revision rules.
            own.combine.code(Verdict::Stale, "EVIDENCE_OUTDATED");
        }
        own.check_delivery(item, repo, facts);
        if facts
            .target_oid
            .as_deref()
            .is_some_and(|value| oid(value) && !same_oid(value, &repo.base_oid))
        {
            own.warnings.push("TARGET_MOVED");
        }
        for check_id in &item.required_checks {
            let check = batch.checks.iter().find(|check| check.id == *check_id);
            let evaluated = match check {
                Some(check) => evidence::evaluate(
                    check,
                    item,
                    facts,
                    own.candidate,
                    review,
                    accepted_delivery,
                    &own.platform,
                ),
                None => evidence::CheckResult::missing(
                    check_id,
                    Verdict::Blocked,
                    "CHECK_POLICY_MISSING",
                ),
            };
            own.handoff.extend(&evaluated.decision);
            own.checks.push(evaluated.report);
        }
        own
    }

    fn delivery_matches(
        &mut self,
        item: &Item,
        batch: &Batch,
        facts: &Facts,
        review: &Review<'_>,
        selection: &Value,
    ) -> bool {
        if facts.delivery.is_null() {
            let unreadable = facts.issues.iter().any(|code| {
                matches!(
                    code.as_str(),
                    "DELIVERY_UNAVAILABLE" | "DELIVERY_INVALID" | "OBSERVATION_CHANGED"
                )
            });
            if !unreadable {
                self.handoff.code(Verdict::Blocked, "DELIVERY_MISSING");
            }
            return false;
        }
        if field(&facts.delivery, "schema") != Some("ifg.collab.delivery/1")
            || field(&facts.delivery, "batch_id") != Some(batch.batch_id.as_str())
            || field(&facts.delivery, "item_id") != Some(item.id.as_str())
            || field(&facts.delivery, "attempt_id") != field(selection, "attempt_id")
            || !valid_revision(&facts.delivery, batch)
            || facts.delivery["revision"].as_u64() > review.value["revision"].as_u64()
            || !facts.delivery["evidence"].is_array()
            || !field(&facts.delivery, "candidate_oid")
                .zip(self.candidate)
                .is_some_and(|(actual, selected)| same_oid(actual, selected))
        {
            self.handoff.code(Verdict::Blocked, "CANDIDATE_CONFLICT");
            return false;
        }
        let approved = field(selection, "delivery_digest").and_then(digest);
        match facts.digest.as_deref().and_then(digest) {
            Some(actual)
                if approved.is_some_and(|approved| actual.eq_ignore_ascii_case(approved)) =>
            {
                true
            }
            Some(_) => {
                self.handoff.code(Verdict::Blocked, "CANDIDATE_CONFLICT");
                false
            }
            None => {
                self.handoff
                    .code(Verdict::Unknown, "DELIVERY_DIGEST_UNAVAILABLE");
                false
            }
        }
    }

    fn check_delivery(&mut self, item: &Item, repo: &Repo, facts: &Facts) {
        let remote = item.delivery == "remote";
        let local = item.delivery == "local";
        if !remote && !local {
            self.handoff
                .code(Verdict::Blocked, "DELIVERY_POLICY_INVALID");
        }
        if let Some(candidate) = self.candidate {
            if remote {
                remote_delivery(&mut self.handoff, facts, candidate);
            } else if local && item.require_remote_for_combine {
                remote_delivery(&mut self.combine, facts, candidate);
            }
            if local {
                match facts.local_oid.as_deref().filter(|value| oid(value)) {
                    Some(observed) if !same_oid(observed, candidate) => {
                        self.handoff.code(Verdict::Stale, "CANDIDATE_MOVED")
                    }
                    Some(_) => {}
                    None => self
                        .handoff
                        .code(Verdict::Unknown, "LOCAL_CANDIDATE_UNAVAILABLE"),
                }
            } else if remote
                && facts.relation == Relation::Equal
                && facts
                    .local_oid
                    .as_deref()
                    .is_some_and(|local| oid(local) && !same_oid(local, candidate))
                && !facts.issues.iter().any(|issue| {
                    matches!(
                        issue.as_str(),
                        "LOCAL_HEAD_BEHIND"
                            | "LOCAL_HEAD_AHEAD"
                            | "LOCAL_HEAD_DIVERGED"
                            | "LOCAL_HEAD_HISTORY_INCOMPLETE"
                    )
                })
            {
                self.handoff
                    .code(Verdict::Unknown, "LOCAL_HEAD_HISTORY_INCOMPLETE");
            }
        }
        let require_clean = local || repo.require_local_clean;
        match facts.worktree {
            Worktree::Dirty => self.handoff.code(Verdict::Blocked, "UNDELIVERED_CHANGES"),
            Worktree::WrongBranch => self.handoff.code(Verdict::Unknown, "WORKTREE_WRONG_BRANCH"),
            Worktree::Unavailable => self.handoff.code(Verdict::Unknown, "WORKTREE_UNAVAILABLE"),
            Worktree::Unbound | Worktree::Unrelated if require_clean => {
                self.handoff.code(Verdict::Unknown, "WORKTREE_UNAVAILABLE")
            }
            Worktree::Unrelated => self
                .handoff
                .code(Verdict::Unknown, "WORKTREE_REPO_MISMATCH"),
            Worktree::Unbound | Worktree::Clean => {}
        }
    }
}

fn remote_delivery(decision: &mut Decision, facts: &Facts, candidate: &str) {
    let known_remote = facts.remote_oid.as_deref().filter(|value| oid(value));
    let (verdict, code) = match (facts.relation, known_remote) {
        (Relation::Equal, Some(remote)) if same_oid(remote, candidate) => return,
        (Relation::Missing, None)
            if facts
                .target_oid
                .as_deref()
                .is_some_and(|target| same_oid(target, candidate)) =>
        {
            (Verdict::Blocked, "REMOTE_MISSING_AT_TARGET")
        }
        (Relation::Missing, None) => (Verdict::Blocked, "REMOTE_MISSING"),
        (Relation::CandidateAhead, Some(remote)) if !same_oid(remote, candidate) => {
            (Verdict::Blocked, "LOCAL_AHEAD")
        }
        (Relation::RemoteAhead, Some(remote)) if !same_oid(remote, candidate) => {
            (Verdict::Stale, "CANDIDATE_MOVED")
        }
        (Relation::Diverged, Some(remote)) if !same_oid(remote, candidate) => {
            (Verdict::Blocked, "DIVERGED")
        }
        (Relation::Incomplete, _) => (Verdict::Unknown, "HISTORY_INCOMPLETE"),
        (Relation::Offline, _) => (Verdict::Unknown, "REMOTE_OFFLINE"),
        (Relation::Unavailable, _) => (Verdict::Unknown, "REMOTE_UNAVAILABLE"),
        _ => (Verdict::Unknown, "OBSERVATION_CHANGED"),
    };
    decision.add(verdict, json!({"code": code, "source": "git"}));
}
