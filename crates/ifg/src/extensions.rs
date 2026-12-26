//! Installed `ifg-<name>` extensions: the on-disk store, the metadata that
//! describes one, and the checks a program must pass before ifg runs it.
//!
//! Layout under the config directory ([`crate::config::config_dir`]):
//!
//! ```text
//! <config>/extensions/<name>/extension.toml   name, version, executable, source
//! <config>/extensions/<name>/<executable>     the program ifg runs
//! ```
//!
//! Only `extensions/<name>/<executable>` is ever executed. Nothing outside
//! that directory is discovered - not `PATH`, not the current directory - and
//! a name that is not a plain, validated extension name never reaches the
//! filesystem. An install is staged in `extensions/.staging-*` and moved into
//! place with a rename, so an interrupted download or a failed checksum leaves
//! the previously installed version untouched.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::AppError;

/// Metadata file inside one extension directory.
pub const METADATA_FILE: &str = "extension.toml";

/// Where an extension came from. Local installs cannot be upgraded; remote
/// ones are re-downloaded from their release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Local,
    Remote,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Local => "local",
            Source::Remote => "remote",
        }
    }
}

/// `extension.toml`. Unknown fields are kept on disk untouched but ignored,
/// so a newer writer does not make an older ifg refuse the extension.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Metadata {
    pub name: String,
    pub version: String,
    /// A plain file name inside the extension directory. Never a path.
    pub executable: String,
    pub source: Source,
    /// `OWNER/REPO` of the release this came from; remote installs only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Release tag this came from; remote installs only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}
/// One directory under `extensions/`, whether or not its metadata parses.
/// A broken entry is listed (so it can be seen and removed) but never run.
#[derive(Debug, Clone)]
pub struct Installed {
    pub name: String,
    pub dir: PathBuf,
    pub metadata: Option<Metadata>,
    pub error: Option<String>,
}

impl Installed {
    /// The parsed metadata, or the reason it could not be used.
    pub fn metadata(&self) -> Result<&Metadata, AppError> {
        match (&self.metadata, &self.error) {
            (Some(metadata), _) => Ok(metadata),
            (None, Some(error)) => Err(AppError::Other(error.clone())),
            (None, None) => Err(AppError::Other(format!(
                "extension '{}' has no usable metadata",
                self.name
            ))),
        }
    }
}

/// `extensions/` under the config directory. Nothing is created here.
pub fn extensions_dir() -> Result<PathBuf, AppError> {
    let dir = crate::config::config_dir().ok_or_else(|| {
        AppError::Io(if cfg!(windows) {
            "neither XDG_CONFIG_HOME nor APPDATA is set".into()
        } else {
            "neither XDG_CONFIG_HOME nor HOME is set".into()
        })
    })?;
    Ok(dir.join("extensions"))
}

/// The directory of one installed extension. The name is validated first, so
/// `..` and separators can never escape the store.
pub fn extension_dir(name: &str) -> Result<PathBuf, AppError> {
    validate_name(name)?;
    Ok(extensions_dir()?.join(name))
}

/// A valid extension name: 1-64 characters of `a-z`, `0-9`, `.`, `_`, `-`,
/// starting with a letter or digit. Deliberately narrower than a file name,
/// so a name is always one path component and always types the same way.
pub fn validate_name(name: &str) -> Result<(), AppError> {
    let bytes = name.as_bytes();
    let Some(first) = bytes.first() else {
        return Err(invalid_name(name));
    };
    let valid = bytes.len() <= 64
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(byte)
        });
    if valid {
        Ok(())
    } else {
        Err(invalid_name(name))
    }
}

fn invalid_name(name: &str) -> AppError {
    AppError::Usage(format!(
        "invalid extension name '{name}': use 1-64 characters of a-z, 0-9, '.', '_' or '-', starting with a letter or digit"
    ))
}

/// A name that is already a built-in command (or clap's `help`). An extension
/// may never take one over.
pub fn is_builtin(name: &str) -> bool {
    use clap::CommandFactory;
    if name == "help" {
        return true;
    }
    crate::cli::Cli::command().find_subcommand(name).is_some()
}

/// Refuse a name that would shadow a built-in command.
pub fn reject_builtin(name: &str) -> Result<(), AppError> {
    if is_builtin(name) {
        return Err(AppError::Usage(format!(
            "'{name}' is a built-in ifg command and cannot be an extension name; choose another name"
        )));
    }
    Ok(())
}
/// Every directory in the store, sorted by name. Broken entries are included
/// with `error` set; staging and backup directories (leading `.`) are not.
pub fn list() -> Result<Vec<Installed>, AppError> {
    let root = extensions_dir()?;
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(AppError::Io(format!(
                "could not read {}: {error}",
                root.display()
            )))
        }
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|error| AppError::Io(format!("could not read the store: {error}")))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let dir = entry.path();
        if !dir.is_dir() || validate_name(&name).is_err() {
            continue;
        }
        found.push(load_dir(name, dir));
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

