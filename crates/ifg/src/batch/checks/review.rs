use crate::cli::checks_args::{ReviewArgs, SubmitArgs};

use super::*;

const DELIVERY_SCHEMA: &str = "ifg.collab.delivery/1";
const REVIEW_SCHEMA: &str = "ifg.collab.review/1";

fn evidence_id(run_id: &str, check_id: &str) -> String {
    let hash = digest(format!("{run_id}\n{check_id}").as_bytes());
    format!("evidence-{}", hash.trim_start_matches("sha256:"))
}

fn detail_inputs(run: &Run, check: &Check) -> Value {
    let mut details = json!({
        "selection": check.expected["selection"],
        "run_id": run.run_id,
        "run_digest": run.digest(),
        "worktree": "clean",
        "exit_code": run.result.exit_code,
        "base_oid": run.snapshot.base_oid,
        "target_oid": run.snapshot.target_oid,
        "tree_oid": run.snapshot.tree_oid,
        "definition_digest": run.definition_digest,
        "environment_digest": run.snapshot.environment_digest,
    });
    if let Some(counts) = &run.result.counts {
        details["passed"] = json!(counts.passed);
        details["failed"] = json!(counts.failed);
        details["skipped"] = json!(counts.skipped);
        details["covered_cases"] = json!(counts.covered_cases);
        details["failed_cases"] = json!(counts.failed_cases);
        details["skipped_cases"] = json!(counts.skipped_cases);
        details["skip_reasons"] = json!(counts
            .skipped_cases
            .iter()
            .map(|name| (name, "optional case declared by the batch"))
            .collect::<BTreeMap<_, _>>());
    } else if check.kind == "docs" {
        details["steps"] = json!(run.result.steps);
    }
    details
}

fn make_evidence(run: &Run, check: &Check, extends: &[String]) -> Result<Option<Value>, AppError> {
    let details = detail_inputs(run, check);
    if check.expected.iter().any(|(key, expected)| {
        if matches!(key.as_str(), "required_cases" | "optional_cases") {
            return false;
        }
        details
            .get(key)
            .is_none_or(|actual| actual.is_null() || actual != expected)
            || (matches!(key.as_str(), "base_oid" | "target_oid")
                && run.snapshot.target_oid.as_deref() != expected.as_str())
    }) {
        return Ok(None);
    }
    let outcome = policy_outcome(check, &run.result)?;
    Ok(Some(json!({
        "id": evidence_id(&run.run_id, &check.id), "check_id": check.id,
        "source": "agent_report", "observed_at": run.observed_at,
        "outcome": outcome,
        "subject": {"repo": run.repo, "oid": run.snapshot.head},
        "details": details,
        "supersedes": extends.iter().map(|id| evidence_id(id, &check.id)).collect::<Vec<_>>(),
    })))
}

struct Prepared<'a> {
    ctx: &'a Context,
    checkout: Checkout,
    facts: Changes,
    snapshots: BTreeMap<String, Snapshot>,
}

impl<'a> Prepared<'a> {
    fn new(ctx: &'a Context) -> Result<Self, AppError> {
        let checkout = ctx.binding()?;
        let facts = checkout.facts(ctx.repo())?;
        if !facts.complete || facts.dirty {
            return Err(usage(
                "CHECKOUT_NOT_VERIFIABLE: use a clean checkout with complete change facts",
            ));
        }
        let mut snapshots = BTreeMap::new();
        for check in ctx
            .item()
            .required_checks
            .iter()
            .filter_map(|id| policy(&ctx.batch, id))
        {
            let Ok(selection) = Selection::for_check(check) else {
                continue;
            };
            if check.accepts.iter().any(|source| source == "local_review")
                && impact::applies(selection, &ctx.batch, ctx.item(), &facts.paths)
                && !snapshots.contains_key(&selection.label())
            {
                snapshots.insert(
                    selection.label(),
                    checkout.snapshot(ctx.repo(), &facts, selection)?,
                );
            }
        }
        Ok(Self {
            ctx,
            checkout,
            facts,
            snapshots,
        })
    }

