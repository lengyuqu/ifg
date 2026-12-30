use super::*;

// The existing submit limit also bounds read-only scans. Open each matching
// record once, even when multiple selected items share its branch.
const SCAN_LIMIT: usize = 4096;

#[derive(Clone, Ord, PartialOrd, Eq, PartialEq)]
pub(super) struct Subject {
    repo: String,
    branch: String,
    head: String,
    selection: String,
}

impl Subject {
    pub(super) fn new(item: &Item, head: &str, selection: &str) -> Self {
        Self {
            repo: item.repo.clone(),
            branch: item.branch.clone(),
            head: head.to_ascii_lowercase(),
            selection: selection.into(),
        }
    }

    fn run(value: &Value) -> Option<Self> {
        Some(Self {
            repo: value["repo"].as_str()?.into(),
            branch: value["branch"].as_str()?.into(),
            head: value["snapshot"]["head"].as_str()?.to_ascii_lowercase(),
            selection: value["selection"].as_str()?.into(),
        })
    }

    fn intent(value: &Value, batch: &Batch) -> Option<Self> {
        let item_id = value["item_id"].as_str()?;
        let item = batch.items.iter().find(|item| item.id == item_id)?;
        Some(Self::new(
            item,
            value["candidate_oid"].as_str()?,
            value["selection"].as_str()?,
        ))
    }
}

#[derive(Default)]
pub(super) struct Inventory {
    pub(super) sealed: BTreeMap<Subject, BTreeMap<String, Sealed>>,
    // Older intents lack a complete input snapshot. A broken result can only
    // be narrowed to the candidate and selection recorded by such an intent.
    broken: BTreeMap<Subject, Vec<Option<Snapshot>>>,
    unfinished: BTreeMap<Subject, BTreeSet<String>>,
}

pub(super) fn epoch(directory: &Directory) -> Result<Option<String>, AppError> {
    Ok(optional_record(directory, &["p1", "runs", "epoch.json"])?.map(|(_, bytes)| digest(&bytes)))
}

impl Inventory {
    pub(super) fn scan(
        path: &Path,
        directory: &Directory,
        batch: &Batch,
        manifest: &str,
        subjects: &BTreeSet<Subject>,
        audit: bool,
    ) -> Result<Self, AppError> {
        let before = optional_record(directory, &["p1", "runs", "epoch.json"])?;
        let latest = before
            .as_ref()
            .and_then(|(value, _)| value["sealed_run"].as_str());
        let p1 = storage::directory(&path.join("p1"))?;
        let path = storage::directory(&p1.join("runs"))?;
        let runs = Directory::open(&path).map_err(|err| err.input("run inventory"))?;
        let mut inventory = Self::default();
        let belongs_to_batch =
            |raw: &Value| raw["batch_id"] == batch.batch_id && raw["manifest_digest"] == manifest;
        // Only retain relevant results and bound their total input size.
        let mut retained_bytes = 0;
        for (index, entry) in runs
            .children()
            .map_err(|err| err.input("run inventory"))?
            .enumerate()
        {
            if index >= SCAN_LIMIT {
                return Err(usage("run inventory exceeds its scan limit"));
            }
            let entry = entry.map_err(|err| err.input("run inventory entry"))?;
            let Some(id) = entry.to_str().filter(|id| record_id(id)) else {
                continue;
            };
            // Intents allow skipping other candidates without opening their results.
            let intent = directory.read(&["p1", "runs", id, "intent.json"]).ok();
            let intended = intent.as_ref().and_then(|(value, _)| {
                (value["schema"] == "ifg.collab.run-intent/1"
                    && value["run_id"] == id
                    && belongs_to_batch(value))
                .then(|| Subject::intent(value, batch))
                .flatten()
            });
            if intended.as_ref().is_some_and(|key| !subjects.contains(key)) {
                continue;
            }
            let result = directory.read(&["p1", "runs", id, "result.json"]);
            if matches!(result, Err(RecordError::Missing)) && latest != Some(id) {
                // An intent can exist before a run finishes or after it is interrupted.
                if audit {
                    if let Some(key) = intended {
                        inventory
                            .unfinished
                            .entry(key)
                            .or_default()
                            .insert(id.into());
                    }
                }
                continue;
            }
            if let Ok((value, bytes)) = result {
                let raw = &value["result"];
                if belongs_to_batch(raw) {
                    if let Some(subject) = Subject::run(raw).filter(|key| subjects.contains(key)) {
                        let snapshot = serde_json::from_value(raw["snapshot"].clone()).ok();
                        match Sealed::validate(value, id, batch, manifest) {
                            Ok(sealed) => {
                                if !sealed.result.eligible || sealed.result.case.is_some() {
                                    continue;
                                }
                                retained_bytes += bytes.len();
                                if retained_bytes > 32 * 1024 * 1024 {
                                    return Err(usage(
                                        "matching run inventory exceeds its size limit",
                                    ));
                                }
                                inventory
                                    .sealed
                                    .entry(subject)
                                    .or_default()
                                    .insert(id.into(), sealed);
                                continue;
                            }
                            Err(_) if intended.is_none() => {
                                inventory.broken.entry(subject).or_default().push(snapshot);
                            }
                            Err(_) => (),
                        }
                    }
                }
            }
            if let Some(key) = intended {
                let (intent, _) = intent.expect("identified intent");
                if intent["case"].is_null() {
                    let snapshot = serde_json::from_value(intent["snapshot"].clone()).ok();
                    inventory.broken.entry(key).or_default().push(snapshot);
                }
            }
        }
        let before = before.map(|(_, bytes)| digest(&bytes));
        if epoch(directory)? != before {
            return Err(changed());
        }
        Ok(inventory)
    }

    pub(super) fn unfinished_ids<'a>(
        &'a self,
        subjects: &'a BTreeSet<Subject>,
    ) -> impl Iterator<Item = &'a str> {
        subjects
            .iter()
            .filter_map(|key| self.unfinished.get(key))
            .flatten()
            .map(String::as_str)
    }

    pub(super) fn broken_for(&self, subject: &Subject, snapshot: &Snapshot) -> bool {
        self.broken.get(subject).is_some_and(|broken| {
            broken
                .iter()
                .any(|record| record.as_ref().is_none_or(|record| record == snapshot))
        })
    }
}
