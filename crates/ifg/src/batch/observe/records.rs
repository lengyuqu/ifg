use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::error::AppError;

use super::super::{Batch, Repo};

const RECORD_LIMIT: u64 = 4 * 1024 * 1024;
const MAX_REPOS: usize = 32;
const MAX_ITEMS: usize = 256;

pub(crate) struct Directory {
    #[cfg(unix)]
    root: File,
    #[cfg(windows)]
    root: PathBuf,
    #[cfg(windows)]
    _handle: File,
    #[cfg(windows)]
    _ancestors: Vec<File>,
}

#[derive(Debug)]
pub(crate) enum RecordError {
    Missing,
    Invalid,
    Unavailable,
}

impl RecordError {
    pub(crate) fn input(self, name: &str) -> AppError {
        match self {
            Self::Missing => AppError::NotFound(format!("{name} was not found")),
            Self::Invalid => {
                AppError::Usage(format!("{name} is unsafe, oversized or invalid JSON"))
            }
            Self::Unavailable => AppError::Io(format!("could not read {name}")),
        }
    }
}

impl From<io::Error> for RecordError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound => Self::Missing,
            io::ErrorKind::NotADirectory | io::ErrorKind::InvalidInput => Self::Invalid,
            _ => Self::Unavailable,
        }
    }
}

#[cfg(unix)]
impl Directory {
    pub(crate) fn open(path: &Path) -> Result<Self, RecordError> {
        use rustix::fs::{open, Mode, OFlags};

        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::DIRECTORY;
        let path = path.components().collect::<PathBuf>();
        let root = open(path, flags, Mode::empty()).map_err(unix_error)?;
        Ok(Self { root: root.into() })
    }

    pub(crate) fn children(
        &self,
    ) -> Result<impl Iterator<Item = Result<OsString, RecordError>> + '_, RecordError> {
        use std::os::unix::ffi::OsStrExt;

        use rustix::fs::{statat, AtFlags, Dir, FileType};

        let entries = Dir::read_from(&self.root).map_err(unix_error)?;
        Ok(entries.filter_map(|entry| {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => return Some(Err(unix_error(error))),
            };
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                return None;
            }
            // Inspect the entry itself relative to the open directory, even
            // on filesystems that do not supply a type in the dirent.
            match statat(&self.root, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Directory => {
                    Some(Ok(std::ffi::OsStr::from_bytes(name.to_bytes()).to_owned()))
                }
                Ok(_) => None,
                Err(error) => Some(Err(unix_error(error))),
            }
        }))
    }

    fn open_file(&self, path: &[impl AsRef<OsStr>]) -> Result<File, RecordError> {
        use rustix::fs::{openat, Mode, OFlags};

        let (filename, dirs) = path.split_last().ok_or(RecordError::Invalid)?;
        let no_follow = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let mut parent = self.root.try_clone()?;
        for dirname in dirs {
            parent = openat(
                &parent,
                dirname.as_ref(),
                no_follow | OFlags::DIRECTORY,
                Mode::empty(),
            )
            .map_err(unix_error)?
            .into();
        }
        // NONBLOCK lets us reject a FIFO by inspecting the opened descriptor.
        Ok(openat(
            &parent,
            filename.as_ref(),
            no_follow | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(unix_error)?
        .into())
    }
}

#[cfg(unix)]
fn unix_error(error: rustix::io::Errno) -> RecordError {
    if error == rustix::io::Errno::LOOP {
        RecordError::Invalid
    } else {
        io::Error::from(error).into()
    }
}

#[cfg(windows)]
impl Directory {
    pub(crate) fn open(path: &Path) -> Result<Self, RecordError> {
        use std::path::Component;

        // Opening a reparse point affects only the final component. Hold each
        // directory open without write/delete sharing while inspecting children.
        let absolute = std::path::absolute(path)?;
        let mut root = PathBuf::new();
        let mut handles = Vec::new();
        for component in absolute.components() {
            if component == Component::ParentDir {
                return Err(RecordError::Invalid);
            }
            root.push(component);
            if !matches!(component, Component::Prefix(_)) {
                handles.push(windows_open(&root, true)?);
            }
        }
        Ok(Self {
            root,
            _handle: handles.pop().ok_or(RecordError::Invalid)?,
            _ancestors: handles,
        })
    }

