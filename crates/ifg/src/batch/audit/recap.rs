//! Explicit local recap. Count controlled executions separately from the
//! delivery/check pairs that reference them; never infer work from file dates.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::SystemTime;

use serde_json::{json, Value};

use super::Observation;
use crate::batch::checks;
use crate::batch::observe::records::{Directory, RecordError};
use crate::batch::run_record::{self, RunRecord};

const MAX_RECORDS: usize = 4096;
const MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
struct Inventory {
    counts: BTreeMap<&'static str, usize>,
    outcomes: BTreeMap<&'static str, usize>,
    inputs: BTreeSet<String>,
    retries: BTreeSet<(String, String)>,
    verified: BTreeMap<(String, String), String>,
    durations: Vec<(SystemTime, SystemTime)>,
    scanned: usize,
    bytes: usize,
}

fn time(v: &Value) -> Option<SystemTime> {
    crate::time::parse_rfc3339(v.as_str()?)
}

impl Inventory {
    fn count(&mut self, key: &'static str) {
        *self.counts.entry(key).or_default() += 1;
    }

    fn execution(
        &mut self,
        domain: &str,
        id: &str,
        digest: &str,
        outcome: &str,
        inputs: Option<Value>,
    ) {
        let key = (domain.to_owned(), id.to_owned());
        if let Some(old) = self.verified.get(&key) {
            if old != digest {
                self.count("conflicting_identities");
            }
            return;
        }
        self.verified.insert(key, digest.to_owned());
        let result = match outcome {
            "passed" => "passed",
            "failed" => "failed",
            _ => "other",
        };
        *self.outcomes.entry(result).or_default() += 1;
        if let Some(fields) = inputs {
            let fingerprint = run_record::hash(fields.to_string().as_bytes());
            if !self.inputs.insert(fingerprint) {
                self.count("repeat_executions");
            }
        } else {
            self.count("incomparable_executions");
        }
    }

