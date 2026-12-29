use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::super::{Check, Facts, Item};
use super::evidence::CheckResult;
use super::{field, identifier, oid, same_oid, Decision, Verdict};

const CI: &str = "ci_passed_for_commit";

#[derive(Default)]
pub(super) struct Platform<'a> {
    pub located: bool,
    pub declared_status: Option<&'a str>,
    pub declaration_edges: Vec<Declaration<'a>>,
    pub decision: Decision,
    pub warning: Option<&'static str>,
    pub report: Value,
    task_id: Option<&'a str>,
    candidate: Option<&'a str>,
    conditions: BTreeMap<&'a str, Condition<'a>>,
}

pub(super) struct Declaration<'a> {
    pub task_id: &'a str,
    pub status: &'a str,
}

struct Condition<'a> {
    raw: &'a Value,
    id: &'a str,
    kind: &'a str,
    custom: bool,
    verdict: Verdict,
    code: &'static str,
    pipeline: Option<&'a Value>,
}

impl<'a> Platform<'a> {
    pub fn observe(item: &Item, facts: &'a Facts, candidate: Option<&'a str>) -> Self {
        let mut platform = Self {
            candidate,
            warning: Some("CI_NOT_QUERIED"),
            ..Self::default()
        };
        let Some(task_id) = item.task_id.as_deref() else {
            return platform;
        };
        let task = &facts.task;
        if facts.issues.iter().any(|code| {
            matches!(
                code.as_str(),
                "OBSERVATION_CHANGED" | "PLATFORM_UNBOUND" | "PLATFORM_MISMATCH"
            )
        }) {
            return platform;
        }
        if task.is_null() {
            platform
                .decision
                .code(Verdict::Unknown, "PLATFORM_UNAVAILABLE");
            return platform;
        }
        if field(task, "id") != Some(task_id)
            || !field(task, "branch")
                .is_some_and(|branch| short_branch(branch) == short_branch(&item.branch))
            || task["version"].as_u64().is_none_or(|version| version == 0)
        {
            platform
                .decision
                .code(Verdict::Unknown, "PLATFORM_MISMATCH");
            return platform;
        }
        platform.located = true;
        platform.task_id = field(task, "id");
        platform.declared_status = field(task, "status").filter(|status| identifier(status));
        platform.read_dependencies(&facts.dependencies);
        let completion = &facts.completion;
        if completion.is_null() {
            platform
                .decision
                .code(Verdict::Unknown, "PLATFORM_COMPLETION_UNAVAILABLE");
            return platform;
        }
        if field(completion, "task_id") != platform.task_id
            || completion["task_version"] != task["version"]
            || completion["declared_status"] != task["status"]
        {
            platform
                .decision
                .code(Verdict::Unknown, "PLATFORM_MISMATCH");
            return platform;
        }
        let head = field(completion, "observed_branch_head").filter(|head| oid(head));
        let binding = match (candidate, head) {
            (Some(candidate), Some(head)) if same_oid(candidate, head) => Verdict::Ready,
            (Some(_), Some(_)) => Verdict::Stale,
            _ => Verdict::Unknown,
        };
        if head
            .zip(facts.remote_oid.as_deref())
            .is_some_and(|(head, remote)| !same_oid(remote, head))
        {
            platform
                .decision
                .code(Verdict::Unknown, "OBSERVATION_CHANGED");
            return platform;
        }

        let mut default_conditions = Vec::new();
        let mut custom_conditions = Vec::new();
        match completion["conditions"].as_array() {
            Some(conditions) => {
                for condition in conditions {
                    if let Some(condition) =
                        Condition::read(condition, false, platform.task_id, candidate, binding)
                    {
                        default_conditions.push(condition.report());
                        if condition.kind == CI {
                            platform.warning = match (condition.verdict, condition.code) {
                                (Verdict::Ready | Verdict::Blocked, _) => None,
                                (Verdict::Stale, _) => Some("CI_OUTDATED"),
                                (_, "CI_NOT_RUN") => Some("CI_NOT_RUN"),
                                (_, "CI_RUNNING") => Some("CI_RUNNING"),
                                _ => Some("CI_RESULT_UNKNOWN"),
                            };
                            // Default CI may be absent or still running. A known failure
                            // for this task and candidate remains relevant.
                            if condition.verdict == Verdict::Blocked {
                                platform.add_condition_reason(&condition);
                            }
                        }
                        platform.insert_condition(condition);
                    } else {
                        platform
                            .decision
                            .code(Verdict::Unknown, "PLATFORM_CONDITION_INVALID");
                    }
                }
            }
            None => platform
                .decision
                .code(Verdict::Unknown, "PLATFORM_CONDITION_INVALID"),
        }
        if !completion["defined"].is_null() {
            let defined = &completion["defined"];
            if let Some(conditions) = defined["conditions"].as_array().filter(|conditions| {
                !conditions.is_empty()
                    && defined["condition_set_version"]
                        .as_u64()
                        .is_some_and(|version| version > 0)
            }) {
                for condition in conditions {
                    if let Some(condition) =
                        Condition::read(condition, true, platform.task_id, candidate, binding)
                    {
                        custom_conditions.push(condition.report());
                        if condition.verdict != Verdict::Ready {
                            platform.add_condition_reason(&condition);
                        }
                        platform.insert_condition(condition);
                    } else {
                        platform
                            .decision
                            .code(Verdict::Unknown, "PLATFORM_CONDITION_INVALID");
                    }
                }
            } else {
                platform
                    .decision
                    .code(Verdict::Unknown, "PLATFORM_CONDITION_INVALID");
            }
        }
        platform.report = json!({
            "task_id": platform.task_id,
            "declared_status": platform.declared_status,
            "observed_branch_head": head,
            "default_conditions": default_conditions,
            "custom_conditions": custom_conditions,
            "declared_dependencies": platform.declaration_edges.iter().map(|edge| json!({
                "task_id": edge.task_id, "declared_status": edge.status,
            })).collect::<Vec<_>>(),
        });
        platform
    }

