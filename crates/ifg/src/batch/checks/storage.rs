use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::error::AppError;

use super::{new_id, usage};

const MAX_RECORD: usize = 4 * 1024 * 1024;

pub(in crate::batch) fn directory(path: &Path) -> Result<PathBuf, AppError> {
    if path.components().any(|part| part == Component::ParentDir) {
        return Err(usage("directory traversal is not allowed"));
    }
    let path = path.components().collect::<PathBuf>();
    let metadata = fs::symlink_metadata(&path).map_err(io_error)?;
    if !metadata.is_dir() || is_link(&metadata) {
        return Err(usage("expected a directory without a symbolic link"));
    }
    path.canonicalize().map_err(io_error)
}

#[cfg(unix)]
pub(super) fn is_link(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
pub(super) fn is_link(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

pub(super) fn io_error(_: io::Error) -> AppError {
    AppError::Io("could not access collaboration records or checkout".into())
}

#[cfg(unix)]
mod imp {
    use super::*;
    use rustix::fs::{self as at, AtFlags, Mode, OFlags};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    const DIRECTORY: OFlags = OFlags::RDONLY
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC)
        .union(OFlags::DIRECTORY);
    const WRITE_FILE: OFlags = OFlags::RDWR
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC)
        .union(OFlags::NONBLOCK)
        .union(OFlags::CREATE);
    const PRIVATE: Mode = Mode::RUSR.union(Mode::WUSR);

    pub(super) struct Writer(File);

    impl Writer {
        pub(super) fn open(path: &Path) -> Result<Self, AppError> {
            let mut fd = at::open("/", DIRECTORY, Mode::empty()).map_err(error)?;
            for part in path.components() {
                if let Component::Normal(name) = part {
                    fd = at::openat(&fd, name, DIRECTORY, Mode::empty()).map_err(error)?;
                }
            }
            Ok(Self(fd.into()))
        }

        pub(super) fn child(&self, name: &str) -> Result<Self, AppError> {
            match at::mkdirat(&self.0, name, PRIVATE | Mode::XUSR) {
                Ok(()) => self.0.sync_all().map_err(io_error)?,
                Err(rustix::io::Errno::EXIST) => {}
                Err(err) => return Err(error(err)),
            }
            Ok(Self(
                at::openat(&self.0, name, DIRECTORY, Mode::empty())
                    .map_err(error)?
                    .into(),
            ))
        }

        pub(super) fn lock(&self, name: &str) -> Result<File, AppError> {
            let file: File = at::openat(&self.0, name, WRITE_FILE, PRIVATE)
                .map_err(error)?
                .into();
            let metadata = file.metadata().map_err(io_error)?;
            if !metadata.is_file() || metadata.nlink() != 1 {
                return Err(usage("unsafe collaboration lock file"));
            }
            lock_file(file)
        }

        pub(super) fn save(&self, name: &str, bytes: &[u8], replace: bool) -> Result<(), AppError> {
            let temp = format!(".{}.tmp", new_id("write")?);
            let mut file: File = at::openat(&self.0, &temp, WRITE_FILE | OFlags::EXCL, PRIVATE)
                .map_err(error)?
                .into();
            let result: Result<(), AppError> = (|| {
                file.write_all(bytes).map_err(io_error)?;
                file.sync_all().map_err(io_error)?;
                if replace {
                    at::renameat(&self.0, &temp, &self.0, name).map_err(error)?;
                } else {
                    at::linkat(&self.0, &temp, &self.0, name, AtFlags::empty()).map_err(error)?;
                }
                Ok(())
            })();
            let removed = at::unlinkat(&self.0, &temp, AtFlags::empty());
            result?;
            if !replace {
                removed.map_err(error)?;
            }
            self.0.sync_all().map_err(io_error)
        }
    }

    fn error(err: rustix::io::Errno) -> AppError {
        match err {
            rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR => {
                usage("unsafe collaboration record path")
            }
            rustix::io::Errno::EXIST => {
                AppError::Other("RESOURCE_BUSY: record already exists".into())
            }
            _ => io_error(err.into()),
        }
    }

    pub(super) fn readonly(path: &Path) -> io::Result<File> {
        let options = OFlags::NOFOLLOW | OFlags::NONBLOCK;
        File::options()
            .read(true)
            .custom_flags(options.bits() as i32)
            .open(path)
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    pub(super) struct Writer {
        path: PathBuf,
        _pinned: Vec<File>,
    }

    fn open_directory(path: &Path) -> Result<File, AppError> {
        let file = File::options()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(io_error)?;
        let metadata = file.metadata().map_err(io_error)?;
        if !metadata.is_dir() || is_link(&metadata) {
            return Err(usage("unsafe collaboration record directory"));
        }
        Ok(file)
    }

    impl Writer {
        pub(super) fn open(path: &Path) -> Result<Self, AppError> {
            let mut current = PathBuf::new();
            let mut pinned = Vec::new();
            for part in path.components() {
                current.push(part);
                if !matches!(part, Component::Prefix(_)) {
                    pinned.push(open_directory(&current)?);
                }
            }
            Ok(Self {
                path: path.into(),
                _pinned: pinned,
            })
        }

        pub(super) fn child(&self, name: &str) -> Result<Self, AppError> {
            let path = self.path.join(name);
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(io_error(error)),
            }
            Self::open(&path)
        }

        pub(super) fn lock(&self, name: &str) -> Result<File, AppError> {
            let file = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(self.path.join(name))
                .map_err(io_error)?;
            let metadata = file.metadata().map_err(io_error)?;
            if !metadata.is_file() || is_link(&metadata) {
                return Err(usage("unsafe collaboration lock file"));
            }
            lock_file(file)
        }

        pub(super) fn save(&self, name: &str, bytes: &[u8], replace: bool) -> Result<(), AppError> {
            let mut file = tempfile::NamedTempFile::new_in(&self.path).map_err(io_error)?;
            file.write_all(bytes).map_err(io_error)?;
            file.as_file().sync_all().map_err(io_error)?;
            let path = self.path.join(name);
            if replace {
                file.persist(path)
            } else {
                file.persist_noclobber(path)
            }
            .map_err(|err| io_error(err.error))?;
            Ok(())
        }
    }

    pub(super) fn readonly(path: &Path) -> io::Result<File> {
        File::options()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }
}

