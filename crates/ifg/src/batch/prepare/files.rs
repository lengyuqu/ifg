use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::batch::observe::records::{Directory, RecordError};
use crate::error::AppError;

use super::invalid;

const FILE_LIMIT: u64 = 4 * 1024 * 1024;

pub(in crate::batch) fn io_error(path: &Path, error: io::Error) -> AppError {
    AppError::Io(format!("{}: {error}", path.display()))
}

fn metadata(path: &Path) -> Result<Option<Metadata>, AppError> {
    match fs::symlink_metadata(path) {
        Ok(info) => {
            #[cfg(windows)]
            let reparse = {
                use std::os::windows::fs::MetadataExt;
                info.file_attributes() & 0x0400 != 0
            };
            #[cfg(not(windows))]
            let reparse = false;
            if reparse || info.file_type().is_symlink() {
                return Err(invalid(format!("unsafe link at {}", path.display())));
            }
            Ok(Some(info))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(path, error)),
    }
}

pub(in crate::batch) fn absolute(path: &Path) -> Result<PathBuf, AppError> {
    if path.as_os_str().is_empty()
        || path.components().any(|part| part == Component::ParentDir)
        || !path
            .to_str()
            .is_some_and(|text| !text.chars().any(char::is_control))
    {
        return Err(invalid(format!("unsafe path {}", path.display())));
    }
    std::path::absolute(path)
        .map(|path| path.components().collect())
        .map_err(|error| io_error(path, error))
}

pub(in crate::batch) fn dir(path: &Path, create: bool) -> Result<bool, AppError> {
    let mut current = PathBuf::new();
    let mut exists = true;
    for part in path.components() {
        if part == Component::ParentDir {
            return Err(invalid(format!("unsafe directory {}", path.display())));
        }
        current.push(part);
        if matches!(part, Component::Prefix(_)) {
            continue;
        }
        match metadata(&current)? {
            Some(info) if info.is_dir() => {}
            Some(_) => return Err(invalid(format!("not a directory: {}", current.display()))),
            None if create => {
                if let Err(error) = fs::create_dir(&current) {
                    if error.kind() != io::ErrorKind::AlreadyExists {
                        return Err(io_error(&current, error));
                    }
                }
                if !metadata(&current)?.is_some_and(|info| info.is_dir()) {
                    return Err(invalid(format!("unsafe directory {}", current.display())));
                }
            }
            None => {
                exists = false;
                break;
            }
        }
    }
    Ok(exists)
}

pub(in crate::batch) fn existing_dir(path: &Path) -> Result<PathBuf, AppError> {
    let path = absolute(path)?;
    if !dir(&path, false)? {
        return Err(AppError::NotFound(path.display().to_string()));
    }
    fs::canonicalize(&path).map_err(|error| io_error(&path, error))
}

fn parts(path: &Path) -> Result<(&Path, &OsStr), AppError> {
    path.parent()
        .zip(path.file_name())
        .ok_or_else(|| invalid(format!("expected a file path: {}", path.display())))
}

pub(in crate::batch) fn json_file(path: &Path) -> Result<Option<Value>, AppError> {
    let (parent, name) = parts(path)?;
    if !dir(parent, false)? {
        return Ok(None);
    }
    verify_regular(path)?;
    let directory = Directory::open(parent).map_err(|error| error.input("input directory"))?;
    match directory.read(&[name]) {
        Ok((value, _)) => Ok(Some(value)),
        Err(RecordError::Missing) => Ok(None),
        Err(error) => Err(error.input(&path.display().to_string())),
    }
}

pub(in crate::batch) fn require_json(path: &Path) -> Result<Value, AppError> {
    json_file(path)?.ok_or_else(|| AppError::NotFound(path.display().to_string()))
}

pub(in crate::batch) fn lock(path: &Path) -> Result<File, AppError> {
    let options = protected_options();
    let mut options = options;
    options.read(true).write(true).create(true);
    let file = options.open(path).map_err(|error| io_error(path, error))?;
    verify_open(path, &file)?;
    match file.try_lock() {
        Ok(()) => {
            verify_open(path, &file)?;
            Ok(file)
        }
        Err(std::fs::TryLockError::WouldBlock) => Err(AppError::Other(format!(
            "RESOURCE_BUSY: batch lock at {}",
            path.display()
        ))),
        Err(std::fs::TryLockError::Error(error)) => Err(io_error(path, error)),
    }
}