    fn read_dependencies(&mut self, record: &'a Value) {
        let (Some(dependencies), Some(blocked)) = (
            record["dependencies"].as_array(),
            record["blocked_by"].as_array(),
        ) else {
            self.decision
                .code(Verdict::Unknown, "PLATFORM_DEPENDENCIES_UNAVAILABLE");
            return;
        };
        if field(record, "task_id") != self.task_id
            || record["graph_version"].as_u64().is_none()
            || field(record, "status_source") != Some("declared")
        {
            self.decision.code(Verdict::Unknown, "PLATFORM_MISMATCH");
            return;
        }
        let mut edges = BTreeSet::new();
        let mut observed_blocked = BTreeSet::new();
        for edge in dependencies {
            if field(edge, "task_id") != self.task_id {
                self.decision
                    .code(Verdict::Unknown, "PLATFORM_DEPENDENCY_INVALID");
                continue;
            }
            let Some(task_id) = field(edge, "depends_on_task_id").filter(|id| identifier(id))
            else {
                self.decision
                    .code(Verdict::Unknown, "PLATFORM_DEPENDENCY_INVALID");
                continue;
            };
            let Some(status) = field(edge, "status").filter(|status| identifier(status)) else {
                self.decision
                    .code(Verdict::Unknown, "PLATFORM_DEPENDENCY_INVALID");
                continue;
            };
            if !edges.insert(task_id) {
                self.decision
                    .code(Verdict::Unknown, "PLATFORM_DEPENDENCY_INVALID");
                continue;
            }
            if status != "done" {
                observed_blocked.insert(task_id);
            }
            self.declaration_edges.push(Declaration { task_id, status });
        }
        let declared_blocked: BTreeSet<_> = blocked.iter().filter_map(Value::as_str).collect();
        if declared_blocked != observed_blocked || declared_blocked.len() != blocked.len() {
            self.decision
                .code(Verdict::Unknown, "PLATFORM_DEPENDENCY_INVALID");
        }
        for task_id in declared_blocked
            .union(&observed_blocked)
            .filter(|id| identifier(id))
        {
            self.decision.add(
                Verdict::Blocked,
                json!({
                    "code": "PLATFORM_DEPENDENCY_BLOCKED", "task_id": task_id, "source": "platform",
                }),
            );
        }
    }