    fn scan(
        &mut self,
        root: &Path,
        directory: &Directory,
        domain: &str,
        selected: &Selection<'_>,
    ) -> Result<(), ()> {
        let path = root.join(domain);
        if std::fs::symlink_metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Ok(());
        }
        let folder = Directory::open(&path).map_err(|_| ())?;
        for entry in folder.children().map_err(|_| ())? {
            self.scanned += 1;
            if self.scanned > MAX_RECORDS {
                return Err(());
            }
            let name = entry.map_err(|_| ())?;
            let Some(id) = name.to_str().filter(|s| run_record::valid_id(s)) else {
                self.count("unreadable_records");
                continue;
            };
            let data = directory.read(&["p1", domain, id, "result.json"]);
            let (value, bytes) = match data {
                Ok(result) => result,
                Err(RecordError::Missing) if domain == "runs" => {
                    match directory.read(&["p1", domain, id, "intent.json"]) {
                        Ok((intent, raw)) => {
                            self.bytes += raw.len();
                            if self.bytes > MAX_BYTES {
                                return Err(());
                            }
                            if intent["schema"] != "ifg.collab.run-intent/1"
                                || intent["run_id"] != id
                            {
                                self.count("unreadable_records");
                            } else if selected.current(&intent) && selected.item(&intent["item_id"])
                            {
                                self.count("intents_without_result");
                            }
                        }
                        Err(_) => self.count("unreadable_records"),
                    }
                    continue;
                }
                Err(_) => {
                    self.count("unreadable_records");
                    continue;
                }
            };
            self.bytes += bytes.len();
            if self.bytes > MAX_BYTES {
                return Err(());
            }
            if domain == "runs" {
                if !checks::verify_record(&value, id) {
                    self.count("unreadable_records");
                    continue;
                }
                let run = &value["result"];
                if !selected.current(run)
                    || !selected.item(&run["origin_item"]) && !selected.references.contains(id)
                {
                    continue;
                }
                let Ok((intent, raw)) = directory.read(&["p1", domain, id, "intent.json"]) else {
                    self.focused(id, &value, None);
                    continue;
                };
                self.bytes += raw.len();
                if self.bytes > MAX_BYTES {
                    return Err(());
                }
                let start = (intent["schema"] == "ifg.collab.run-intent/1"
                    && intent["run_id"] == id
                    && selected.current(&intent)
                    && intent["item_id"] == run["origin_item"]
                    && intent["selection"] == run["selection"]
                    && intent["candidate_oid"] == run["snapshot"]["head"]
                    && intent["case"] == run["case"]
                    && intent["snapshot"] == run["snapshot"])
                    .then(|| time(&intent["observed_at"]))
                    .flatten();
                self.focused(id, &value, start);
            } else {
                let Ok(run) = serde_json::from_value::<RunRecord>(value) else {
                    self.count("unreadable_records");
                    continue;
                };
                if run.validate(id).is_err() {
                    self.count("unreadable_records");
                    continue;
                }
                if !run.matches_batch(&selected.observed.snapshot.batch, selected.digest())
                    || !selected.repositories.contains(run.repo.as_str())
                {
                    continue;
                }
                if run.source != "controlled" {
                    self.count("manual_integration_records");
                    continue;
                }
                let inputs = run.inputs.as_ref().map(|inputs| {
                    json!([
                        domain,
                        run.repo,
                        run.kind,
                        run.selection,
                        run.candidate_oid,
                        run.tree_oid,
                        inputs,
                        run.build,
                        run.allowed_skips
                    ])
                });
                self.execution(domain, id, &run.record_digest, &run.outcome, inputs);
            }
        }
        Ok(())
    }

    fn focused(&mut self, id: &str, value: &Value, start: Option<SystemTime>) {
        let run = &value["result"];
        let inputs = json!([
            "runs",
            run["repo"],
            run["branch"],
            run["selection"],
            run["definition_digest"],
            run["snapshot"],
            run["document_paths"],
            run["case"]
        ]);
        self.execution(
            "runs",
            id,
            value["record_digest"].as_str().unwrap_or_default(),
            run["result"]["execution_outcome"]
                .as_str()
                .unwrap_or_default(),
            Some(inputs),
        );
        for prev in run["supersedes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            self.retries.insert((id.to_owned(), prev.to_owned()));
        }
        if let Some((begin, end)) = start
            .zip(time(&run["observed_at"]))
            .filter(|(begin, end)| begin <= end)
        {
            self.durations.push((begin, end));
        }
    }
}

struct Selection<'a> {
    observed: &'a Observation,
    items: BTreeSet<&'a str>,
    repositories: BTreeSet<&'a str>,
    references: BTreeSet<&'a str>,
}

impl Selection<'_> {
    fn digest(&self) -> &str {
        self.observed
            .manifest_digest
            .strip_prefix("sha256:")
            .unwrap_or_default()
    }
    fn current(&self, run: &Value) -> bool {
        let batch = &self.observed.snapshot.batch;
        run["batch_id"] == batch.batch_id
            && run["revision"] == batch.revision
            && run["manifest_digest"] == self.observed.manifest_digest
    }
    fn item(&self, id: &Value) -> bool {
        id.as_str().is_some_and(|id| self.items.contains(id))
    }
}

// Compute both the sum and the union. The latter excludes idle gaps, unlike
// the overall observation span. Times are reported only for matching pairs.
fn timing(mut spans: Vec<(SystemTime, SystemTime)>) -> Value {
    spans.sort_unstable();
    let Some(&(start, _)) = spans.first() else {
        return json!({"paired_runs":0,"sum_ms":null,"active_ms":null,"span_ms":null});
    };
    let mut sum = std::time::Duration::ZERO;
    let mut active = sum;
    let mut end = start;
    for &(a, b) in &spans {
        sum += b.duration_since(a).unwrap_or_default();
        active += b.duration_since(a.max(end)).unwrap_or_default();
        end = end.max(b);
    }
    json!({"paired_runs":spans.len(),"sum_ms":sum.as_millis(),
        "active_ms":active.as_millis(),
        "span_ms":end.duration_since(start).unwrap_or_default().as_millis()})
}

