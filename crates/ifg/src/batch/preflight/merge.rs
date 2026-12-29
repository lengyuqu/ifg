use std::collections::BTreeSet;
use std::path::Path;

use serde::Serialize;

use super::super::changes::{
    copy_if_present, diff_paths, git, has_custom_attributes, init_bare, nul_records, GitFailure,
};
use crate::batch::observe::records::full_oid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::batch) enum Status {
    Clean,
    Conflict,
    Unknown,
    NotRun,
}

#[derive(Serialize)]
pub(in crate::batch) struct Merge {
    pub status: Status,
    pub reason: &'static str,
    pub left_oid: String,
    pub right_oid: String,
    pub merge_bases: Vec<String>,
    pub conflict_paths: Vec<String>,
    pub result_oid: Option<String>,
    pub result_tree: Option<String>,
    // Only meaningful within the isolated object store during reconciliation.
    #[serde(skip)]
    pub conflict_tree: Option<String>,
}

impl Merge {
    pub(in crate::batch) fn unavailable(
        left: &str,
        right: &str,
        status: Status,
        reason: &'static str,
    ) -> Self {
        Self {
            status,
            reason,
            left_oid: left.to_owned(),
            right_oid: right.to_owned(),
            merge_bases: Vec::new(),
            conflict_paths: Vec::new(),
            result_oid: None,
            result_tree: None,
            conflict_tree: None,
        }
    }
}

pub(in crate::batch) fn failure(error: GitFailure) -> &'static str {
    match error {
        GitFailure::Timeout => "GIT_TIMEOUT",
        GitFailure::DiskFull => "TEMP_STORAGE_FULL",
        GitFailure::OutputTooLarge => "GIT_OUTPUT_LIMIT",
        GitFailure::Unavailable => "GIT_DATA_OR_CAPABILITY_UNAVAILABLE",
    }
}

pub(in crate::batch) struct Isolated {
    directory: tempfile::TempDir,
    custom_default: bool,
}