    fn add_condition_reason(&mut self, condition: &Condition<'_>) {
        self.decision.add(
            condition.verdict,
            json!({
                "code": condition.code, "condition_id": condition.id, "source": "platform",
            }),
        );
    }

    fn insert_condition(&mut self, condition: Condition<'a>) {
        if self.conditions.insert(condition.id, condition).is_some() {
            self.decision
                .code(Verdict::Unknown, "PLATFORM_CONDITION_CONFLICT");
        }
    }

    pub fn check(&self, check: &Check) -> CheckResult {
        if !check.accepts.iter().any(|source| source == "platform") {
            return CheckResult::missing(&check.id, Verdict::Blocked, "CHECK_POLICY_INVALID");
        }
        let Some(selection) = check.expected.get("selection").and_then(Value::as_str) else {
            return CheckResult::missing(&check.id, Verdict::Blocked, "CHECK_POLICY_INVALID");
        };
        let Some(condition) = self.conditions.get(selection) else {
            return CheckResult::missing(
                &check.id,
                Verdict::Unknown,
                "PLATFORM_CONDITION_UNAVAILABLE",
            );
        };
        let mut decision = Decision::default();
        if condition.verdict != Verdict::Ready {
            decision.add(
                condition.verdict,
                json!({
                    "code": condition.code, "check_id": check.id, "condition_id": condition.id,
                }),
            );
        }
        for (key, expected) in &check.expected {
            let actual = match key.as_str() {
                "selection" => continue,
                "task_id" => json!(self.task_id),
                "commit_sha" | "candidate_oid" => json!(self.candidate),
                "condition_type" => json!(condition.kind),
                _ => condition
                    .pipeline
                    .and_then(|pipeline| pipeline.get(key))
                    .or_else(|| condition.raw["params"].get(key))
                    .cloned()
                    .unwrap_or(Value::Null),
            };
            if actual.is_null() {
                decision.add(
                    Verdict::Unknown,
                    json!({"code": "EVIDENCE_INPUT_UNKNOWN", "check_id": check.id}),
                );
            } else if &actual != expected {
                decision.add(
                    Verdict::Stale,
                    json!({"code": "EVIDENCE_OUTDATED", "check_id": check.id}),
                );
            }
        }
        let pipeline_id = condition
            .pipeline
            .and_then(|pipeline| pipeline["pipeline_id"].as_u64())
            .map(|id| id.to_string());
        CheckResult::new(
            &check.id,
            decision,
            (condition.verdict != Verdict::Unknown).then_some("platform"),
            pipeline_id.as_deref().or(Some(condition.id)),
            vec![condition.report()],
        )
    }
}

fn short_branch(branch: &str) -> &str {
    branch.strip_prefix("refs/heads/").unwrap_or(branch)
}