/// Read one extension directory. Never fails: a problem becomes `error`.
fn load_dir(name: String, dir: PathBuf) -> Installed {
    let broken = |error: String| Installed {
        name: name.clone(),
        dir: dir.clone(),
        metadata: None,
        error: Some(error),
    };
    let path = dir.join(METADATA_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return broken(format!(
                "extension '{name}' has no {METADATA_FILE} in {}; reinstall it",
                dir.display()
            ));
        }
        Err(error) => {
            return broken(format!(
                "extension '{name}': could not read {METADATA_FILE}: {error}"
            ));
        }
    };
    match parse_metadata(&text) {
        Ok(metadata) if metadata.name != name => broken(format!(
            "extension '{name}': metadata names '{}', which does not match its directory",
            metadata.name
        )),
        Ok(metadata) => Installed {
            name,
            dir,
            metadata: Some(metadata),
            error: None,
        },
        Err(error) => broken(format!("extension '{name}': invalid metadata: {error}")),
    }
}

/// Parse metadata text. The parser message is trimmed to its first line: the
/// rest can echo the file, which is only noise in a terminal.
pub fn parse_metadata(text: &str) -> Result<Metadata, String> {
    toml::from_str::<Metadata>(text).map_err(|error| {
        error
            .to_string()
            .lines()
            .next()
            .unwrap_or("invalid TOML")
            .to_string()
    })
}

pub fn metadata_text(metadata: &Metadata) -> Result<String, AppError> {
    toml::to_string(metadata)
        .map_err(|error| AppError::Other(format!("could not encode metadata: {error}")))
}

/// Whether a directory exists for `name`. A broken directory still counts as
/// installed: running it then reports the metadata problem instead of a
/// confusing "unknown command".
pub fn is_installed(name: &str) -> bool {
    extension_dir(name).map(|dir| dir.is_dir()).unwrap_or(false)
}

/// Load one installed extension by name.
pub fn load(name: &str) -> Result<Installed, AppError> {
    let dir = extension_dir(name)?;
    if !dir.is_dir() {
        return Err(AppError::NotFound(format!(
            "extension '{name}' is not installed; run `ifg extension list`"
        )));
    }
    Ok(load_dir(name.to_string(), dir))
}
/// Resolve the program to run, refusing anything that is not a plain regular
/// file inside the extension directory.
pub fn executable_path(installed: &Installed) -> Result<PathBuf, AppError> {
    let metadata = installed.metadata()?;
    let name = &installed.name;
    let exec = &metadata.executable;
    if !is_plain_file_name(exec) {
        return Err(AppError::Other(format!(
            "extension '{name}': executable '{exec}' must be a plain file name inside the extension directory"
        )));
    }
    let path = installed.dir.join(exec);
    let meta = fs::symlink_metadata(&path).map_err(|error| {
        AppError::Other(format!(
            "extension '{name}': executable '{exec}' is missing: {error}"
        ))
    })?;
    if meta.file_type().is_symlink() {
        return Err(AppError::Other(format!(
            "extension '{name}': executable '{exec}' is a symlink; refusing to run it"
        )));
    }
    if !meta.is_file() {
        return Err(AppError::Other(format!(
            "extension '{name}': executable '{exec}' is not a regular file"
        )));
    }
    // Defence in depth: the directory must resolve inside the store, so no
    // symlinked `extensions/<name>` can point the run at another program.
    let root = extensions_dir()?;
    let canonical_dir = installed.dir.canonicalize().map_err(|error| {
        AppError::Other(format!(
            "extension '{name}': could not resolve its directory: {error}"
        ))
    })?;
    let canonical_root = root.canonicalize().unwrap_or(root);
    if !canonical_dir.starts_with(&canonical_root) {
        return Err(AppError::Other(format!(
            "extension '{name}': its directory resolves outside the extension store"
        )));
    }
    check_runnable(name, exec, &meta)?;
    Ok(path)
}

/// Whether `name` is exactly one ordinary path component.
pub fn is_plain_file_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.contains(['/', '\\', '\0']) {
        return false;
    }
    let path = Path::new(name);
    if path.is_absolute() {
        return false;
    }
    matches!(
        (path.components().next(), path.components().nth(1)),
        (Some(std::path::Component::Normal(_)), None)
    )
}