impl Isolated {
    pub(in crate::batch) fn open(root: &Path, oid: &str) -> Result<Self, &'static str> {
        if git(root, &["rev-parse", "--is-shallow-repository"])
            .and_then(|output| output.text())
            .map_err(failure)?
            != "false"
        {
            return Err("SHALLOW_HISTORY");
        }
        let directory = tempfile::tempdir().map_err(|error| failure(GitFailure::from_io(error)))?;
        let destination = directory.path().to_str().ok_or("TEMP_PATH_UNAVAILABLE")?;
        init_bare(root, destination, oid).map_err(failure)?;
        // Attributes in the common Git directory work for linked worktrees too.
        let attributes = git(
            root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "info/attributes",
            ],
        )
        .and_then(|output| output.text())
        .map_err(failure)?;
        copy_if_present(
            Path::new(&attributes),
            &directory.path().join("info/attributes"),
        )
        .map_err(failure)?;
        let configured = git(
            root,
            &[
                "config",
                "--name-only",
                "--get-regexp",
                r"^(merge\.(default|renormalize)|merge\.(text|binary|union)\.driver|core\.attributesfile)$",
            ],
        )
        .map_err(failure)?;
        let custom_default = match configured.status.code() {
            Some(0) => true,
            Some(1) => false,
            _ => return Err(failure(configured.failure())),
        };
        Ok(Self {
            directory,
            custom_default,
        })
    }

    pub(in crate::batch) fn path(&self) -> &Path {
        self.directory.path()
    }

    pub(in crate::batch) fn bases(
        &self,
        left: &str,
        right: &str,
    ) -> Result<Vec<String>, &'static str> {
        let result = git(self.path(), &["merge-base", "--all", left, right]).map_err(failure)?;
        if result.status.code() == Some(1) && result.stdout.is_empty() {
            return Ok(Vec::new());
        }
        let mut bases = result
            .text()
            .map_err(failure)?
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if bases.is_empty() || bases.iter().any(|oid| !full_oid(oid)) {
            return Err("MERGE_BASE_UNAVAILABLE");
        }
        bases.sort_unstable();
        Ok(bases)
    }

    pub(in crate::batch) fn tree(&self, oid: &str) -> Result<String, &'static str> {
        git(
            self.path(),
            &["rev-parse", "--verify", &format!("{oid}^{{tree}}")],
        )
        .and_then(|output| output.text())
        .map_err(failure)
        .and_then(|tree| {
            full_oid(&tree)
                .then_some(tree)
                .ok_or("RESULT_TREE_UNAVAILABLE")
        })
    }

    pub(in crate::batch) fn simulate(&self, left: &str, right: &str, commit: bool) -> Merge {
        let mut outcome = Merge::unavailable(left, right, Status::Unknown, "MERGE_UNAVAILABLE");
        let result = self.simulate_inner(&mut outcome, commit);
        if let Err(reason) = result {
            outcome.reason = reason;
        }
        outcome
    }

    fn simulate_inner(&self, outcome: &mut Merge, commit: bool) -> Result<(), &'static str> {
        let (left, right) = (outcome.left_oid.as_str(), outcome.right_oid.as_str());
        outcome.merge_bases = self.bases(left, right)?;
        let base = match outcome.merge_bases.as_slice() {
            [] => return Err("NO_COMMON_ANCESTOR"),
            [base] => base,
            _ => return Err("MULTIPLE_MERGE_BASES"),
        };
        if base == right || base == left {
            let (oid, reason) = if base == right {
                (left, "ALREADY_CONTAINED")
            } else {
                (right, "FAST_FORWARD")
            };
            outcome.result_tree = Some(self.tree(oid)?);
            outcome.result_oid = Some(oid.to_owned());
            outcome.status = Status::Clean;
            outcome.reason = reason;
            return Ok(());
        }
        let mut paths = diff_paths(self.path(), base, left).map_err(failure)?;
        paths.extend(diff_paths(self.path(), base, right).map_err(failure)?);
        if self.custom_default
            || [base.as_str(), left, right]
                .into_iter()
                .map(|oid| self.custom_attributes(oid, &paths))
                .try_fold(false, |found, custom| custom.map(|custom| found || custom))?
        {
            return Err("CUSTOM_MERGE_REVIEW");
        }
        let output = git(
            self.path(),
            &[
                &format!("--attr-source={left}"),
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                "-z",
                left,
                right,
            ],
        )
        .map_err(failure)?;
        if !matches!(output.status.code(), Some(0 | 1)) {
            return Err(failure(output.failure()));
        }
        let mut records = nul_records(&output.stdout).map_err(failure)?;
        let tree = records
            .next()
            .and_then(|record| std::str::from_utf8(record).ok())
            .filter(|tree| full_oid(tree))
            .ok_or("RESULT_TREE_UNAVAILABLE")?;
        if output.status.code() == Some(1) {
            outcome.conflict_paths = records
                .map(|record| std::str::from_utf8(record).map(str::to_owned))
                .collect::<Result<BTreeSet<_>, _>>()
                .map_err(|_| "CONFLICT_PATH_UNAVAILABLE")?
                .into_iter()
                .collect();
            if outcome.conflict_paths.is_empty() {
                return Err("CONFLICT_PATH_UNAVAILABLE");
            }
            outcome.conflict_tree = Some(tree.to_owned());
            outcome.status = Status::Conflict;
            outcome.reason = "MERGE_CONFLICT";
            return Ok(());
        }
        if commit {
            let oid = git(
                self.path(),
                &[
                    "-c",
                    "user.name=ifg preflight",
                    "-c",
                    "user.email=preflight@localhost",
                    "commit-tree",
                    tree,
                    "-p",
                    left,
                    "-p",
                    right,
                    "-m",
                    "ifg collaboration preflight",
                ],
            )
            .and_then(|output| output.text())
            .map_err(failure)?;
            if !full_oid(&oid) {
                return Err("RESULT_COMMIT_UNAVAILABLE");
            }
            outcome.result_oid = Some(oid);
        }
        outcome.result_tree = Some(tree.to_owned());
        outcome.status = Status::Clean;
        outcome.reason = "MERGED";
        Ok(())
    }

    fn custom_attributes(&self, oid: &str, paths: &BTreeSet<String>) -> Result<bool, &'static str> {
        has_custom_attributes(
            self.path(),
            &["check-attr", "-z", "--stdin", &format!("--source={oid}")],
            "merge",
            paths.iter().map(String::as_str),
            |value| {
                !matches!(
                    value,
                    b"unspecified" | b"set" | b"unset" | b"text" | b"binary" | b"union"
                )
            },
        )
        .map_err(failure)
    }
}
