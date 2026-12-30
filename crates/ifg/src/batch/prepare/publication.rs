//! Advance an already prepared batch without running Git actions again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{changed, digest, files, plan::Plan, Prepared, Saved};
use crate::batch::dispatch::{self, PublishedBindings};
use crate::batch::observe::records::{parse_manifest, Directory, RecordError};
use crate::error::AppError;

const MANIFEST: &str = "batch.json";
const PLAN: &str = "p1/plan.json";

pub(in crate::batch) struct Transition {
    pub(super) prepared: Prepared,
    origin: Saved,
    latest: Option<Saved>,
    previous: BTreeMap<PathBuf, Option<Vec<u8>>>,
}

fn archive(root: &Path, plan_digest: &str, batch_id: &str) -> Result<Saved, AppError> {
    let hash = plan_digest
        .strip_prefix("sha256:")
        .filter(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| changed("the publication has an invalid preparation digest"))?;
    let path = root.join("p1/plans").join(format!("{hash}.json"));
    Saved::read(&path, batch_id)?
        .filter(|plan| plan.plan_digest == plan_digest)
        .ok_or_else(|| changed("the publication's previous preparation plan is missing"))
}

impl Transition {
    pub(in crate::batch) fn load(
        root: &Path,
        batch_id: &str,
        revision: u64,
        source: Option<&str>,
        bindings: &PublishedBindings,
        manifest_bytes: &[u8],
    ) -> Result<Option<Self>, AppError> {
        let latest = Saved::read(&root.join(PLAN), batch_id)?;
        let origin = match (source, &latest) {
            (Some(hash), _) => archive(root, hash, batch_id)?,
            (None, Some(plan)) if plan.revision == revision => {
                archive(root, &plan.plan_digest, batch_id)?
            }
            (None, Some(plan)) if revision.checked_add(1) == Some(plan.revision) => archive(
                root,
                plan.previous_plan
                    .as_deref()
                    .ok_or_else(|| changed("the published plan has no predecessor"))?,
                batch_id,
            )?,
            (None, None) if !files::dir(&root.join("p1/plans"), false)? => return Ok(None),
            _ => {
                return Err(changed(
                    "the persisted preparation revision differs from dispatch",
                ))
            }
        };
        let mut plan: Plan = serde_json::from_value(origin.plan.clone())
            .map_err(|_| changed("the archived preparation plan is invalid"))?;
        if origin.revision != revision || plan.batch != root {
            return Err(changed(
                "the archived preparation plan belongs to another revision or batch",
            ));
        }
        plan.manifest = bindings.manifest(plan.manifest, revision)?;
        if PublishedBindings::bytes(&plan.manifest)? != manifest_bytes {
            return Err(changed(
                "the published manifest differs from the prepared batch",
            ));
        }
        let batch = parse_manifest(plan.manifest.clone())?;
        let mut prepared = Prepared::from_plan(plan, batch)?;
        prepared
            .files
            .insert(PathBuf::from(MANIFEST), manifest_bytes.to_vec());
        if let Some(saved) = &latest {
            let valid = if saved.plan_digest == origin.plan_digest {
                same_prepared_files(saved, &origin)
            } else {
                saved.plan_digest == prepared.digest
                    && saved.previous_plan.as_deref() == Some(&origin.plan_digest)
                    && saved.previous_outputs == origin.outputs
                    && saved.outputs
                        == prepared
                            .files
                            .iter()
                            .map(|(path, bytes)| (path.clone(), digest(bytes)))
                            .collect()
            };
            if !valid {
                return Err(changed(
                    "the persisted preparation plan differs from the dispatch revision",
                ));
            }
        }
        let mut previous = BTreeMap::new();
        for (name, expected) in &prepared.files {
            let path = root.join(name);
            files::check_spelling(&path)?;
            let current = files::bytes(&path)?;
            if current.as_ref().is_some_and(|bytes| {
                bytes != expected && origin.outputs.get(name) != Some(&digest(bytes))
            }) {
                return Err(changed(format!(
                    "managed output changed at {}",
                    path.display()
                )));
            }
            previous.insert(name.clone(), current);
        }
        Ok(Some(Self {
            prepared,
            origin,
            latest,
            previous,
        }))
    }

    pub(in crate::batch) fn origin_digest(&self) -> &str {
        &self.origin.plan_digest
    }

