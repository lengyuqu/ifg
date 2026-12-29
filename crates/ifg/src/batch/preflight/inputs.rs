use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::super::changes::{git, git_path, revision};
use super::super::observe::git::authorized_transport;
use super::super::observe::records::{self, full_oid, Directory, Local, RecordError};
use super::super::{Batch, Item, Repo};
use crate::error::AppError;

pub(in crate::batch) fn active(item: &Item) -> bool {
    item.disposition.as_deref().unwrap_or("active") == "active"
}

fn field<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name)?.as_str()
}

#[derive(Default)]
pub(in crate::batch) struct Delivery {
    pub candidate: Option<String>,
    pub problem: Option<&'static str>,
}

pub(in crate::batch) fn deliveries(
    directory: &Directory,
    batch: &Batch,
) -> Result<BTreeMap<String, Delivery>, AppError> {
    let Some(review) = directory.optional("review.json")? else {
        return Ok(BTreeMap::new());
    };
    let selections = records::selections(&review, batch)?;
    let review_revision = review["revision"].as_u64().filter(|revision| {
        (1..=batch.revision).contains(revision)
            && field(&review, "batch_id") == Some(batch.batch_id.as_str())
            && review["acknowledgements"].is_array()
    });
    Ok(batch
        .items
        .iter()
        .filter(|item| active(item))
        .map(|item| {
            let observed = match (review_revision, selections.get(item.id.as_str())) {
                (None, _) => Err("REVIEW_INVALID"),
                (_, None) => Ok(None),
                (_, Some(None)) => Err("DELIVERY_SELECTION_CONFLICT"),
                (Some(revision), Some(Some(selection))) => {
                    delivery(directory, batch, item, revision, selection).map(Some)
                }
            };
            let delivery = match observed {
                Ok(candidate) => Delivery {
                    candidate,
                    problem: None,
                },
                Err(code) => Delivery {
                    candidate: None,
                    problem: Some(code),
                },
            };
            (item.id.clone(), delivery)
        })
        .collect())
}

