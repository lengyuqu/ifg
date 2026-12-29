//! Local Git observations used by scoped checks and conflict preflight.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::batch::observe::records::full_oid;
use crate::error::AppError;

const TIMEOUT: Duration = Duration::from_secs(30);
const OUTPUT_LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct Changes {
    pub paths: Vec<String>,
    pub head: String,
    pub dirty: bool,
    pub complete: bool,
}

/// Observe an exact worktree root. A partial path set must never qualify an
/// execution plan. Two observations also detect concurrent index changes.
pub fn collect(root: &Path, base: &str) -> Result<Changes, AppError> {
    let root = fs::canonicalize(root)
        .map_err(|_| AppError::NotFound("local worktree is unavailable".into()))?;
    if git_path(&root, "--show-toplevel").ok().as_ref() != Some(&root) {
        return Err(AppError::Usage(
            "expected the exact Git worktree root".into(),
        ));
    }

    let mut result = Changes::default();
    let Some(head) = revision(&root, "HEAD") else {
        return Ok(result);
    };
    result.head = head;
    let Some(base_oid) = revision(&root, base) else {
        return Ok(result);
    };
    let (Ok(committed), Ok(first), Ok(second)) = (
        diff_paths(&root, &base_oid, &result.head),
        worktree_paths(&root, &result.head),
        worktree_paths(&root, &result.head),
    ) else {
        return Ok(result);
    };

    result.dirty = !first.is_empty() || !second.is_empty();
    result.complete = first == second
        && revision(&root, "HEAD").as_ref() == Some(&result.head)
        && revision(&root, base).as_ref() == Some(&base_oid);

    let mut paths = committed;
    paths.extend(first);
    paths.extend(second);
    result.paths = paths.into_iter().collect();
    Ok(result)
}

pub(super) fn revision(root: &Path, reference: &str) -> Option<String> {
    let revision = format!("{reference}^{{commit}}");
    git(
        root,
        &["rev-parse", "--verify", "--end-of-options", &revision],
    )
    .and_then(GitOutput::text)
    .ok()
    .filter(|oid| full_oid(oid))
}

pub(super) fn git_path(root: &Path, flag: &str) -> Result<PathBuf, GitFailure> {
    let path = git(root, &["rev-parse", "--path-format=absolute", flag])?.text()?;
    fs::canonicalize(path).map_err(GitFailure::from_io)
}

pub(super) fn diff_paths(
    root: &Path,
    base: &str,
    head: &str,
) -> Result<BTreeSet<String>, GitFailure> {
    // With rename detection disabled, both the source and destination appear
    // even when Git's similarity threshold would consider them unrelated.
    let output = git(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--ignore-submodules=none",
            "--name-only",
            "-z",
            base,
            head,
            "--",
        ],
    )?
    .success()?;
    nul_paths(&output.stdout, 0)
}

pub(super) fn worktree_paths(root: &Path, head: &str) -> Result<BTreeSet<String>, GitFailure> {
    let overlay = tempfile::tempdir().map_err(GitFailure::from_io)?;
    let git_dir = overlay.path().to_str().ok_or(GitFailure::Unavailable)?;
    let work_tree = root.to_str().ok_or(GitFailure::Unavailable)?;
    init_bare(root, git_dir, head)?;
    fs::write(overlay.path().join("HEAD"), format!("{head}\n")).map_err(GitFailure::from_io)?;

    let index = git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )?
    .text()?;
    copy_if_present(Path::new(&index), &overlay.path().join("index"))?;
    let shared = git(root, &["rev-parse", "--shared-index-path"])?.text()?;
    if !shared.is_empty() {
        let source = root.join(shared);
        let name = source.file_name().ok_or(GitFailure::Unavailable)?;
        fs::copy(&source, overlay.path().join(name)).map_err(GitFailure::from_io)?;
    }

    // Preserve the repository's excludes and attributes for accurate path
    // discovery. The overlay's config defines no executable filters or hooks.
    for name in ["info/exclude", "info/attributes"] {
        let path = git(
            root,
            &["rev-parse", "--path-format=absolute", "--git-path", name],
        )?
        .text()?;
        copy_if_present(Path::new(&path), &overlay.path().join(name))?;
    }

    let output = git(
        root,
        &[
            "--git-dir",
            git_dir,
            "--work-tree",
            work_tree,
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--ignore-submodules=dirty",
            "--untracked-files=all",
        ],
    )?
    .success()?;
    let mut paths = nul_paths(&output.stdout, 3)?;

    // Git's regular status can run a child status in a submodule under that
    // submodule's own configuration. Inspect initialized submodules ourselves
    // so their configuration cannot execute a filter or fsmonitor.
    let index = git(root, &["ls-files", "--stage", "-z"])?.success()?;
    let mut submodules = BTreeSet::new();
    for record in nul_records(&index.stdout)? {
        if let Some(entry) = record.strip_prefix(b"160000 ") {
            let entry = std::str::from_utf8(entry).map_err(|_| GitFailure::Unavailable)?;
            let (_, path) = entry.split_once('\t').ok_or(GitFailure::Unavailable)?;
            submodules.insert(path);
        }
    }
    for path in submodules {
        let nested = root.join(path);
        if !nested.join(".git").exists() {
            continue;
        }
        let nested = fs::canonicalize(nested).map_err(GitFailure::from_io)?;
        if !nested.starts_with(root)
            || nested == root
            || git_path(&nested, "--show-toplevel").ok().as_ref() != Some(&nested)
        {
            return Err(GitFailure::Unavailable);
        }
        let nested_head = revision(&nested, "HEAD").ok_or(GitFailure::Unavailable)?;
        if !worktree_paths(&nested, &nested_head)?.is_empty() {
            paths.insert(path.to_owned());
        }
        if revision(&nested, "HEAD").as_ref() != Some(&nested_head) {
            return Err(GitFailure::Unavailable);
        }
    }
    Ok(paths)
}