    pub(in crate::batch) fn apply(&self, writes: &mut bool) -> Result<(), AppError> {
        let root = &self.prepared.plan.batch;
        let current = self.prepared.saved()?;
        if current != self.latest {
            return Err(changed(
                "the persisted preparation plan changed before publication",
            ));
        }
        if current
            .as_ref()
            .is_none_or(|saved| saved.plan_digest != self.prepared.digest)
        {
            self.prepared.save(Some(&self.origin), writes)?;
        }
        // The journal already confirms the new revision. Its predecessor and
        // destination hashes identify the files that can be resumed safely.
        let manifest = Path::new(MANIFEST);
        for (name, content) in self
            .prepared
            .files
            .get_key_value(manifest)
            .into_iter()
            .chain(
                self.prepared
                    .files
                    .iter()
                    .filter(|(name, _)| name.as_path() != manifest),
            )
        {
            let previous = &self.previous[name];
            if previous.as_ref() == Some(content) {
                continue;
            }
            let path = root.join(name);
            files::dir(path.parent().expect("record parent"), true)?;
            files::publish(&path, content, previous.as_deref())?;
            *writes = true;
        }
        Ok(())
    }
}

pub(super) fn for_prepare(requested: &Prepared) -> Result<Option<Transition>, AppError> {
    let root = &requested.plan.batch;
    let Some(confirmed) = dispatch::confirmed_revision(root, &requested.batch)? else {
        return Ok(None);
    };
    let Some(transition) = Transition::load(
        root,
        &requested.batch.batch_id,
        confirmed.revision - 1,
        confirmed.previous_prepare_digest.as_deref(),
        &confirmed.bindings,
        &confirmed.manifest_bytes,
    )?
    else {
        return Ok(None);
    };
    let mut spec_plan = requested.value.clone();
    let manifest = spec_plan["manifest"].take();
    if manifest != transition.origin.plan["manifest"]
        && manifest != transition.prepared.plan.manifest
    {
        return Err(changed(
            "the specification differs from the confirmed platform revision",
        ));
    }
    let mut approved = transition.origin.plan.clone();
    approved["manifest"] = Value::Null;
    // The live target can advance after the worktrees are prepared. The
    // publication retains the original target and the same Git identities.
    if let (Some(repos), Some(original)) = (
        spec_plan["repos"].as_object_mut(),
        approved["repos"].as_object(),
    ) {
        for (id, repo) in repos {
            repo["target"] = original[id]["target"].clone();
        }
    }
    if spec_plan != approved {
        return Err(changed(
            "the specification changes the previously prepared resources",
        ));
    }
    Ok(Some(transition))
}

/// A plain manifest can be dispatched without a prepare plan. Once a
/// preparation plan exists, all of its published artifacts must agree.
pub(in crate::batch) fn complete(
    directory: &Directory,
    batch_id: &str,
    revision: u64,
    manifest_digest: &str,
    source: Option<&str>,
) -> bool {
    let saved = match directory.read(&["p1", "plan.json"]) {
        Ok((value, _)) => Saved::parse(value, batch_id),
        Err(RecordError::Missing) => return source.is_none(),
        Err(_) => return false,
    };
    saved.is_ok_and(|saved| {
        saved.revision == revision
            && source.is_none_or(|digest| saved.previous_plan.as_deref() == Some(digest))
            && saved
                .outputs
                .get(Path::new(MANIFEST))
                .is_some_and(|hash| manifest_digest.strip_prefix("sha256:") == Some(hash))
            && saved.outputs.iter().all(|(path, hash)| {
                let components: Vec<_> = path
                    .components()
                    .map_while(|part| match part {
                        std::path::Component::Normal(name) => Some(name),
                        _ => None,
                    })
                    .collect();
                !components.is_empty()
                    && components.len() == path.components().count()
                    && directory
                        .read_bytes(&components)
                        .is_ok_and(|bytes| digest(&bytes) == *hash)
            })
    })
}

pub(in crate::batch) fn source_digest(
    root: &Path,
    batch_id: &str,
    revision: u64,
    manifest_digest: &str,
) -> Result<Option<String>, AppError> {
    let Some(saved) = Saved::read(&root.join(PLAN), batch_id)? else {
        if files::dir(&root.join("p1/plans"), false)? {
            return Err(changed("the previously prepared plan is missing"));
        }
        return Ok(None);
    };
    if saved.revision != revision
        || saved.outputs.get(Path::new(MANIFEST)).map(String::as_str)
            != manifest_digest.strip_prefix("sha256:")
    {
        return Err(changed(
            "the persisted preparation plan differs from the dispatch manifest",
        ));
    }
    let archived = archive(root, &saved.plan_digest, batch_id)?;
    if !same_prepared_files(&saved, &archived) {
        return Err(changed(
            "the persisted preparation plan differs from its archive",
        ));
    }
    Ok(Some(saved.plan_digest))
}

fn same_prepared_files(current: &Saved, archived: &Saved) -> bool {
    current.plan_digest == archived.plan_digest
        && current.outputs == archived.outputs
        && current.previous_outputs == archived.previous_outputs
        && current.previous_plan == archived.previous_plan
}