    pub(crate) fn children(
        &self,
    ) -> Result<impl Iterator<Item = Result<OsString, RecordError>> + '_, RecordError> {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

        Ok(std::fs::read_dir(&self.root)?.filter_map(|entry| {
            let (entry, metadata) = match entry.and_then(|entry| {
                let metadata = entry.metadata()?;
                Ok((entry, metadata))
            }) {
                Ok(pair) => pair,
                Err(error) => return Some(Err(error.into())),
            };
            if metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                Some(Ok(entry.file_name()))
            } else {
                None
            }
        }))
    }

    fn open_file(&self, path: &[impl AsRef<OsStr>]) -> Result<File, RecordError> {
        let (filename, dirs) = path.split_last().ok_or(RecordError::Invalid)?;
        let mut pathname = self.root.clone();
        let mut handles = Vec::new();
        for dirname in dirs {
            pathname.push(Path::new(dirname));
            handles.push(windows_open(&pathname, true)?);
        }
        pathname.push(Path::new(filename));
        windows_open(&pathname, false)
    }
}

#[cfg(windows)]
fn windows_open(path: &Path, directory: bool) -> Result<File, RecordError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ,
    };

    let mut options = File::options();
    options
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    if directory {
        options.access_mode(0);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (directory && !metadata.is_dir())
    {
        return Err(RecordError::Invalid);
    }
    Ok(file)
}

impl Directory {
    pub(crate) fn read(&self, path: &[impl AsRef<OsStr>]) -> Result<(Value, Vec<u8>), RecordError> {
        let bytes = self.read_bytes(path)?;
        let json: UniqueJson = serde_json::from_slice(&bytes).map_err(|_| RecordError::Invalid)?;
        Ok((json.0, bytes))
    }

    pub(crate) fn read_bytes(&self, path: &[impl AsRef<OsStr>]) -> Result<Vec<u8>, RecordError> {
        let file = self.open_file(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > RECORD_LIMIT {
            return Err(RecordError::Invalid);
        }
        let mut bytes = Vec::new();
        file.take(RECORD_LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > RECORD_LIMIT {
            return Err(RecordError::Invalid);
        }
        Ok(bytes)
    }

    pub(crate) fn optional(&self, name: &str) -> Result<Option<Value>, AppError> {
        match self.read(&[name]) {
            Ok((value, _)) => Ok(Some(value)),
            Err(RecordError::Missing) => Ok(None),
            Err(err) => Err(err.input(name)),
        }
    }
}

/// serde_json ordinarily overwrites repeated map keys while building a Value.
/// Check every object, including raw delivery data and extension-like values.
struct UniqueJson(Value);

impl<'de> Deserialize<'de> for UniqueJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UniqueVisitor;

        impl<'de> Visitor<'de> for UniqueVisitor {
            type Value = UniqueJson;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("JSON with unique object keys")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut object = Map::new();
                while let Some((key, UniqueJson(value))) = map.next_entry::<String, UniqueJson>()? {
                    if object.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate JSON key"));
                    }
                }
                Ok(UniqueJson(Value::Object(object)))
            }

            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
                let mut values = Vec::new();
                while let Some(UniqueJson(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(UniqueJson(Value::Array(values)))
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Null))
            }

            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }

            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }
        }

        deserializer.deserialize_any(UniqueVisitor)
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Local {
    schema: String,
    batch_id: String,
    #[serde(default)]
    pub repos: BTreeMap<String, Binding>,
    #[serde(default)]
    pub worktrees: BTreeMap<String, PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub root: PathBuf,
    pub remote: String,
}