    fn unchanged(&self) -> Result<(), AppError> {
        self.ctx.current()?;
        let current = Self::new(self.ctx)?;
        if current.checkout != self.checkout
            || current.snapshots != self.snapshots
            || current.facts.head != self.facts.head
        {
            return Err(changed());
        }
        Ok(())
    }

    fn applicable(&self, run: &Run, check: &Check) -> bool {
        if !run.eligible
            || run.case.is_some()
            || !check.accepts.iter().any(|source| source == "local_review")
        {
            return false;
        }
        let Ok(selection) = Selection::for_check(check) else {
            return false;
        };
        let Some(snapshot) = self.snapshots.get(&selection.label()) else {
            return false;
        };
        run.belongs(self.ctx, snapshot, selection)
            && (selection != Selection::Docs
                || impact::item_paths(&self.ctx.batch, self.ctx.item(), &self.facts.paths)
                    .iter()
                    .all(|path| run.document_paths.iter().any(|recorded| recorded == path)))
    }

    fn collect_runs(&self, submitted: &[String]) -> Result<BTreeMap<String, Sealed>, AppError> {
        if submitted.is_empty() || submitted.len() > MAX_RUNS {
            return Err(usage("invalid number of run IDs"));
        }
        let mut runs = BTreeMap::new();
        for id in submitted {
            if runs.contains_key(id) {
                continue;
            }
            let run = self.ctx.run_record(id)?;
            if !self
                .ctx
                .item()
                .required_checks
                .iter()
                .filter_map(|id| policy(&self.ctx.batch, id))
                .any(|check| self.applicable(&run.result, check))
            {
                return Err(usage("RUN_NOT_APPLICABLE: rerun the declared selection on the current clean checkout"));
            }
            runs.insert(id.clone(), run);
        }

        // An otherwise applicable failure for a submitted selection remains
        // visible when that selection is run again, even if the caller omits it.
        let selections: BTreeSet<_> = runs
            .values()
            .map(|run| run.result.selection.clone())
            .collect();
        let retries: BTreeSet<_> = runs
            .values()
            .flat_map(|run| run.result.supersedes.iter().cloned())
            .collect();
        let p1 = storage::directory(&self.ctx.path.join("p1"))?;
        let path = storage::directory(&p1.join("runs"))?;
        let directory = Directory::open(&path).map_err(|err| err.input("run inventory"))?;
        for (index, entry) in directory
            .children()
            .map_err(|err| err.input("run inventory"))?
            .enumerate()
        {
            if index >= 4096 {
                return Err(usage("run inventory exceeds its scan limit"));
            }
            let entry = entry.map_err(|err| err.input("run inventory entry"))?;
            let Some(id) = entry.to_str().filter(|id| record_id(id)) else {
                continue;
            };
            if runs.contains_key(id) {
                continue;
            }
            let Some((raw, _)) =
                optional_record(&self.ctx.directory, &["p1", "runs", id, "result.json"])?
            else {
                continue;
            };
            let record = &raw["result"];
            if record["batch_id"] != self.ctx.batch.batch_id
                || record["manifest_digest"] != self.ctx.manifest_digest
                || record["repo"] != self.ctx.item().repo
                || record["branch"] != self.ctx.item().branch
                || record["snapshot"]["head"] != self.facts.head
                || !record["selection"]
                    .as_str()
                    .is_some_and(|value| selections.contains(value))
            {
                continue;
            }
            let old = self.ctx.run_record(id)?;
            let mut include = retries.contains(id);
            for check_id in &self.ctx.item().required_checks {
                let check = policy(&self.ctx.batch, check_id).expect("declared check");
                if self.applicable(&old.result, check)
                    && policy_outcome(check, &old.result.result)? == "failed"
                {
                    include = true;
                    break;
                }
            }
            if !include {
                continue;
            }
            runs.insert(id.to_owned(), old);
            if runs.len() > MAX_RUNS {
                return Err(usage("too many applicable runs for one attempt"));
            }
        }
        Ok(runs)
    }