fn protected_options() -> fs::OpenOptions {
    let mut options = File::options();
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    options
}

fn is_single_file(metadata: &Metadata) -> bool {
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.nlink() == 1
    }
    #[cfg(windows)]
    {
        true
    }
}

fn verify_regular(path: &Path) -> Result<Option<Metadata>, AppError> {
    let info = metadata(path)?;
    if info.as_ref().is_some_and(|info| !is_single_file(info)) {
        return Err(invalid(format!("unsafe file {}", path.display())));
    }
    Ok(info)
}

fn verify_open(path: &Path, file: &File) -> Result<(), AppError> {
    let actual = file.metadata().map_err(|error| io_error(path, error))?;
    let expected = verify_regular(path)?;
    if !expected.is_some_and(|expected| same_file(&expected, &actual)) {
        return Err(invalid(format!("file changed at {}", path.display())));
    }
    Ok(())
}

pub(in crate::batch) fn same_file(first: &Metadata, second: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        first.dev() == second.dev() && first.ino() == second.ino()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        first.creation_time() == second.creation_time()
            && first.file_attributes() == second.file_attributes()
    }
}

pub(in crate::batch) fn bytes(path: &Path) -> Result<Option<Vec<u8>>, AppError> {
    let (parent, _) = parts(path)?;
    if !dir(parent, false)? || verify_regular(path)?.is_none() {
        return Ok(None);
    }
    let file = protected_options()
        .read(true)
        .open(path)
        .map_err(|error| io_error(path, error))?;
    verify_open(path, &file)?;
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| io_error(path, error))?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err(invalid(format!("file too large: {}", path.display())));
    }
    Ok(Some(bytes))
}

pub(in crate::batch) fn publish(
    path: &Path,
    content: &[u8],
    previous: Option<&[u8]>,
) -> Result<(), AppError> {
    let (parent, _) = parts(path)?;
    if !dir(parent, false)? {
        return Err(AppError::NotFound(parent.display().to_string()));
    }
    if content.len() as u64 > FILE_LIMIT {
        return Err(invalid(format!("file too large: {}", path.display())));
    }
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).map_err(|error| io_error(path, error))?;
    temp.write_all(content)
        .map_err(|error| io_error(path, error))?;
    temp.as_file()
        .sync_all()
        .map_err(|error| io_error(path, error))?;
    if let Some(expected) = previous {
        if bytes(path)?.as_deref() != Some(expected) {
            return Err(invalid(format!("file changed at {}", path.display())));
        }
        temp.persist(path)
    } else {
        temp.persist_noclobber(path)
    }
    .map_err(|error| io_error(path, error.error))?;

    #[cfg(unix)]
    File::open(parent)
        .and_then(|parent| parent.sync_all())
        .map_err(|error| io_error(parent, error))?;
    Ok(())
}

pub(in crate::batch) fn check_spelling(path: &Path) -> Result<(), AppError> {
    let Some((parent, name)) = path.parent().zip(path.file_name()) else {
        return Ok(());
    };
    if !dir(parent, false)? {
        return Ok(());
    }
    let folded = name.to_string_lossy().to_lowercase();
    for entry in fs::read_dir(parent).map_err(|error| io_error(parent, error))? {
        let entry = entry.map_err(|error| io_error(parent, error))?;
        if entry.file_name() != name && entry.file_name().to_string_lossy().to_lowercase() == folded
        {
            return Err(invalid(format!(
                "case-equivalent path collision: {} and {}",
                path.display(),
                entry.path().display()
            )));
        }
    }
    Ok(())
}

/// Normalize the existing prefix without accepting symlinks or junctions.
pub(in crate::batch) fn resolved(path: &Path) -> Result<PathBuf, AppError> {
    let path = absolute(path)?;
    let mut prefix = path.as_path();
    while !dir(prefix, false)? {
        prefix = prefix
            .parent()
            .ok_or_else(|| invalid(format!("unsafe path {}", path.display())))?;
    }
    let existing = fs::canonicalize(prefix).map_err(|error| io_error(prefix, error))?;
    let suffix = path.strip_prefix(prefix).expect("existing ancestor");
    if suffix.as_os_str().is_empty() {
        Ok(existing)
    } else {
        Ok(existing.join(suffix))
    }
}