impl Local {
    pub(crate) fn load(directory: &Directory, batch: &Batch) -> Result<Self, AppError> {
        let Some(value) = directory.optional("local.json")? else {
            return Ok(Self::default());
        };
        let local: Self = serde_json::from_value(value)
            .map_err(|_| AppError::Usage("invalid local.json structure".into()))?;
        if local.schema != "ifg.collab.local/1" || local.batch_id != batch.batch_id {
            return Err(AppError::Usage(
                "local.json schema or batch does not match".into(),
            ));
        }
        if local.repos.iter().any(|(id, binding)| {
            !batch.repos.iter().any(|repo| repo.id == *id)
                || !absolute_path(&binding.root)
                || !branch(&binding.remote)
        }) || local.worktrees.iter().any(|(id, path)| {
            !batch.items.iter().any(|item| item.id == *id) || !absolute_path(path)
        }) {
            return Err(AppError::Usage(
                "invalid local.json repository or worktree binding".into(),
            ));
        }
        Ok(local)
    }
}

pub(crate) fn manifest(directory: &Directory) -> Result<(Batch, Vec<u8>), AppError> {
    let (value, bytes) = directory
        .read(&["batch.json"])
        .map_err(|err| err.input("batch.json"))?;
    Ok((parse_manifest(value)?, bytes))
}

pub(crate) fn parse_manifest(value: Value) -> Result<Batch, AppError> {
    let batch: Batch =
        serde_json::from_value(value).map_err(|_| invalid_manifest("invalid structure"))?;
    if batch.schema != "ifg.collab.batch/1" {
        return Err(invalid_manifest("unsupported schema"));
    }
    if !id(&batch.batch_id)
        || !required_text(&batch.title)
        || batch.revision == 0
        || (batch.revision > 1
            && !(batch
                .previous_revision
                .is_some_and(|previous| previous > 0 && previous < batch.revision)
                && batch.change_note.as_deref().is_some_and(required_text)))
        || (batch.revision == 1 && batch.previous_revision.is_some())
        || batch.repos.is_empty()
        || batch.repos.len() > MAX_REPOS
        || batch.items.is_empty()
        || batch.items.len() > MAX_ITEMS
    {
        return Err(invalid_manifest("invalid batch fields or batch size"));
    }

    let mut repos = BTreeSet::new();
    for repo in &batch.repos {
        if !id(&repo.id) || !repos.insert(repo.id.as_str()) || !valid_repo(repo) {
            return Err(invalid_manifest("invalid or duplicate repository"));
        }
    }
    if batch.anchor.as_ref().is_some_and(|anchor| {
        !batch
            .repos
            .iter()
            .any(|repo| repo.id == *anchor && repo.kind == "ironforge")
    }) || batch
        .group_id
        .as_deref()
        .is_some_and(|group| !id(group) || batch.anchor.is_none())
    {
        return Err(invalid_manifest("invalid IronForge anchor or group"));
    }

    let mut checks = BTreeSet::new();
    for check in &batch.checks {
        if !id(&check.id)
            || !checks.insert(check.id.as_str())
            || !matches!(
                check.kind.as_str(),
                "test" | "docs" | "build" | "manual" | "platform"
            )
            || check.accepts.is_empty()
            || check
                .accepts
                .iter()
                .any(|source| !matches!(source.as_str(), "local_review" | "platform" | "manual"))
            || !unique(&check.accepts)
            || !check
                .expected
                .get("selection")
                .and_then(Value::as_str)
                .is_some_and(required_text)
        {
            return Err(invalid_manifest("invalid or duplicate check policy"));
        }
    }

    let mut items = BTreeSet::new();
    for item in &batch.items {
        if !id(&item.id)
            || !items.insert(item.id.as_str())
            || !id(&item.group)
            || !required_text(&item.title)
            || !repos.contains(item.repo.as_str())
            || !branch(&item.branch)
            || !matches!(item.delivery.as_str(), "local" | "remote")
            || item.task_id.as_deref().is_some_and(|task| !id(task))
            || (item.required && item.required_checks.is_empty())
            || !unique(&item.required_checks)
            || item
                .required_checks
                .iter()
                .any(|check| !checks.contains(check.as_str()))
            || item.paths.iter().any(|path| !relative_scope(path))
            || item.dependencies.iter().any(|dep| {
                !id(&dep.item)
                    || !matches!(dep.at.as_str(), "handoff" | "combine")
                    || !matches!(dep.requires.as_str(), "handoff" | "combine")
                    || (dep.at == "handoff" && dep.requires == "combine")
            })
        {
            return Err(invalid_manifest("invalid or duplicate item"));
        }
        let disposition = item.disposition.as_deref().unwrap_or("active");
        if !matches!(
            disposition,
            "active" | "cancelled" | "replaced" | "not_applicable"
        ) || (disposition != "active" && !item.reason.as_deref().is_some_and(required_text))
            || (disposition == "replaced") != item.replaced_by.is_some()
        {
            return Err(invalid_manifest("invalid item disposition"));
        }
    }
    if batch.items.iter().any(|item| {
        item.replaced_by
            .as_deref()
            .is_some_and(|replacement| replacement == item.id || !items.contains(replacement))
    }) {
        return Err(invalid_manifest("invalid replacement reference"));
    }
    Ok(batch)
}

