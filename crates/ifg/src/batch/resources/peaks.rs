use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::batch::observe::records::RecordError;
use crate::batch::run_record::{hash, valid_id};
use crate::batch::Repo;
use crate::error::AppError;

use super::{budget, inventory, usage, value, Context};

const MAX_SAMPLES: usize = 32;
const INPUT_SCHEMA: &str = "ifg.collab.resource-peak-input/1";
const STORE_SCHEMA: &str = "ifg.collab.resource-peaks/1";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Class {
    purpose: String,
    check_type: String,
    build_config: String,
    toolchain: String,
    cache_state: String,
}

impl Class {
    pub fn valid(&self) -> bool {
        [
            &self.purpose,
            &self.check_type,
            &self.build_config,
            &self.toolchain,
            &self.cache_state,
        ]
        .into_iter()
        .all(|label| {
            !label.trim().is_empty() && label.len() <= 128 && !label.chars().any(char::is_control)
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reading {
    observed_at: String,
    available_bytes: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Sample {
    schema: String,
    sample_id: String,
    filesystem: u64,
    class: Class,
    started_at: String,
    finished_at: String,
    readings: Vec<Reading>,
}

impl Sample {
    fn timestamps(&self) -> Option<(SystemTime, SystemTime)> {
        Some((
            budget::instant(&self.started_at)?,
            budget::instant(&self.finished_at)?,
        ))
    }

    fn increment(&self) -> Option<u64> {
        if self.schema != INPUT_SCHEMA
            || !valid_id(&self.sample_id)
            || !self.class.valid()
            || !(3..=128).contains(&self.readings.len())
        {
            return None;
        }
        let (start, finish) = self.timestamps()?;
        let times = self
            .readings
            .iter()
            .map(|entry| budget::instant(&entry.observed_at))
            .collect::<Option<Vec<_>>>()?;
        if start >= finish
            || times[0] > start
            || *times.last()? < finish
            || times.windows(2).any(|pair| {
                pair[1].duration_since(pair[0]).map_or(true, |delta| {
                    delta.is_zero() || delta > Duration::from_secs(60)
                })
            })
        {
            return None;
        }
        let interior = self
            .readings
            .iter()
            .zip(times)
            .filter_map(|(entry, time)| {
                (start < time && time < finish).then_some(entry.available_bytes)
            })
            .min()?;
        let baseline = self.readings.first()?.available_bytes;
        let last = self.readings.last()?.available_bytes;
        (interior < baseline && interior <= last).then(|| baseline - interior)
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Store {
    schema: String,
    batch_id: String,
    repository: String,
    location_digest: String,
    samples: Vec<Sample>,
}

fn binding(ctx: &Context, repo: &Repo) -> Option<String> {
    let root = ctx.root(repo).ok()?;
    let metadata = fs::metadata(&root).ok()?;
    let identity = inventory::file_identity(&metadata)?;
    let batch_identity = inventory::file_identity(&fs::metadata(&ctx.dir).ok()?)?;
    let bytes = serde_json::to_vec(&(
        root,
        identity,
        &ctx.dir,
        batch_identity,
        std::env::consts::OS,
        std::env::consts::ARCH,
    ))
    .ok()?;
    Some(hash(&bytes))
}

fn read(ctx: &Context, repo: &Repo, binding: &str) -> Result<Option<Store>, &'static str> {
    let mut record = match ctx
        .directory
        .read(&["p1", "resources", &repo.id, "peaks.json"])
    {
        Ok((record, _)) => record,
        Err(RecordError::Missing) => return Ok(None),
        Err(_) => return Err("PEAK_HISTORY_UNAVAILABLE"),
    };
    let seal = record
        .as_object_mut()
        .and_then(|value| value.remove("record_digest"));
    let payload = serde_json::to_vec(&record).map_err(|_| "PEAK_HISTORY_INVALID")?;
    if seal.as_ref().and_then(Value::as_str) != Some(hash(&payload).as_str()) {
        return Err("PEAK_HISTORY_INVALID");
    }
    let store: Store = serde_json::from_value(record).map_err(|_| "PEAK_HISTORY_INVALID")?;
    if store.schema != STORE_SCHEMA
        || store.batch_id != ctx.batch.batch_id
        || store.repository != repo.id
        || store.samples.len() > MAX_SAMPLES
        || store
            .samples
            .iter()
            .any(|sample| sample.increment().is_none())
        || store.samples.iter().enumerate().any(|(index, sample)| {
            store.samples[..index]
                .iter()
                .any(|other| sample.sample_id == other.sample_id || overlaps(sample, other))
        })
    {
        return Err("PEAK_HISTORY_INVALID");
    }
    if store.location_digest != binding {
        return Err("PEAK_HISTORY_LOCAL_BINDING_CHANGED");
    }
    Ok(Some(store))
}

fn overlaps(one: &Sample, two: &Sample) -> bool {
    one.filesystem == two.filesystem
        && one.timestamps().zip(two.timestamps()).is_some_and(
            |((start, end), (other_start, other_end))| start < other_end && other_start < end,
        )
}

pub(super) fn collect(
    ctx: &Context,
    repo: &Repo,
    path: &Path,
    summary: bool,
) -> Result<(), AppError> {
    let sample: Sample = budget::read_input(path, "peak sample")?;
    let incremental_bytes = sample.increment().ok_or_else(|| {
        usage("invalid peak sample: a bounded series must cover the measured build and show an interior peak")
    })?;
    let last = sample
        .readings
        .last()
        .and_then(|entry| budget::instant(&entry.observed_at));
    if last.is_none_or(|time| time > SystemTime::now()) {
        return Err(usage("peak sample observations must be in the past"));
    }
    let known = ctx
        .batch
        .items
        .iter()
        .filter(|item| {
            item.repo == repo.id && item.disposition.as_deref().unwrap_or("active") == "active"
        })
        .filter_map(|item| {
            ctx.local.worktrees.get(&item.id).and_then(|path| {
                let root = ctx.checkout(repo, path).ok()?;
                let head = super::git_text(&root, &["symbolic-ref", "--quiet", "HEAD"]).ok()?;
                (head == format!("refs/heads/{}", item.branch)).then_some(root)
            })
        })
        .collect::<std::collections::BTreeSet<_>>();
    let filesystem_matches = known
        .iter()
        .filter_map(|root| inventory::cargo_paths(root))
        .flat_map(|(target, build)| [target, build])
        .filter_map(|path| inventory::resolve(&path))
        .any(|(resolved, existing)| {
            inventory::valid_build_root(ctx, &resolved)
                && fs::metadata(existing)
                    .ok()
                    .filter(|metadata| metadata.is_dir())
                    .and_then(|metadata| inventory::file_identity(&metadata))
                    .is_some_and(|(filesystem, _)| sample.filesystem == filesystem)
        });
    if !filesystem_matches {
        return Err(usage(
            "peak sample filesystem is not a verified local build filesystem for this repository",
        ));
    }
    let location_digest =
        binding(ctx, repo).ok_or_else(|| usage("peak sample local binding unavailable"))?;
    let writer = ctx.writer()?;
    let _lock = writer.lock(".ifg-p1.lock")?;
    ctx.current()?;
    let mut store = read(ctx, repo, &location_digest)
        .map_err(usage)?
        .unwrap_or_else(|| Store {
            schema: STORE_SCHEMA.into(),
            batch_id: ctx.batch.batch_id.clone(),
            repository: repo.id.clone(),
            location_digest,
            ..Store::default()
        });
    if store
        .samples
        .iter()
        .any(|existing| existing.sample_id == sample.sample_id || overlaps(existing, &sample))
    {
        return Err(usage(
            "peak sample ID or measurement interval already recorded for this filesystem",
        ));
    }
    let outcome = json!({
        "schema":"ifg.collab.resource-peak-observation/1","repository":repo.id,"filesystem":sample.filesystem,
        "sample_id":sample.sample_id,"source":"explicit_local_peak_series","incremental_bytes":incremental_bytes,
        "started_at":sample.started_at,"finished_at":sample.finished_at,"sample_count":sample.readings.len(),
    });
    if store.samples.len() == MAX_SAMPLES
        && store.samples.first().is_some_and(|oldest| {
            sample.timestamps().map(|(_, finish)| finish)
                < oldest.timestamps().map(|(_, finish)| finish)
        })
    {
        return Err(usage(
            "peak sample predates the retained measurement history",
        ));
    }
    store.samples.push(sample);
    store
        .samples
        .sort_by_key(|sample| sample.timestamps().map(|(_, finish)| finish));
    if store.samples.len() > MAX_SAMPLES {
        store.samples.remove(0);
    }
    let mut record = value(&store)?;
    record["record_digest"] = json!(hash(
        &serde_json::to_vec(&record).map_err(|_| usage("invalid peak history"))?
    ));
    writer
        .child("p1")?
        .child("resources")?
        .child(&repo.id)?
        .save("peaks.json", &record, true)?;
    if summary {
        println!(
            "{} · peak observation {} · {} bytes",
            repo.id, outcome["sample_id"], incremental_bytes
        );
    } else {
        crate::output::print_json(&outcome);
    }
    Ok(())
}

pub(super) struct History(Option<Store>);

impl History {
    pub fn load(ctx: &Context, repo: &Repo) -> Result<Self, &'static str> {
        let location = binding(ctx, repo).ok_or("PEAK_HISTORY_LOCAL_BINDING_UNAVAILABLE")?;
        read(ctx, repo, &location).map(Self)
    }

    pub fn estimate(&self, filesystem: u64, class: &Class) -> (Option<u64>, usize, Option<&str>) {
        let samples = self
            .0
            .as_ref()
            .into_iter()
            .flat_map(|store| &store.samples)
            .filter(|sample| sample.filesystem == filesystem && &sample.class == class)
            .filter_map(|sample| Some((sample.increment()?, sample.finished_at.as_str())));
        let (count, peak, latest) =
            samples.fold((0, 0, None), |(count, peak, _), (bytes, finished_at)| {
                (count + 1, peak.max(bytes), Some(finished_at))
            });
        ((count >= 3).then_some(peak), count, latest)
    }
}
