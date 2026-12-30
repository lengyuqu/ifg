//! Flat, bounded bundle I/O, anchored to opened directories on Unix.
use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use super::{MAX_FILES, MAX_FILE_BYTES};
use crate::error::AppError;

pub(in crate::batch::audit) fn publish(
    path: &Path,
    files: &[(String, Vec<u8>)],
) -> Result<(), AppError> {
    let name = path
        .file_name()
        .ok_or_else(|| AppError::Usage("bundle destination must name a new directory".into()))?;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    platform::publish(parent, name, files).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            AppError::Usage("bundle destination already exists".into())
        } else if error.kind() == io::ErrorKind::InvalidInput {
            AppError::Usage(
                "use an existing parent directory without symbolic links or '..' for --export"
                    .into(),
            )
        } else {
            AppError::Io(format!("could not publish bundle: {error}"))
        }
    })
}

pub(super) use platform::Reader;

#[cfg(unix)]
mod platform {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::Read;
    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    use std::io::Write;
    use std::path::Component;

    use rustix::fs::{self, Dir, Mode, OFlags, CWD};

    use super::*;

    const DIR_FLAGS: OFlags = OFlags::RDONLY
        .union(OFlags::CLOEXEC)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::DIRECTORY);

    fn directory(path: &Path) -> io::Result<File> {
        let start = if path.is_absolute() { "/" } else { "." };
        let mut root: File = fs::openat(CWD, start, DIR_FLAGS, Mode::empty())?.into();
        for component in path.components() {
            match component {
                Component::RootDir | Component::CurDir => {}
                Component::Normal(name) => {
                    root = fs::openat(&root, name, DIR_FLAGS, Mode::empty())?.into();
                }
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            }
        }
        Ok(root)
    }

    pub(in crate::batch::audit::bundle) struct Reader(File);

    impl Reader {
        pub(in crate::batch::audit::bundle) fn open(path: &Path) -> io::Result<Self> {
            Ok(Self(directory(path)?))
        }

        pub(in crate::batch::audit::bundle) fn names(&self) -> io::Result<BTreeSet<String>> {
            let mut names = BTreeSet::new();
            for entry in Dir::read_from(&self.0)? {
                let entry = entry?;
                let name = entry.file_name().to_bytes();
                if matches!(name, b"." | b"..") {
                    continue;
                }
                let name = std::str::from_utf8(name).map_err(io::Error::other)?;
                if name.len() > 32 || names.len() == MAX_FILES {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                names.insert(name.to_owned());
            }
            Ok(names)
        }

        pub(in crate::batch::audit::bundle) fn read(&self, name: &str) -> io::Result<Vec<u8>> {
            let file: File = fs::openat(
                &self.0,
                name,
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .map_err(|error| {
                if matches!(error, rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) {
                    io::ErrorKind::InvalidData.into()
                } else {
                    io::Error::from(error)
                }
            })?
            .into();
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut bytes = Vec::new();
            file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_FILE_BYTES {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(bytes)
        }
    }

    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    pub(super) fn publish(
        parent: &Path,
        name: &OsStr,
        files: &[(String, Vec<u8>)],
    ) -> io::Result<()> {
        // O_NOFOLLOW with O_DIRECTORY can report either ENOTDIR or ELOOP.
        // Keep the original no-follow walk and explain the rejected input.
        let parent = directory(parent).map_err(|error| {
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) || error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())
            {
                io::Error::from(io::ErrorKind::InvalidInput)
            } else {
                error
            }
        })?;
        let mut random = [0; 16];
        getrandom::fill(&mut random)
            .map_err(|_| io::Error::other("could not name staging directory"))?;
        let random = super::super::digest(&random);
        let temporary = format!(".ifg-bundle-{}", &random[7..31]);
        fs::mkdirat(&parent, temporary.as_str(), Mode::RWXU)?;
        let directory = match fs::openat(&parent, temporary.as_str(), DIR_FLAGS, Mode::empty()) {
            Ok(directory) => File::from(directory),
            Err(error) => {
                let _ = fs::unlinkat(&parent, temporary.as_str(), fs::AtFlags::REMOVEDIR);
                return Err(error.into());
            }
        };
        let mut created = Vec::new();
        let result = (|| {
            for (name, bytes) in files {
                let mut file: File = fs::openat(
                    &directory,
                    name.as_str(),
                    OFlags::WRONLY
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    Mode::RUSR | Mode::WUSR,
                )?
                .into();
                created.push(name.as_str());
                file.write_all(bytes)?;
                file.sync_all()?;
            }
            directory.sync_all()?;
            fs::renameat_with(
                &parent,
                temporary.as_str(),
                &parent,
                name,
                fs::RenameFlags::NOREPLACE,
            )?;
            Ok(())
        })();
        if result.is_err() {
            for name in created {
                let _ = fs::unlinkat(&directory, name, fs::AtFlags::empty());
            }
            let _ = fs::unlinkat(&parent, temporary.as_str(), fs::AtFlags::REMOVEDIR);
        }
        result
    }

    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    pub(super) fn publish(
        _parent: &Path,
        _name: &OsStr,
        _files: &[(String, Vec<u8>)],
    ) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::OsStr;
    use std::fs;
    use std::path::PathBuf;

    use crate::batch::observe::records::{Directory, RecordError};

    use super::*;

    pub(in crate::batch::audit::bundle) struct Reader {
        root: PathBuf,
        directory: Directory,
    }

    impl Reader {
        pub(in crate::batch::audit::bundle) fn open(path: &Path) -> io::Result<Self> {
            Ok(Self {
                root: std::path::absolute(path)?,
                directory: Directory::open(path).map_err(io_error)?,
            })
        }

        pub(in crate::batch::audit::bundle) fn names(&self) -> io::Result<BTreeSet<String>> {
            let mut names = BTreeSet::new();
            for entry in fs::read_dir(&self.root)? {
                let name = entry?
                    .file_name()
                    .into_string()
                    .map_err(|_| io::ErrorKind::InvalidData)?;
                if name.len() > 32 || names.len() == MAX_FILES {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                names.insert(name);
            }
            Ok(names)
        }

        pub(in crate::batch::audit::bundle) fn read(&self, name: &str) -> io::Result<Vec<u8>> {
            let bytes = self.directory.read_bytes(&[name]).map_err(io_error)?;
            if bytes.len() as u64 > MAX_FILE_BYTES {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(bytes)
        }
    }

    fn io_error(error: RecordError) -> io::Error {
        match error {
            RecordError::Missing => io::ErrorKind::NotFound,
            RecordError::Invalid => io::ErrorKind::InvalidData,
            RecordError::Unavailable => io::ErrorKind::Other,
        }
        .into()
    }

    pub(super) fn publish(
        parent: &Path,
        name: &OsStr,
        files: &[(String, Vec<u8>)],
    ) -> io::Result<()> {
        use std::io::Write;

        // Hold the parent and its ancestors open without delete or write sharing.
        let _parent = Directory::open(parent).map_err(io_error)?;
        let temporary = tempfile::Builder::new()
            .prefix(".ifg-bundle-")
            .tempdir_in(parent)?;
        for (name, bytes) in files {
            let mut file = fs::File::options()
                .write(true)
                .create_new(true)
                .open(temporary.path().join(name))?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        // Win32 MoveFileEx cannot replace a directory with a directory.
        fs::rename(temporary.path(), parent.join(name)).map_err(|error| {
            if parent.join(name).symlink_metadata().is_ok() {
                io::ErrorKind::AlreadyExists.into()
            } else {
                error
            }
        })
    }
}