impl<'a> Condition<'a> {
    fn read(
        raw: &'a Value,
        custom: bool,
        task_id: Option<&str>,
        candidate: Option<&str>,
        binding: Verdict,
    ) -> Option<Self> {
        let id = field(raw, "id").filter(|id| identifier(id))?;
        let kind = if custom {
            field(raw, "type").filter(|kind| identifier(kind))?
        } else {
            id
        };
        let pipeline = raw["evidence"]
            .as_array()
            .and_then(|evidence| evidence.first());
        let (verdict, code) = match (binding, kind) {
            (Verdict::Stale, _) => (Verdict::Stale, "PLATFORM_HEAD_CHANGED"),
            (Verdict::Unknown, _) if custom || kind != CI => {
                (Verdict::Unknown, "PLATFORM_HEAD_UNAVAILABLE")
            }
            (_, CI) => ci(raw, pipeline, candidate, custom, binding),
            (_, "manual_confirmation") => {
                let reported = status(raw);
                let confirmation = &raw["confirmation"];
                if reported.0 == Verdict::Ready
                    && (field(confirmation, "task_id") != task_id
                        || field(confirmation, "condition_id") != Some(id)
                        || confirmation["confirmed_by_user_id"]
                            .as_u64()
                            .is_none_or(|id| id == 0)
                        || !field(confirmation, "head_sha")
                            .zip(candidate)
                            .is_some_and(|(head, candidate)| same_oid(head, candidate)))
                {
                    (Verdict::Unknown, "PLATFORM_CONFIRMATION_UNBOUND")
                } else {
                    reported
                }
            }
            (_, "questions_resolved" | "question_answered" | "work_package_present") => status(raw),
            _ => (Verdict::Unknown, "PLATFORM_CONDITION_INVALID"),
        };
        Some(Self {
            raw,
            id,
            kind,
            custom,
            verdict,
            code,
            pipeline,
        })
    }

    fn report(&self) -> Value {
        json!({
            "id": self.id, "kind": self.kind, "custom": self.custom,
            "verdict": self.verdict.name(), "source": "platform",
            "evidence_id": self.pipeline.and_then(|value| value["pipeline_id"].as_u64()),
            "reason": (!self.code.is_empty()).then_some(self.code),
        })
    }
}

fn status(raw: &Value) -> (Verdict, &'static str) {
    match field(raw, "status") {
        Some("satisfied") => (Verdict::Ready, ""),
        Some("unsatisfied") => (Verdict::Blocked, "PLATFORM_CONDITION_FAILED"),
        Some("stale") => (Verdict::Stale, "PLATFORM_CONDITION_STALE"),
        _ => (Verdict::Unknown, "PLATFORM_CONDITION_UNKNOWN"),
    }
}

fn ci(
    raw: &Value,
    pipeline: Option<&Value>,
    candidate: Option<&str>,
    custom: bool,
    binding: Verdict,
) -> (Verdict, &'static str) {
    let Some(candidate) = candidate else {
        return (Verdict::Unknown, "PLATFORM_HEAD_UNAVAILABLE");
    };
    if custom {
        match field(&raw["params"], "commit_sha") {
            Some(commit) if same_oid(commit, candidate) => {}
            Some(commit) if oid(commit) => return (Verdict::Stale, "EVIDENCE_OUTDATED"),
            _ => return (Verdict::Unknown, "PLATFORM_CONDITION_INVALID"),
        }
    }
    let Some(pipeline) = pipeline else {
        return if raw["evidence"].is_array() && field(raw, "status") == Some("unknown") {
            (Verdict::Unknown, "CI_NOT_RUN")
        } else {
            (Verdict::Unknown, "CI_RESULT_UNKNOWN")
        };
    };
    if field(pipeline, "verification") != Some("verified_reference")
        || pipeline["pipeline_id"].as_u64().is_none_or(|id| id == 0)
    {
        return (Verdict::Unknown, "CI_RESULT_UNKNOWN");
    }
    match field(pipeline, "commit_sha") {
        Some(commit) if same_oid(commit, candidate) => {}
        Some(commit) if oid(commit) => return (Verdict::Stale, "EVIDENCE_OUTDATED"),
        _ => return (Verdict::Unknown, "CI_RESULT_UNKNOWN"),
    }
    match (field(raw, "status"), field(pipeline, "status")) {
        (Some("satisfied"), Some("success")) if binding == Verdict::Ready => (Verdict::Ready, ""),
        (Some("unsatisfied"), Some("failed" | "canceled")) => (Verdict::Blocked, "CI_FAILED"),
        (Some("unknown"), Some("running" | "pending" | "queued")) => {
            (Verdict::Unknown, "CI_RUNNING")
        }
        (Some("stale"), _) => (Verdict::Stale, "EVIDENCE_OUTDATED"),
        _ => (Verdict::Unknown, "CI_RESULT_UNKNOWN"),
    }
}