fn delivery(
    directory: &Directory,
    batch: &Batch,
    item: &Item,
    review_revision: u64,
    selection: &Value,
) -> Result<String, &'static str> {
    let attempt = field(selection, "attempt_id").ok_or("DELIVERY_INVALID")?;
    let oid = field(selection, "candidate_oid")
        .filter(|oid| full_oid(oid))
        .ok_or("DELIVERY_INVALID")?;
    let expected_digest = field(selection, "delivery_digest").ok_or("DELIVERY_INVALID")?;
    let (delivery, bytes) = directory
        .read(&["deliveries", &item.id, &format!("{attempt}.json")])
        .map_err(|error| match error {
            RecordError::Missing => "DELIVERY_RECORD_MISSING",
            RecordError::Invalid => "DELIVERY_INVALID",
            RecordError::Unavailable => "DELIVERY_UNAVAILABLE",
        })?;
    let digest = format!("{:x}", Sha256::digest(bytes));
    if field(&delivery, "schema") != Some("ifg.collab.delivery/1")
        || field(&delivery, "batch_id") != Some(batch.batch_id.as_str())
        || field(&delivery, "item_id") != Some(item.id.as_str())
        || field(&delivery, "attempt_id") != Some(attempt)
        || !field(&delivery, "candidate_oid").is_some_and(|actual| actual.eq_ignore_ascii_case(oid))
        || !delivery["revision"]
            .as_u64()
            .is_some_and(|revision| (1..=review_revision).contains(&revision))
        || !delivery["evidence"].is_array()
        || !digest.eq_ignore_ascii_case(
            expected_digest
                .strip_prefix("sha256:")
                .unwrap_or(expected_digest),
        )
    {
        return Err("DELIVERY_DIGEST_OR_SCOPE_MISMATCH");
    }
    Ok(oid.to_ascii_lowercase())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrderFile {
    schema: String,
    repos: BTreeMap<String, Vec<OrderEntry>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(in crate::batch) enum OrderEntry {
    Item(String),
    Pinned(PinnedEntry),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::batch) struct PinnedEntry {
    item: String,
    oid: String,
}

impl OrderEntry {
    pub(in crate::batch) fn item(&self) -> &str {
        match self {
            Self::Item(item) => item,
            Self::Pinned(entry) => &entry.item,
        }
    }

    pub(in crate::batch) fn oid(&self) -> Option<&str> {
        match self {
            Self::Item(_) => None,
            Self::Pinned(entry) => Some(&entry.oid),
        }
    }
}

pub(in crate::batch) struct Order {
    pub source: &'static str,
    pub repos: BTreeMap<String, Vec<OrderEntry>>,
}

impl Order {
    pub(in crate::batch) fn load(
        directory: &Directory,
        batch: &Batch,
        explicit: Option<&Path>,
    ) -> Result<Self, AppError> {
        let (source, contents) = match explicit {
            Some(path) => {
                let parent = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                let name = path
                    .file_name()
                    .ok_or_else(|| AppError::Usage("expected a preflight order file".into()))?;
                let directory = Directory::open(parent).map_err(|error| error.input("order"))?;
                let (contents, _) = directory
                    .read(&[name])
                    .map_err(|error| error.input("order"))?;
                ("explicit", Some(contents))
            }
            None => match directory.read(&["p1", "order.json"]) {
                Ok((contents, _)) => ("prepared", Some(contents)),
                Err(RecordError::Missing) => ("manifest", None),
                Err(error) => return Err(error.input("p1/order.json")),
            },
        };
        let Some(contents) = contents else {
            let mut branches = BTreeSet::new();
            let mut repos = BTreeMap::<_, Vec<_>>::new();
            for item in batch.items.iter().filter(|item| active(item)) {
                if branches.insert((&item.repo, &item.branch)) {
                    repos
                        .entry(item.repo.clone())
                        .or_default()
                        .push(OrderEntry::Item(item.id.clone()));
                }
            }
            return Ok(Self { source, repos });
        };
        let file: OrderFile = serde_json::from_value(contents)
            .map_err(|_| AppError::Usage("invalid preflight order structure".into()))?;
        if file.schema != "ifg.collab.preflight-order/1" {
            return Err(AppError::Usage("unsupported preflight order schema".into()));
        }
        for (repo, entries) in &file.repos {
            if !batch.repos.iter().any(|record| record.id == *repo) {
                return Err(AppError::Usage(
                    "preflight order names an unknown repository".into(),
                ));
            }
            let mut branches = BTreeSet::new();
            for entry in entries {
                let item = batch
                    .items
                    .iter()
                    .find(|item| active(item) && item.id == entry.item() && item.repo == *repo)
                    .ok_or_else(|| {
                        AppError::Usage(
                    "preflight order contains an inactive, unknown or cross-repository item".into(),
                )
                    })?;
                if !branches.insert(&item.branch) || entry.oid().is_some_and(|oid| !full_oid(oid)) {
                    return Err(AppError::Usage(
                        "preflight order contains a repeated branch or invalid OID".into(),
                    ));
                }
            }
        }
        Ok(Self {
            source,
            repos: file.repos,
        })
    }
}

#[derive(PartialEq, Eq)]
pub(in crate::batch) struct Checkout {
    pub root: PathBuf,
    pub head: String,
}

#[derive(PartialEq, Eq)]
pub(in crate::batch) struct ObservedItem {
    pub local: Option<String>,
    pub cached_remote: Option<String>,
    pub checkout: Result<Option<Checkout>, &'static str>,
}

impl ObservedItem {
    pub(in crate::batch) fn current<'a>(&'a self, item: &Item) -> Option<&'a str> {
        if item.delivery == "remote" {
            self.cached_remote.as_deref().or(self.local.as_deref())
        } else {
            self.local.as_deref()
        }
    }
}