fn copy_if_present(source: &Path, destination: &Path) -> Result<(), GitFailure> {
    match fs::copy(source, destination) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(GitFailure::from_io(error)),
    }
}

/// A fresh Git directory points to existing objects as an alternate. Git can
/// read those objects, and any new objects go to the temporary directory.
pub(super) fn init_bare(root: &Path, destination: &str, oid: &str) -> Result<(), GitFailure> {
    let format = if oid.len() == 64 { "sha256" } else { "sha1" };
    git(
        root,
        &[
            "init",
            "--bare",
            "--template=",
            &format!("--object-format={format}"),
            destination,
        ],
    )?
    .success()?;
    let objects = git(
        root,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
    )?
    .text()?;
    if !Path::new(&objects).is_absolute() || objects.contains(['\r', '\n']) {
        return Err(GitFailure::Unavailable);
    }
    fs::write(
        Path::new(destination).join("objects/info/alternates"),
        format!("{objects}\n"),
    )
    .map_err(GitFailure::from_io)
}

pub(super) fn nul_records(bytes: &[u8]) -> Result<impl Iterator<Item = &[u8]>, GitFailure> {
    if !bytes.is_empty() && !bytes.ends_with(b"\0") {
        return Err(GitFailure::Unavailable);
    }
    Ok(bytes
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty()))
}

fn nul_paths(bytes: &[u8], prefix: usize) -> Result<BTreeSet<String>, GitFailure> {
    nul_records(bytes)?
        .map(|record| {
            let path = record.get(prefix..).ok_or(GitFailure::Unavailable)?;
            let path = std::str::from_utf8(path).map_err(|_| GitFailure::Unavailable)?;
            if path.is_empty()
                || !Path::new(path)
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
            {
                return Err(GitFailure::Unavailable);
            }
            Ok(path.to_owned())
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
pub(super) enum GitFailure {
    Unavailable,
    Timeout,
    DiskFull,
    OutputTooLarge,
}

impl GitFailure {
    pub(super) fn from_io(error: std::io::Error) -> Self {
        if error.kind() == std::io::ErrorKind::StorageFull {
            Self::DiskFull
        } else {
            Self::Unavailable
        }
    }
}

pub(super) struct GitOutput {
    pub(super) status: ExitStatus,
    pub(super) stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl GitOutput {
    pub(super) fn failure(&self) -> GitFailure {
        if self
            .stderr
            .windows(23)
            .any(|part| part == b"No space left on device")
        {
            GitFailure::DiskFull
        } else {
            GitFailure::Unavailable
        }
    }

    pub(super) fn success(self) -> Result<Self, GitFailure> {
        if self.status.success() {
            Ok(self)
        } else {
            Err(self.failure())
        }
    }

    pub(super) fn text(self) -> Result<String, GitFailure> {
        let output =
            String::from_utf8(self.success()?.stdout).map_err(|_| GitFailure::Unavailable)?;
        if output.is_empty() {
            return Ok(output);
        }
        output
            .strip_suffix('\n')
            .map(str::to_owned)
            .ok_or(GitFailure::Unavailable)
    }
}

pub(super) fn git(root: &Path, args: &[&str]) -> Result<GitOutput, GitFailure> {
    let mut stdout = tempfile::tempfile().map_err(GitFailure::from_io)?;
    let mut stderr = tempfile::tempfile().map_err(GitFailure::from_io)?;
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    command
        .current_dir(root)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", null)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
            "core.hooksPath=",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone().map_err(GitFailure::from_io)?)
        .stderr(stderr.try_clone().map_err(GitFailure::from_io)?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(GitFailure::from_io)?;
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        let check = (|| {
            let output_len = stdout.metadata()?.len() + stderr.metadata()?.len();
            let status = child.try_wait()?;
            Ok::<_, std::io::Error>((output_len, status))
        })();
        let failure = match check {
            Ok((len, _)) if len > OUTPUT_LIMIT => GitFailure::OutputTooLarge,
            Ok((_, Some(status))) => break status,
            Ok(_) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            Ok(_) => GitFailure::Timeout,
            Err(error) => GitFailure::from_io(error),
        };
        #[cfg(unix)]
        if let Some(pid) = rustix::process::Pid::from_raw(i32::try_from(child.id()).unwrap_or(0)) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        let _ = child.kill();
        let _ = child.wait();
        return Err(failure);
    };
    fn contents(file: &mut fs::File) -> Result<Vec<u8>, GitFailure> {
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(0)).map_err(GitFailure::from_io)?;
        file.take(OUTPUT_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(GitFailure::from_io)?;
        if bytes.len() as u64 > OUTPUT_LIMIT {
            return Err(GitFailure::OutputTooLarge);
        }
        Ok(bytes)
    }
    Ok(GitOutput {
        status,
        stdout: contents(&mut stdout)?,
        stderr: contents(&mut stderr)?,
    })
}