    fn evidence(&self, runs: &BTreeMap<String, Sealed>) -> Result<Vec<Value>, AppError> {
        let mut rows = Vec::new();
        for id in &self.ctx.item().required_checks {
            let check = policy(&self.ctx.batch, id).expect("declared check");
            for sealed in runs.values() {
                let run = &sealed.result;
                if !self.applicable(run, check) {
                    continue;
                }
                let mut replaces = Vec::new();
                for old_id in &run.supersedes {
                    let old = &runs
                        .get(old_id)
                        .ok_or_else(|| {
                            usage("RETRY_SCOPE_MISMATCH: original failure is unavailable")
                        })?
                        .result;
                    if !self.applicable(old, check)
                        || !covers(&run.result, &old.result)
                        || run.observed_at <= old.observed_at
                    {
                        return Err(usage(
                            "RETRY_SCOPE_MISMATCH: replacement does not cover the original result",
                        ));
                    }
                    if policy_outcome(check, &run.result)? == "passed"
                        && policy_outcome(check, &old.result)? == "failed"
                    {
                        replaces.push(old_id.clone());
                    }
                }
                rows.extend(make_evidence(run, check, &replaces)?);
                if rows.len() > MAX_RUNS {
                    return Err(usage("too many evidence entries for one attempt"));
                }
            }
        }
        if rows.is_empty() {
            return Err(usage(
                "no applicable run evidence satisfies the check inputs",
            ));
        }
        Ok(rows)
    }
}