pub(super) fn recap(entries: &[Value], dir: &Path, observed: &Observation) -> Value {
    let kind = |name: &'static str| entries.iter().filter(move |row| row["kind"] == name);
    let selection = Selection {
        observed,
        items: kind("item").filter_map(|r| r["id"].as_str()).collect(),
        repositories: kind("item").filter_map(|r| r["repo"].as_str()).collect(),
        references: kind("run_reference")
            .filter_map(|r| r["run_id"].as_str())
            .collect(),
    };
    let acknowledged = kind("evidence")
        .filter(|row| row["acknowledged_source"] == "local_review")
        .filter_map(|r| Some((r["item"].as_str()?, r["check_id"].as_str()?)))
        .collect::<BTreeSet<_>>();
    let covered = acknowledged
        .iter()
        .map(|(id, _)| *id)
        .collect::<BTreeSet<_>>();
    let links = kind("run_reference")
        .filter_map(|r| Some((r["item"].as_str()?, r["run_id"].as_str()?)))
        .collect::<BTreeSet<_>>();
    let mut stats = Inventory::default();
    let result = (|| -> Result<(), ()> {
        let dir = checks::storage::directory(dir).map_err(|_| ())?;
        let directory = Directory::open(&dir).map_err(|_| ())?;
        let p1 = dir.join("p1");
        let same = || {
            directory
                .read(&["batch.json"])
                .is_ok_and(|(_, bytes)| run_record::hash(&bytes) == selection.digest())
        };
        let read_token = || {
            let mut token = Vec::new();
            for path in [&["review.json"][..], &["p1", "runs", "epoch.json"][..]] {
                token.push(match directory.read(path) {
                    Ok((_, bytes)) => Some(run_record::hash(&bytes)),
                    Err(RecordError::Missing) => None,
                    Err(_) => return Err(()),
                });
            }
            Ok(token)
        };
        let token = read_token()?;
        if !same() {
            return Err(());
        }
        if !std::fs::symlink_metadata(&p1).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            let root = checks::storage::directory(&p1).map_err(|_| ())?;
            for domain in ["runs", "integration-runs"] {
                stats.scan(&root, &directory, domain, &selection)?;
            }
        }
        if same() && read_token()? == token {
            Ok(())
        } else {
            Err(())
        }
    })();
    let missing = selection
        .references
        .iter()
        .filter(|id| {
            !stats
                .verified
                .contains_key(&("runs".to_string(), id.to_string()))
        })
        .count();
    let complete = missing == 0
        && result.is_ok()
        && !stats.counts.contains_key("unreadable_records")
        && !stats.counts.contains_key("conflicting_identities");
    let focused = stats
        .verified
        .keys()
        .filter(|(domain, _)| domain == "runs")
        .count();
    json!({
        "schema":"ifg.collab.recap/1",
        "scope":"current_manifest_selected_items_and_repositories",
        "deliveries":{"items":selection.items.len(),"acknowledged_items":covered.len(),"acknowledged_checks":acknowledged.len(),
            "stale_items":kind("item").filter(|row|row["verdict"]=="stale").count(),
            "run_references":links.len(),"referenced_runs":selection.references.len()},
        "inventory":{"status":if complete {"observed"}else{"partial"},"limits_or_inputs_changed":result.is_err(),"unverified_references":missing,
            "unreadable":stats.counts.get("unreadable_records").copied().unwrap_or(0),
            "conflicts":stats.counts.get("conflicting_identities").copied().unwrap_or(0)},
        "executions":{"verified":stats.verified.len(),"focused":focused,"integration":stats.verified.len()-focused,
            "outcomes":stats.outcomes,"repeat_executions":stats.counts.get("repeat_executions").copied().unwrap_or(0),
            "incomparable":stats.counts.get("incomparable_executions").copied().unwrap_or(0),
            "manual":stats.counts.get("manual_integration_records").copied().unwrap_or(0),
            "intents_without_result":stats.counts.get("intents_without_result").copied().unwrap_or(0),
            "replacement_links":stats.retries.len()},
        "focused_intervals":timing(stats.durations),
        "unmeasured":{"first_activity_ms":null,"manual_retries":null,"repeated_previews":null,
            "first_conflict_stage":null,"peak_increment_bytes":null,"duplicate_builds":null,
            "reason":"NO_MATCHING_EVENT_OR_MEASUREMENT"}
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn identity_precedes_input_equivalence_and_keeps_execution_domains_separate() {
        let mut stats = Inventory::default();
        let inputs = Some(json!(["runs", "scope-A"]));
        for (id, seal) in [("one", "a"), ("one", "a"), ("two", "b"), ("one", "x")] {
            stats.execution("runs", id, seal, "passed", inputs.clone());
        }
        stats.execution("integration-runs", "one", "c", "failed", None);
        stats.execution(
            "runs",
            "three",
            "d",
            "passed",
            Some(json!(["runs", "scope-B"])),
        );
        assert_eq!(stats.verified.len(), 4);
        assert_eq!(stats.counts["repeat_executions"], 1);
        assert_eq!(stats.counts["incomparable_executions"], 1);
        assert_eq!(stats.counts["conflicting_identities"], 1);
        assert_eq!(stats.outcomes["passed"], 3);
        assert_eq!(stats.outcomes["failed"], 1);
    }

    #[test]
    fn intervals_separate_sum_union_and_span_without_guessing_missing_times() {
        let t = |secs| UNIX_EPOCH + Duration::from_secs(secs);
        let spans = vec![(t(10), t(12)), (t(1), t(6)), (t(2), t(3)), (t(5), t(8))];
        assert_eq!(
            timing(spans),
            json!({"paired_runs":4,"sum_ms":11000,"active_ms":9000,"span_ms":11000})
        );
        assert!(timing(vec![])["span_ms"].is_null());
    }

    #[test]
    fn one_delivery_can_be_acknowledged_for_more_than_one_check() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let bytes = b"{}";
        std::fs::write(root.join("batch.json"), bytes).unwrap();
        let observed = Observation {
            snapshot: Default::default(),
            manifest_digest: format!("sha256:{}", run_record::hash(bytes)),
            evaluated: Value::Null,
            integration: vec![],
        };
        let rows = vec![
            json!({"kind":"item","id":"A2","repo":"cli"}),
            json!({"kind":"item","id":"A3","repo":"cli","verdict":"stale"}),
            json!({"kind":"evidence","item":"A2","check_id":"one","acknowledged_source":"local_review"}),
            json!({"kind":"evidence","item":"A2","check_id":"two","acknowledged_source":"local_review"}),
            json!({"kind":"run_reference","item":"A2","run_id":"shared"}),
            json!({"kind":"run_reference","item":"A3","run_id":"shared"}),
        ];
        let report = recap(&rows, root, &observed);
        let work = &report["deliveries"];
        assert_eq!(work["items"], 2);
        assert_eq!(work["acknowledged_items"], 1);
        assert_eq!(work["acknowledged_checks"], 2);
        assert_eq!(work["run_references"], 2);
        assert_eq!(work["referenced_runs"], 1);
        assert_eq!(report["inventory"]["unverified_references"], 1);
        assert_eq!(report["inventory"]["status"], "partial");
        assert_eq!(report["executions"]["verified"], 0);
        assert!(report["unmeasured"]["first_activity_ms"].is_null());
    }
}