#[derive(PartialEq, Eq)]
pub(in crate::batch) struct ObservedRepo {
    pub root: PathBuf,
    common: PathBuf,
    remote_url: String,
    local_target: Option<String>,
    cached_target: Option<String>,
    pub target_ref: String,
    pub target: Option<String>,
    pub target_is_cached: bool,
    pub items: BTreeMap<String, ObservedItem>,
}

impl ObservedRepo {
    pub(in crate::batch) fn read(
        repo: &Repo,
        items: &[&Item],
        local: &Local,
    ) -> Result<Self, &'static str> {
        let binding = local.repos.get(&repo.id).ok_or("REPO_UNBOUND")?;
        let root = std::fs::canonicalize(&binding.root).map_err(|_| "REPO_UNAVAILABLE")?;
        let common = git_path(&root, "--git-common-dir").map_err(|_| "REPO_UNAVAILABLE")?;
        let is_checkout = git_path(&root, "--show-toplevel").ok().as_ref() == Some(&root);
        if !is_checkout
            && (root != common
                || git(&root, &["rev-parse", "--is-bare-repository"])
                    .and_then(|output| output.text())
                    .ok()
                    .as_deref()
                    != Some("true"))
        {
            return Err("REPO_UNAVAILABLE");
        }
        let remote_url = git(&root, &["remote", "get-url", &binding.remote])
            .and_then(|output| output.text())
            .map_err(|_| "REPO_REMOTE_UNAVAILABLE")?;
        authorized_transport(repo, &remote_url, true)?;

        let remote_prefix = format!("refs/remotes/{}", binding.remote);
        let track_target = format!(
            "{remote_prefix}/{}",
            repo.target_ref
                .strip_prefix("refs/heads/")
                .ok_or("TARGET_REF_INVALID")?
        );
        let local_target = revision(&root, &repo.target_ref);
        let cached_target = revision(&root, &track_target);
        let expects_remote = items
            .iter()
            .any(|item| item.delivery == "remote" || item.require_remote_for_combine);
        let target_is_cached =
            cached_target.is_some() && (expects_remote || local_target.is_none());
        let (target_ref, target) = if target_is_cached {
            (track_target, cached_target.clone())
        } else {
            (repo.target_ref.clone(), local_target.clone())
        };
        let items = items
            .iter()
            .map(|item| {
                let branch = format!("refs/heads/{}", item.branch);
                let tracked = format!("{remote_prefix}/{}", item.branch);
                let checkout = local
                    .worktrees
                    .get(&item.id)
                    .map(|path| checkout(path, &common, &branch))
                    .transpose();
                let reading = ObservedItem {
                    local: revision(&root, &branch),
                    cached_remote: revision(&root, &tracked),
                    checkout,
                };
                (item.id.clone(), reading)
            })
            .collect();
        Ok(Self {
            root,
            common,
            remote_url,
            local_target,
            cached_target,
            target_ref,
            target,
            target_is_cached,
            items,
        })
    }
}

fn checkout(path: &Path, common: &Path, branch: &str) -> Result<Checkout, &'static str> {
    let root = std::fs::canonicalize(path).map_err(|_| "WORKTREE_UNAVAILABLE")?;
    if git_path(&root, "--git-common-dir").ok().as_deref() != Some(common)
        || git_path(&root, "--show-toplevel").ok().as_ref() != Some(&root)
    {
        return Err("WORKTREE_REPO_MISMATCH");
    }
    let reference = git(&root, &["symbolic-ref", "--quiet", "HEAD"])
        .and_then(|output| output.text())
        .map_err(|_| "WORKTREE_WRONG_BRANCH")?;
    if reference != branch {
        return Err("WORKTREE_WRONG_BRANCH");
    }
    let head = revision(&root, "HEAD").ok_or("WORKTREE_HEAD_UNAVAILABLE")?;
    Ok(Checkout { root, head })
}
