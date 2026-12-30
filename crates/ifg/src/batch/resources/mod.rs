//! Explicit resource inventory for trusted local batch bindings.
mod advice;
mod budget;
mod inventory;
mod peaks;
mod snapshot;

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use crate::batch::checks::storage::{self, Writer};
use crate::batch::observe::git::authorized_transport;
use crate::batch::observe::records::{self, Directory, Local, RecordError};
use crate::batch::run_record::hash;
use crate::batch::{changes, Batch, Repo};
use crate::cli::resources_args::Commands;
use crate::error::AppError;

pub(crate) use snapshot::snapshot_summary;

impl Commands {
    pub async fn run(&self, _cli: &crate::cli::Cli) -> Result<(), AppError> {
        match self {
            Self::Resources(args) => inventory::run(args),
            Self::Runs(args) => super::runs::run(args),
        }
    }
}

pub(super) struct Context {
    pub dir: PathBuf,
    pub directory: Directory,
    pub batch: Batch,
    pub manifest_digest: String,
    pub local: Local,
    local_digest: Option<String>,
}

impl Context {
    pub fn open(dir: &Path) -> Result<Self, AppError> {
        let dir = storage::directory(dir)?;
        let directory = Directory::open(&dir).map_err(|err| err.input("batch directory"))?;
        let (manifest, bytes) = directory
            .read(&["batch.json"])
            .map_err(|err| err.input("batch.json"))?;
        let batch = records::parse_manifest(manifest)?;
        let local_digest = local_digest(&directory)?;
        let local = Local::load(&directory, &batch)?;
        let context = Self {
            dir,
            directory,
            batch,
            manifest_digest: hash(&bytes),
            local,
            local_digest,
        };
        context.current()?;
        Ok(context)
    }

    pub fn current(&self) -> Result<(), AppError> {
        let (_, bytes) = self
            .directory
            .read(&["batch.json"])
            .map_err(|err| err.input("batch.json"))?;
        if hash(&bytes) != self.manifest_digest
            || local_digest(&self.directory)? != self.local_digest
        {
            return Err(usage("BATCH_CHANGED: batch.json or local.json changed"));
        }
        Ok(())
    }

    pub fn repo(&self, id: &str) -> Result<&Repo, AppError> {
        self.batch
            .repos
            .iter()
            .find(|repo| repo.id == id)
            .ok_or_else(|| AppError::NotFound("repository is absent from the batch".into()))
    }

    pub fn root(&self, repo: &Repo) -> Result<PathBuf, AppError> {
        let binding = self
            .local
            .repos
            .get(&repo.id)
            .ok_or_else(|| usage("REPO_UNBOUND: bind the repository in local.json"))?;
        let root = storage::directory(&binding.root)?;
        let remote = git_text(&root, &["remote", "get-url", "--", &binding.remote])?;
        authorized_transport(repo, &remote, true).map_err(usage)?;
        let common =
            changes::git_path(&root, "--git-common-dir").map_err(|_| usage("REPO_UNAVAILABLE"))?;
        if changes::git_path(&root, "--show-toplevel").ok().as_ref() != Some(&root)
            && (root != common
                || git_text(&root, &["rev-parse", "--is-bare-repository"])? != "true")
        {
            return Err(usage(
                "REPO_IDENTITY_MISMATCH: expected the bound repository root",
            ));
        }
        Ok(root)
    }

    pub fn checkout(&self, repo: &Repo, path: &Path) -> Result<PathBuf, AppError> {
        let root = self.root(repo)?;
        let path = storage::directory(path)?;
        if path.starts_with(&self.dir) || self.dir.starts_with(&path) {
            return Err(usage(
                "batch records and checkout must use separate directory trees",
            ));
        }
        let common =
            changes::git_path(&root, "--git-common-dir").map_err(|_| usage("REPO_UNAVAILABLE"))?;
        if changes::git_path(&path, "--git-common-dir").ok().as_ref() != Some(&common)
            || changes::git_path(&path, "--show-toplevel").ok().as_ref() != Some(&path)
        {
            return Err(usage(
                "WORKTREE_BINDING_MISMATCH: checkout differs from the bound repository",
            ));
        }
        Ok(path)
    }

    pub fn writer(&self) -> Result<Writer, AppError> {
        Writer::open(&self.dir)
    }
}

fn local_digest(directory: &Directory) -> Result<Option<String>, AppError> {
    match directory.read(&["local.json"]) {
        Ok((_, bytes)) => Ok(Some(hash(&bytes))),
        Err(RecordError::Missing) => Ok(None),
        Err(err) => Err(err.input("local.json")),
    }
}

pub(super) fn git_text(root: &Path, args: &[&str]) -> Result<String, AppError> {
    changes::git(root, args)
        .and_then(|output| output.text())
        .map_err(|_| usage("GIT_FACT_UNAVAILABLE: cannot verify the local checkout"))
}

pub(super) fn usage(message: &str) -> AppError {
    AppError::Usage(message.into())
}

pub(super) fn now() -> Result<String, AppError> {
    crate::time::format_rfc3339(SystemTime::now()).ok_or_else(|| usage("local time is unavailable"))
}

pub(super) fn value<T: serde::Serialize>(record: &T) -> Result<Value, AppError> {
    serde_json::to_value(record).map_err(|_| usage("cannot serialize the collaboration record"))
}