/// Platform rules for "can this file be run as-is".
fn check_runnable(name: &str, exec: &str, meta: &fs::Metadata) -> Result<(), AppError> {
    #[cfg(windows)]
    {
        let _ = meta;
        if !exec.to_ascii_lowercase().ends_with(".exe") {
            return Err(AppError::Other(format!(
                "extension '{name}': executable '{exec}' must be a .exe on Windows; batch and script files cannot carry arguments through unchanged"
            )));
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(AppError::Other(format!(
                "extension '{name}': executable '{exec}' has no execute bit; run `chmod +x` on it"
            )));
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (name, exec, meta);
        Ok(())
    }
}
/// The extension name a file name suggests: `ifg-hello` -> `hello`.
pub fn name_from_filename(filename: &str) -> Option<String> {
    let lower = filename.to_ascii_lowercase();
    let stem = if lower.ends_with(".exe") {
        &filename[..filename.len() - 4]
    } else {
        filename
    };
    let name = stem.strip_prefix("ifg-")?;
    validate_name(name).ok().map(|()| name.to_string())
}

/// The extension name a repository name suggests: `ifg-hello` -> `hello`.
pub fn name_from_repo(repo: &str) -> Result<String, AppError> {
    let name = repo.strip_prefix("ifg-").ok_or_else(|| {
        AppError::Usage(format!(
            "repository '{repo}' does not start with `ifg-`; an extension repository must be named ifg-<name>"
        ))
    })?;
    validate_name(name)?;
    Ok(name.to_string())
}

/// A fresh, unique staging directory under `extensions/`. Renaming it into
/// place is atomic, which is what keeps a failed install from touching the
/// version that is already there.
pub fn staging_dir(name: &str) -> Result<PathBuf, AppError> {
    let root = extensions_dir()?;
    fs::create_dir_all(&root)
        .map_err(|error| AppError::Io(format!("could not create {}: {error}", root.display())))?;
    let path = root.join(format!(".staging-{name}-{}", unique()));
    fs::create_dir(&path)
        .map_err(|error| AppError::Io(format!("could not create {}: {error}", path.display())))?;
    Ok(path)
}

/// Removes its directory when dropped, unless [`Staging::keep`] was called.
/// Every error path therefore leaves no `.staging-*` directory behind.
pub struct Staging {
    path: PathBuf,
    keep: bool,
}

impl Staging {
    pub fn new(name: &str) -> Result<Self, AppError> {
        Ok(Self {
            path: staging_dir(name)?,
            keep: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Move the prepared directory into place. On failure the staging
    /// directory is removed, so a failed install leaves neither a half-written
    /// version nor a `.staging-*` directory behind.
    pub fn commit(mut self, name: &str) -> Result<(), AppError> {
        match swap_in(name, &self.path) {
            Ok(()) => {
                self.keep = true;
                Ok(())
            }
            Err(error) => {
                let _ = fs::remove_dir_all(&self.path);
                self.keep = true;
                Err(error)
            }
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Move a fully prepared staging directory into `extensions/<name>`, keeping
/// the previous version until the move succeeds. A failure restores it.
pub fn swap_in(name: &str, staging: &Path) -> Result<(), AppError> {
    let dir = extension_dir(name)?;
    let parent = dir
        .parent()
        .ok_or_else(|| AppError::Io("invalid extension path".into()))?;
    if !dir.exists() {
        return fs::rename(staging, &dir).map_err(|error| {
            AppError::Io(format!("could not install {}: {error}", dir.display()))
        });
    }
    let backup = parent.join(format!(".backup-{name}-{}", unique()));
    fs::rename(&dir, &backup).map_err(|error| {
        AppError::Io(format!("could not replace the installed version: {error}"))
    })?;
    match fs::rename(staging, &dir) {
        Ok(()) => {
            let _ = fs::remove_dir_all(&backup);
            Ok(())
        }
        Err(error) => {
            // Put the working version back before reporting: the extension
            // must stay runnable after a failed upgrade.
            let _ = fs::rename(&backup, &dir);
            Err(AppError::Io(format!(
                "could not install {}: {error}; the previous version was restored",
                dir.display()
            )))
        }
    }
}

/// Serialize installs and upgrades so two ifg processes never stage over each
/// other. The lock file lives beside `extensions/`, so it never shows up as an
/// installed extension.
pub fn lock() -> Result<fs::File, AppError> {
    let root = extensions_dir()?;
    let dir = root
        .parent()
        .ok_or_else(|| AppError::Io("invalid extension path".into()))?;
    fs::create_dir_all(dir)
        .map_err(|error| AppError::Io(format!("could not create {}: {error}", dir.display())))?;
    let path = dir.join(".extensions.lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|error| AppError::Io(format!("could not open {}: {error}", path.display())))?;
    file.lock()
        .map_err(|error| AppError::Io(format!("could not lock {}: {error}", path.display())))?;
    Ok(file)
}

/// Remove one installed extension. The caller decides whether to ask first.
pub fn remove(name: &str) -> Result<PathBuf, AppError> {
    let dir = extension_dir(name)?;
    if !dir.is_dir() {
        return Err(AppError::NotFound(format!(
            "extension '{name}' is not installed; run `ifg extension list`"
        )));
    }
    fs::remove_dir_all(&dir)
        .map_err(|error| AppError::Io(format!("could not remove {}: {error}", dir.display())))?;
    Ok(dir)
}
/// Copy a source tree into `dest`, refusing symlinks and special files. An
/// extension is plain data plus one program; a link could point anywhere.
pub fn copy_tree(from: &Path, dest: &Path) -> Result<(), AppError> {
    fs::create_dir_all(dest)
        .map_err(|error| AppError::Io(format!("could not create {}: {error}", dest.display())))?;
    let entries = fs::read_dir(from)
        .map_err(|error| AppError::Io(format!("could not read {}: {error}", from.display())))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| AppError::Io(format!("could not read the source: {error}")))?;
        let name = entry.file_name();
        let source = entry.path();
        let target = dest.join(&name);
        let meta = fs::symlink_metadata(&source).map_err(|error| {
            AppError::Io(format!("could not read {}: {error}", source.display()))
        })?;
        if meta.file_type().is_symlink() {
            return Err(AppError::Other(format!(
                "refusing to install {}: it is a symlink",
                source.display()
            )));
        }
        if meta.is_dir() {
            copy_tree(&source, &target)?;
        } else if meta.is_file() {
            fs::copy(&source, &target).map_err(|error| {
                AppError::Io(format!("could not copy {}: {error}", source.display()))
            })?;
        } else {
            return Err(AppError::Other(format!(
                "refusing to install {}: not a regular file",
                source.display()
            )));
        }
    }
    Ok(())
}

/// A process-unique suffix for staging and backup directories.
fn unique() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed),
        nanos
    )
}

/// Check a file the user pointed at before it is copied into the store.
pub fn check_installable_executable(name: &str, path: &Path) -> Result<(), AppError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|error| AppError::Other(format!("could not read {}: {error}", path.display())))?;
    if meta.file_type().is_symlink() {
        return Err(AppError::Other(format!(
            "refusing to install {}: it is a symlink; copy the file instead",
            path.display()
        )));
    }
    if !meta.is_file() {
        return Err(AppError::Other(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let exec = path
        .file_name()
        .map(|file| file.to_string_lossy().into_owned())
        .unwrap_or_default();
    check_runnable(name, &exec, &meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_one_plain_lowercase_component() {
        for good in ["a", "hello", "a1", "x-y_z.w", "0abc"] {
            assert!(validate_name(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "-x",
            ".hidden",
            "UPPER",
            "a b",
            "a/b",
            "..",
            "a\\b",
            "中文",
            "with\0nul",
            &"a".repeat(65),
        ] {
            assert!(validate_name(bad).is_err(), "{bad:?}");
        }
        assert!(validate_name(&"a".repeat(64)).is_ok());
    }

    #[test]
    fn file_names_are_one_plain_component() {
        for good in ["ifg-hello", "ifg-hello.exe", "x"] {
            assert!(is_plain_file_name(good), "{good}");
        }
        for bad in ["", ".", "..", "a/b", "a\\b", "/abs", "../x"] {
            assert!(!is_plain_file_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn suggested_names_come_from_the_ifg_prefix() {
        assert_eq!(name_from_filename("ifg-hello").as_deref(), Some("hello"));
        assert_eq!(
            name_from_filename("ifg-hello.exe").as_deref(),
            Some("hello")
        );
        assert_eq!(
            name_from_filename("ifg-hello.EXE").as_deref(),
            Some("hello")
        );
        assert_eq!(name_from_filename("hello"), None);
        assert_eq!(name_from_filename("ifg-UPPER"), None);
        assert_eq!(name_from_repo("ifg-hello").unwrap(), "hello");
        assert!(name_from_repo("hello").is_err());
    }

    #[test]
    fn builtin_names_are_reserved() {
        crate::on_cli_stack(|| {
            for name in ["pr", "issue", "schema", "help", "extension"] {
                assert!(is_builtin(name), "{name}");
            }
            assert!(!is_builtin("hello"));
        });
    }

    #[test]
    fn metadata_round_trips_and_reports_the_first_line_of_an_error() {
        let metadata = Metadata {
            name: "hello".into(),
            version: "0.1.0".into(),
            executable: "ifg-hello".into(),
            source: Source::Local,
            origin: None,
            tag: None,
        };
        let text = metadata_text(&metadata).unwrap();
        let parsed = parse_metadata(&text).unwrap();
        assert_eq!(parsed.name, "hello");
        assert_eq!(parsed.source, Source::Local);
        let error = parse_metadata("name = [not toml").unwrap_err();
        assert!(!error.contains('\n'), "{error}");
    }
}
