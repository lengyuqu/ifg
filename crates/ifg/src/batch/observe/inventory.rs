//! List plans beneath an explicit directory without observing delivery state.
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::Path;

use serde::Serialize;

use crate::error::AppError;

use super::records::{parse_manifest, Directory, RecordError};

const MAX_CHILDREN: usize = 200;

#[derive(Serialize)]
pub(crate) struct BatchList {
    pub items: Vec<BatchListItem>,
    pub scan_complete: bool,
    pub issues: Vec<BatchListIssue>,
}

#[derive(Serialize)]
pub(crate) struct BatchListItem {
    pub directory: String,
    pub batch_id: String,
    pub revision: u64,
    pub title: String,
    pub repo_aliases: Vec<String>,
    pub group_count: usize,
    pub required_item_count: usize,
    pub conflict: bool,
}

#[derive(Serialize)]
pub(crate) struct BatchListIssue {
    pub directory: Option<String>,
    pub reason: &'static str,
}

pub(crate) fn list(root: &Path) -> Result<BatchList, AppError> {
    let root = Directory::open(root).map_err(|error| match error {
        RecordError::Missing => AppError::NotFound("batch list root was not found".into()),
        _ => AppError::Io("could not open the batch list root directory".into()),
    })?;
    let entries = root
        .children()
        .map_err(|_| AppError::Io("could not enumerate the batch list root directory".into()))?;
    let mut children = Vec::new();
    for entry in entries {
        children.push(entry.map_err(|_| {
            AppError::Io("could not enumerate the batch list root directory".into())
        })?);
        if children.len() > MAX_CHILDREN {
            return Err(AppError::BatchScanLimit);
        }
    }
    children.sort_unstable();
    let mut items = Vec::new();
    let mut issues = Vec::new();
    for name in children {
        let batch = match root.read(&[name.as_os_str(), OsStr::new("batch.json")]) {
            Ok((value, _)) => parse_manifest(value).map_err(|_| "INVALID_MANIFEST"),
            Err(RecordError::Missing) => continue,
            Err(RecordError::Unavailable) => Err("MANIFEST_UNREADABLE"),
            Err(RecordError::Invalid) => Err("INVALID_MANIFEST"),
        };
        let Ok(directory) = name.into_string() else {
            issues.push(BatchListIssue {
                directory: None,
                reason: "INVALID_DIRECTORY_NAME",
            });
            continue;
        };
        match batch {
            Ok(batch) => {
                let active = || {
                    batch
                        .items
                        .iter()
                        .filter(|item| item.disposition.as_deref().unwrap_or("active") == "active")
                };
                let group_count = active()
                    .map(|item| item.group.as_str())
                    .collect::<BTreeSet<_>>()
                    .len();
                let required_item_count = active().filter(|item| item.required).count();
                items.push(BatchListItem {
                    directory,
                    batch_id: batch.batch_id,
                    revision: batch.revision,
                    title: batch.title,
                    repo_aliases: batch.repos.into_iter().map(|repo| repo.id).collect(),
                    group_count,
                    required_item_count,
                    conflict: false,
                });
            }
            Err(reason) => issues.push(BatchListIssue {
                directory: Some(directory),
                reason,
            }),
        }
    }
    items.sort_unstable_by(|a, b| {
        (&a.batch_id, Reverse(a.revision), &a.directory).cmp(&(
            &b.batch_id,
            Reverse(b.revision),
            &b.directory,
        ))
    });
    for index in 1..items.len() {
        let previous = &items[index - 1];
        let current = &items[index];
        if previous.batch_id == current.batch_id && previous.revision == current.revision {
            items[index - 1].conflict = true;
            items[index].conflict = true;
        }
    }
    Ok(BatchList {
        items,
        scan_complete: issues.is_empty(),
        issues,
    })
}