fn missing_checks(item: &Item, rows: &[Value]) -> Vec<String> {
    let replaces = rows
        .iter()
        .filter(|row| row["outcome"] == "passed")
        .flat_map(|row| row["supersedes"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect::<BTreeSet<_>>();
    item.required_checks
        .iter()
        .filter(|id| {
            let mut current = rows
                .iter()
                .filter(|row| row["check_id"] == id.as_str())
                .filter(|row| row["id"].as_str().is_none_or(|id| !replaces.contains(id)))
                .peekable();
            current.peek().is_none() || current.any(|row| row["outcome"] != "passed")
        })
        .cloned()
        .collect()
}

pub(super) fn submit(args: &SubmitArgs) -> Result<(), AppError> {
    let ctx = Context::load(&args.batch, &args.item)?;
    let prepared = Prepared::new(&ctx)?;
    let epoch = ctx.run_epoch()?;
    let runs = prepared.collect_runs(&args.run_id)?;
    let evidence = prepared.evidence(&runs)?;
    let missing = missing_checks(ctx.item(), &evidence);
    let attempt = new_id("attempt")?;
    let delivery = json!({
        "schema": DELIVERY_SCHEMA, "batch_id": ctx.batch.batch_id, "revision": ctx.batch.revision,
        "item_id": ctx.item_id, "attempt_id": attempt, "candidate_oid": prepared.facts.head,
        "declared_status": if missing.is_empty() { "done" } else { "blocked" },
        "evidence": evidence,
        "p1_run_ids": runs.keys().collect::<Vec<_>>(),
    });
    prepared.unchanged()?;
    let writer = Writer::open(&ctx.path)?;
    let digest = {
        let _lock = writer.lock(LOCK)?;
        ctx.current()?;
        if ctx.run_epoch()? != epoch {
            return Err(changed());
        }
        writer.child("deliveries")?.child(&ctx.item_id)?.save(
            &format!("{attempt}.json"),
            &delivery,
            false,
        )?
    };

    let mut output = report(&ctx, "submit")?;
    output["attempt_id"] = json!(attempt);
    output["candidate_oid"] = json!(prepared.facts.head);
    output["delivery_digest"] = json!(digest);
    output["evidence"] = delivery["evidence"].clone();
    output["run_ids"] = delivery["p1_run_ids"].clone();
    output["run_count"] = json!(runs.len());
    output["checks_requiring_more_evidence"] = json!(missing);
    output["verdict"] = json!(if missing.is_empty() {
        "ready"
    } else {
        "blocked"
    });
    output["writes_performed"] = json!(true);
    show(&output, args.summary)?;
    if !missing.is_empty() {
        return Err(AppError::Exit(1));
    }
    Ok(())
}

struct Preview {
    delivery: Value,
    delivery_digest: String,
    review: Value,
    review_digest: String,
    run_epoch: Option<String>,
    digest: String,
    evidence: Vec<Value>,
    active: Vec<Value>,
    issue: Option<String>,
}

impl Preview {
    fn read(
        ctx: &Context,
        attempt: &str,
        prepared: Option<&Prepared<'_>>,
    ) -> Result<Self, AppError> {
        if !record_id(attempt) {
            return Err(usage("invalid delivery attempt ID"));
        }
        let key = format!("{attempt}.json");
        let (delivery, bytes) = ctx
            .directory
            .read(&["deliveries", &ctx.item_id, &key])
            .map_err(|err| err.input("delivery attempt"))?;
        if delivery["schema"] != DELIVERY_SCHEMA
            || delivery["batch_id"] != ctx.batch.batch_id
            || !valid_revision(&delivery, &ctx.batch)
            || delivery["item_id"] != ctx.item_id
            || delivery["attempt_id"] != attempt
            || !delivery["candidate_oid"]
                .as_str()
                .is_some_and(records::full_oid)
            || !delivery["evidence"].is_array()
        {
            return Err(usage(
                "DELIVERY_INVALID: attempt identity or schema differs",
            ));
        }
        let delivery_digest = digest(&bytes);
        let (review, review_digest) = match optional_record(&ctx.directory, &["review.json"])? {
            Some((review, bytes)) => (review, digest(&bytes)),
            None => (
                json!({
                    "schema": REVIEW_SCHEMA, "batch_id": ctx.batch.batch_id, "revision": ctx.batch.revision,
                    "selections": [], "acknowledgements": [],
                }),
                "absent".into(),
            ),
        };
        if review["schema"] != REVIEW_SCHEMA
            || review["batch_id"] != ctx.batch.batch_id
            || !valid_revision(&review, &ctx.batch)
            || !review["acknowledgements"].is_array()
            || records::selections(&review, &ctx.batch)?
                .values()
                .any(Option::is_none)
        {
            return Err(usage("REVIEW_INVALID: review state differs from the batch"));
        }
        let active = active_acknowledgements(&review, &ctx.item_id, attempt);
        let run_epoch = ctx.run_epoch()?;
        let checked = prepared
            .ok_or_else(|| usage("CHECKOUT_NOT_VERIFIABLE"))
            .and_then(|prepared| {
                if delivery["candidate_oid"] != prepared.facts.head {
                    return Err(usage("DELIVERY_CANDIDATE_CHANGED"));
                }
                let ids = delivery["p1_run_ids"]
                    .as_array()
                    .and_then(|ids| {
                        ids.iter()
                            .map(|id| id.as_str().map(str::to_owned))
                            .collect::<Option<Vec<_>>>()
                    })
                    .ok_or_else(|| usage("RUN_REFERENCES_INVALID"))?;
                let runs = prepared.collect_runs(&ids)?;
                if json!(runs.keys().collect::<Vec<_>>()) != delivery["p1_run_ids"] {
                    return Err(usage("DELIVERY_RUN_INVENTORY_CHANGED"));
                }
                let evidence = prepared.evidence(&runs)?;
                if json!(evidence) != delivery["evidence"] {
                    return Err(usage("DELIVERY_EVIDENCE_MISMATCH"));
                }
                Ok(evidence)
            });
        if ctx.run_epoch()? != run_epoch {
            return Err(changed());
        }
        let (evidence, issue) = match checked {
            Ok(evidence) => (
                evidence
                    .into_iter()
                    .filter(|row| matches!(row["outcome"].as_str(), Some("passed" | "failed")))
                    .collect(),
                None,
            ),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let digest = json_digest(&json!({
            "schema": "ifg.collab.review-preview/1", "manifest_digest": ctx.manifest_digest,
            "local_digest": ctx.local_digest, "item": ctx.item_id, "attempt": attempt,
            "delivery_digest": delivery_digest, "review_state_digest": review_digest,
            "evidence": evidence, "active_acknowledgements": active, "issue": issue,
        }));
        Ok(Self {
            delivery,
            delivery_digest,
            review,
            review_digest,
            run_epoch,
            digest,
            evidence,
            active,
            issue,
        })
    }
}

fn valid_revision(record: &Value, batch: &Batch) -> bool {
    record["revision"]
        .as_u64()
        .is_some_and(|revision| (1..=batch.revision).contains(&revision))
}

fn active_acknowledgements(review: &Value, item: &str, attempt: &str) -> Vec<Value> {
    let mut newest = BTreeMap::new();
    for ack in review["acknowledgements"].as_array().into_iter().flatten() {
        if ack["item_id"] != item || ack["attempt_id"] != attempt {
            continue;
        }
        let (Some(digest), Some(id), Some(check), Some(time)) = (
            ack["delivery_digest"].as_str(),
            ack["evidence_id"].as_str(),
            ack["check_id"].as_str(),
            ack["reviewed_at"]
                .as_str()
                .and_then(crate::time::parse_rfc3339),
        ) else {
            continue;
        };
        let key = (digest, id, check);
        if newest
            .get(&key)
            .is_none_or(|(old, current): &(SystemTime, &Value)| {
                time > *old || (time == *old && current["decision"] == "accepted")
            })
        {
            newest.insert(key, (time, ack));
        }
    }
    newest
        .into_values()
        .filter(|(_, ack)| ack["decision"] == "accepted")
        .map(|(_, ack)| ack.clone())
        .collect()
}

fn basis(args: &ReviewArgs, preview: &Preview) -> Result<BTreeMap<String, String>, AppError> {
    let reasons: BTreeMap<String, String> = if let Some(path) = &args.basis {
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let parent = storage::directory(parent)?;
        let directory =
            Directory::open(&parent).map_err(|err| err.input("review basis directory"))?;
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| usage("invalid review basis filename"))?;
        let (value, _) = directory
            .read(&[filename])
            .map_err(|err| err.input("review basis"))?;
        serde_json::from_value(value)
            .map_err(|_| usage("review basis must map evidence IDs to reasons"))?
    } else {
        let reason = args
            .reason
            .as_deref()
            .filter(|reason| valid_text(reason))
            .ok_or_else(|| usage("acceptance requires --reason or --basis"))?;
        preview
            .evidence
            .iter()
            .filter_map(|row| row["id"].as_str())
            .map(|id| (id.to_owned(), reason.to_owned()))
            .collect()
    };
    if reasons.is_empty()
        || reasons.iter().any(|(id, text)| {
            !valid_text(text) || !preview.evidence.iter().any(|row| row["id"] == id.as_str())
        })
    {
        return Err(usage(
            "select a non-empty set of eligible evidence IDs with a reason for each",
        ));
    }
    Ok(reasons)
}

fn reviewer(ctx: &Context, args: &ReviewArgs) -> Result<String, AppError> {
    if let Some(reviewer) = &args.reviewer {
        return valid_text(reviewer)
            .then(|| reviewer.clone())
            .ok_or_else(|| usage("provide a valid reviewer name"));
    }
    let binding = ctx
        .local
        .repos
        .get(&ctx.item().repo)
        .ok_or_else(|| usage("set --reviewer to record the coordinator identity"))?;
    git_text(&binding.root, &["config", "--local", "--get", "user.name"])
        .map_err(|_| usage("set --reviewer to record the coordinator identity"))
}

pub(super) fn review(args: &ReviewArgs) -> Result<(), AppError> {
    let ctx = Context::load(&args.batch, &args.item)?;
    let prepared = Prepared::new(&ctx).ok();
    let preview = Preview::read(&ctx, &args.attempt, prepared.as_ref())?;
    let mut output = report(&ctx, "review")?;
    output["attempt_id"] = json!(args.attempt);
    output["candidate_oid"] = preview.delivery["candidate_oid"].clone();
    output["delivery_digest"] = json!(preview.delivery_digest);
    output["review_digest"] = json!(preview.digest);
    output["eligible_evidence"] = json!(preview.evidence);
    output["active_acknowledgements"] = json!(preview.active);
    output["reasons"] = json!(preview.issue.iter().collect::<Vec<_>>());
    output["verdict"] = json!(if preview.issue.is_some() || preview.evidence.is_empty() {
        "unknown"
    } else if !missing_checks(ctx.item(), &preview.evidence).is_empty() {
        "blocked"
    } else {
        "ready"
    });
    let Some(expected) = args.accept.as_ref().or(args.revoke.as_ref()) else {
        return show(&output, args.summary);
    };
    if expected != &preview.digest {
        return Err(changed());
    }

    let person = reviewer(&ctx, args)?;
    let reasons = args
        .accept
        .is_some()
        .then(|| basis(args, &preview))
        .transpose()?;
    if args.accept.is_some() {
        prepared.as_ref().ok_or_else(changed)?.unchanged()?;
    }
    let writer = Writer::open(&ctx.path)?;
    let _lock = writer.lock(LOCK)?;
    ctx.current()?;
    let current = preview;
    let review_digest = optional_record(&ctx.directory, &["review.json"])?
        .map_or_else(|| "absent".into(), |(_, bytes)| digest(&bytes));
    let path = format!("{}.json", args.attempt);
    let (_, delivery_bytes) = ctx
        .directory
        .read(&["deliveries", &ctx.item_id, &path])
        .map_err(|err| err.input("delivery attempt"))?;
    if review_digest != current.review_digest
        || digest(&delivery_bytes) != current.delivery_digest
        || (args.accept.is_some() && ctx.run_epoch()? != current.run_epoch)
    {
        return Err(changed());
    }
    let mut review = current.review;
    let reviewed_at = now()?;
    let mut new_acks = Vec::new();
    if let Some(reasons) = reasons {
        for row in &current.evidence {
            let id = row["id"].as_str().expect("evidence ID");
            let Some(reason) = reasons.get(id) else {
                continue;
            };
            if current.active.iter().any(|ack| {
                ack["delivery_digest"] == current.delivery_digest
                    && ack["evidence_id"] == id
                    && ack["reviewer"] == person
                    && ack["basis"] == *reason
            }) {
                continue;
            }
            if row["observed_at"]
                .as_str()
                .is_none_or(|time| time > reviewed_at.as_str())
            {
                return Err(usage("review timestamp precedes the run"));
            }
            new_acks.push(json!({
                "item_id": ctx.item_id, "attempt_id": args.attempt,
                "delivery_digest": current.delivery_digest, "evidence_id": id,
                "check_id": row["check_id"], "decision": "accepted", "basis": reason,
                "reviewer": person, "reviewed_at": reviewed_at,
            }));
        }
        let selection = json!({
            "item_id": ctx.item_id, "attempt_id": args.attempt,
            "delivery_digest": current.delivery_digest, "candidate_oid": current.delivery["candidate_oid"],
        });
        let selections = review["selections"]
            .as_array_mut()
            .expect("valid selections");
        if !selections.contains(&selection) || !new_acks.is_empty() {
            selections.retain(|row| row["item_id"] != ctx.item_id);
            selections.push(selection);
            output["writes_performed"] = json!(true);
        }
    } else {
        if current.active.is_empty() {
            return Err(usage("no active acknowledgement for this attempt"));
        }
        let reason = args
            .reason
            .as_deref()
            .unwrap_or("Acknowledgement revoked by the coordinator");
        if !valid_text(reason) {
            return Err(usage("provide a valid revocation reason"));
        }
        for mut ack in current.active {
            let previous = ack["reviewed_at"]
                .as_str()
                .and_then(crate::time::parse_rfc3339);
            let current = crate::time::parse_rfc3339(&reviewed_at);
            if previous >= current {
                return Err(usage(
                    "revocation timestamp must follow the acknowledgement",
                ));
            }
            ack["decision"] = json!("revoked");
            ack["reviewer"] = json!(person);
            ack["basis"] = json!(reason);
            ack["reviewed_at"] = json!(reviewed_at);
            new_acks.push(ack);
        }
        output["verdict"] = json!("blocked");
        output["writes_performed"] = json!(true);
    }
    if output["writes_performed"] == true {
        review["revision"] = json!(ctx.batch.revision);
        output["acknowledgements_written"] = json!(new_acks.len());
        review["acknowledgements"]
            .as_array_mut()
            .expect("valid acknowledgements")
            .extend(new_acks);
        writer.save("review.json", &review, true)?;
    }
    show(&output, args.summary)
}