pub(crate) fn selections<'a>(
    review: &'a Value,
    batch: &Batch,
) -> Result<BTreeMap<&'a str, Option<&'a Value>>, AppError> {
    let mut selections = BTreeMap::new();
    if review.get("schema").and_then(Value::as_str) != Some("ifg.collab.review/1") {
        return Err(AppError::Usage("unsupported review.json schema".into()));
    }
    let Some(records) = review.get("selections").and_then(Value::as_array) else {
        return Err(AppError::Usage("invalid review.json selections".into()));
    };
    for record in records {
        let item = record
            .get("item_id")
            .and_then(Value::as_str)
            .filter(|id| batch.items.iter().any(|item| item.id == *id));
        let attempt = record
            .get("attempt_id")
            .and_then(Value::as_str)
            .filter(|value| id(value));
        let (Some(item), Some(_)) = (item, attempt) else {
            return Err(AppError::Usage(
                "invalid review.json selection reference".into(),
            ));
        };
        selections
            .entry(item)
            .and_modify(|selected| *selected = None)
            .or_insert(Some(record));
    }
    Ok(selections)
}

fn invalid_manifest(problem: &str) -> AppError {
    AppError::Usage(format!("batch.json: {problem}"))
}

fn valid_repo(repo: &Repo) -> bool {
    matches!(repo.kind.as_str(), "git" | "ironforge")
        && (repo.repo_id.is_none()
            || (repo.kind == "ironforge" && repo.repo_id.is_some_and(|id| id > 0)))
        && (network_identity(&repo.identity, repo.kind == "ironforge")
            || (repo.kind == "git" && absolute_path(Path::new(&repo.identity))))
        && repo
            .target_ref
            .strip_prefix("refs/heads/")
            .is_some_and(branch)
        && full_oid(&repo.base_oid)
        && repo
            .contract
            .as_ref()
            .is_none_or(|contract| id(&contract.server))
}

pub(crate) fn full_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64)
        && oid.bytes().all(|ch| ch.is_ascii_hexdigit())
        && oid.bytes().any(|ch| ch != b'0')
}

fn unique(items: &[String]) -> bool {
    items.iter().collect::<BTreeSet<_>>().len() == items.len()
}

fn required_text(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn id(value: &str) -> bool {
    let stem = value
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    value.len() <= 128
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && !value.ends_with('.')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit())
}

pub(crate) fn network_identity(value: &str, allow_prefix: bool) -> bool {
    let Some((authority, path)) = value.split_once('/') else {
        return false;
    };
    let host_valid = url::Url::parse(&format!("ssh://{authority}")).is_ok_and(|url| {
        url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && !authority.contains(['@', '\\', '?', '#', '%'])
    });
    let mut segments = path.split('/');
    let count = segments.clone().count();
    host_valid
        && count >= 2
        && (allow_prefix || count == 2)
        && segments.all(|segment| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        })
}

fn absolute_path(path: &Path) -> bool {
    path.is_absolute()
        && path.to_str().is_some_and(required_text)
        && !path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
}

fn relative_scope(path: &str) -> bool {
    required_text(path)
        && !path.contains(['\\', ':'])
        && path
            .trim_end_matches('/')
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
}

fn branch(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && !value.starts_with('-')
        && !value.starts_with("refs/")
        && !value.ends_with('.')
        && value != "@"
        && !value.contains("..")
        && !value.contains("@{")
        && !value
            .bytes()
            .any(|ch| ch <= b' ' || ch == 0x7f || b"~^:?*[\\".contains(&ch))
        && value
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}