fn lock_file(file: File) -> Result<File, AppError> {
    file.try_lock().map_err(|err| match err {
        std::fs::TryLockError::WouldBlock => {
            AppError::Other("RESOURCE_BUSY: collaboration records are locked".into())
        }
        std::fs::TryLockError::Error(err) => io_error(err),
    })?;
    Ok(file)
}

pub(in crate::batch) struct Writer(imp::Writer);
impl Writer {
    pub(in crate::batch) fn open(path: &Path) -> Result<Self, AppError> {
        imp::Writer::open(path).map(Self)
    }

    pub(in crate::batch) fn child(&self, name: &str) -> Result<Self, AppError> {
        self.0.child(name).map(Self)
    }

    pub(in crate::batch) fn lock(&self, name: &str) -> Result<File, AppError> {
        self.0.lock(name)
    }

    pub(in crate::batch) fn save(
        &self,
        name: &str,
        value: &Value,
        replace: bool,
    ) -> Result<String, AppError> {
        let bytes = serde_json::to_vec(value).map_err(|_| usage("invalid collaboration record"))?;
        if bytes.len() > MAX_RECORD {
            return Err(usage("collaboration record exceeds its size limit"));
        }
        self.0.save(name, &bytes, replace)?;
        Ok(super::digest(&bytes))
    }
}

pub(in crate::batch) fn readonly(path: &Path) -> io::Result<File> {
    imp::readonly(path)
}

// A completed child must get a chance to seal its outcome even if another
// process has started its short record update in the meantime.
pub(in crate::batch) fn lock_to_seal(writer: &Writer, name: &str) -> Result<File, AppError> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match writer.lock(name) {
            Err(AppError::Other(message))
                if message.starts_with("RESOURCE_BUSY") && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            result => return result,
        }
    }
}
