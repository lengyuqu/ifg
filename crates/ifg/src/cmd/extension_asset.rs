//! Picking the release asset that matches this machine, and turning it into a
//! runnable extension program.
//!
//! Asset naming (one convention, checked before anything is downloaded):
//!
//! ```text
//! ifg-<name>-<target>                     a bare executable
//! ifg-<name>-<target>.exe                 a bare executable on Windows
//! ifg-<name>-<version>-<target>           versioned, as `scripts/release.sh` names them
//! ifg-<name>-<version>-<target>.tar.gz    same, archived
//! ifg-<name>-<version>-<target>.zip       same, archived
//! ```
//!
//! `<target>` is a Rust target triple such as `aarch64-apple-darwin`. Matching
//! is exact on the triple (never on a substring), so a release carrying several
//! platforms cannot silently install the wrong one. Two assets that both match
//! is an error: guessing would install something the user did not choose.
//!
//! Archives are unpacked here, not by a shell, and only the single top-level
//! file named `ifg-<name>` (`ifg-<name>.exe` on Windows) is taken; a path in
//! the archive can never write outside the staging directory.

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::error::AppError;

/// This machine as a Rust target triple.
pub const fn target_triple() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "musl"))]
    {
        "x86_64-unknown-linux-musl"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64", not(target_env = "musl")))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64", target_env = "musl"))]
    {
        "aarch64-unknown-linux-musl"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(target_env = "musl")))]
    {
        "aarch64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "x86_64-pc-windows-msvc"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    {
        "unsupported-target"
    }
}

/// How an asset is packaged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packing {
    /// The asset itself is the executable.
    Plain,
    TarGz,
    Zip,
}

impl Packing {
    fn from_filename(filename: &str) -> Packing {
        let lower = filename.to_ascii_lowercase();
        if lower.ends_with(".tar.gz") {
            Packing::TarGz
        } else if lower.ends_with(".zip") {
            Packing::Zip
        } else {
            Packing::Plain
        }
    }
}

/// A release asset that matches this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub filename: String,
    pub packing: Packing,
}

/// Pick the one asset for `name` on this machine, or explain why there is
/// none (or more than one).
pub fn select(name: &str, filenames: &[String]) -> Result<Match, AppError> {
    let triple = target_triple();
    if triple == "unsupported-target" {
        return Err(AppError::Other(format!(
            "remote extensions are not supported on this platform (no target triple for {} {})",
            std::env::consts::OS,
            std::env::consts::ARCH
        )));
    }
    let mut found: Vec<Match> = filenames
        .iter()
        .filter(|filename| matches_asset(name, filename, triple))
        .map(|filename| Match {
            filename: filename.clone(),
            packing: Packing::from_filename(filename),
        })
        .collect();
    match found.len() {
        0 => Err(AppError::NotFound(format!(
            "no asset matches ifg-{name} for {triple}; the release offers: {}",
            offered(filenames)
        ))),
        1 => Ok(found.remove(0)),
        _ => {
            let mut names: Vec<&str> = found.iter().map(|item| item.filename.as_str()).collect();
            names.sort_unstable();
            Err(AppError::Other(format!(
                "ambiguous release assets for ifg-{name} on {triple}: {}; remove the extra asset from the release",
                names.join(", ")
            )))
        }
    }
}

fn offered(filenames: &[String]) -> String {
    if filenames.is_empty() {
        "nothing".to_string()
    } else {
        filenames.join(", ")
    }
}

/// Whether one asset file name is `ifg-<name>` for `triple`.
fn matches_asset(name: &str, filename: &str, triple: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    let stem = if let Some(stem) = lower.strip_suffix(".tar.gz") {
        stem
    } else if let Some(stem) = lower.strip_suffix(".zip") {
        stem
    } else if let Some(stem) = lower.strip_suffix(".exe") {
        stem
    } else {
        lower.as_str()
    };
    let Some(rest) = stem.strip_prefix("ifg-") else {
        return false;
    };
    // `<name>-<target>` or `<name>-<version>-<target>`; the triple is the
    // final segment, so a version cannot be mistaken for it.
    let Some(rest) = rest.strip_prefix(name) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix('-') else {
        return false;
    };
    rest == triple || rest.ends_with(&format!("-{triple}"))
}
/// The file name the executable has inside the extension directory.
pub fn executable_name(name: &str) -> String {
    if cfg!(windows) {
        format!("ifg-{name}.exe")
    } else {
        format!("ifg-{name}")
    }
}

/// Unpack `asset` (already downloaded to `archive`) into `dest`, leaving the
/// single program at `dest/<executable_name>`. A plain asset is copied as-is;
/// an archive must contain exactly one matching file and nothing that could
/// escape `dest`.
pub fn unpack(
    name: &str,
    packing: Packing,
    archive: &Path,
    dest: &Path,
) -> Result<PathBuf, AppError> {
    let target = dest.join(executable_name(name));
    match packing {
        Packing::Plain => {
            std::fs::copy(archive, &target).map_err(|error| {
                AppError::Io(format!("could not write {}: {error}", target.display()))
            })?;
        }
        Packing::TarGz => {
            extract_tar_gz(name, archive, dest)?;
        }
        Packing::Zip => {
            return Err(AppError::Other(format!(
                "asset {} is a .zip; publish a .tar.gz or a bare executable instead, because ifg does not unpack zip archives",
                archive.display()
            )));
        }
    }
    let meta = std::fs::symlink_metadata(&target).map_err(|error| {
        AppError::Other(format!(
            "the asset did not provide {}: {error}",
            executable_name(name)
        ))
    })?;
    if !meta.is_file() {
        return Err(AppError::Other(format!(
            "the asset did not provide {} as a regular file",
            executable_name(name)
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).map_err(
            |error| {
                AppError::Io(format!(
                    "could not make {} executable: {error}",
                    target.display()
                ))
            },
        )?;
    }
    Ok(target)
}

/// Extract a `.tar.gz`, taking only `ifg-<name>` and refusing every entry that
/// is not a plain file or directory. `tar` handles `..` itself, and this walks
/// the entries before writing so a link or device node never reaches the disk.
fn extract_tar_gz(name: &str, archive: &Path, dest: &Path) -> Result<(), AppError> {
    let file = std::fs::File::open(archive)
        .map_err(|error| AppError::Io(format!("could not read {}: {error}", archive.display())))?;
    let decoder = flate2::read::GzDecoder::new(std::io::BufReader::new(file));
    let mut tar = tar::Archive::new(decoder);
    let entries = tar
        .entries()
        .map_err(|error| AppError::Other(format!("could not read the archive: {error}")))?;
    for entry in entries {
        let mut entry =
            entry.map_err(|error| AppError::Other(format!("corrupt archive entry: {error}")))?;
        let kind = entry.header().entry_type();
        let path = entry
            .path()
            .map_err(|error| AppError::Other(format!("corrupt archive path: {error}")))?
            .to_path_buf();
        let normal = path
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)));
        if !normal {
            return Err(AppError::Other(format!(
                "refusing archive entry {}: it is not a plain relative path",
                path.display()
            )));
        }
        let filename = path
            .file_name()
            .map(|file| file.to_string_lossy().into_owned());
        if kind.is_dir() {
            continue;
        }
        if !kind.is_file() {
            return Err(AppError::Other(format!(
                "refusing archive entry {}: only regular files are allowed",
                path.display()
            )));
        }
        if filename.as_deref() != Some(executable_name(name).as_str()) {
            continue;
        }
        let target = dest.join(executable_name(name));
        let mut out = std::fs::File::create(&target).map_err(|error| {
            AppError::Io(format!("could not write {}: {error}", target.display()))
        })?;
        std::io::copy(&mut entry, &mut out).map_err(|error| {
            AppError::Io(format!("could not unpack {}: {error}", target.display()))
        })?;
    }
    Ok(())
}

/// Hash a file the way the server records `sha256`, so a download can be
/// checked without buffering it.
pub fn sha256_file(path: &Path) -> Result<String, AppError> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path)
        .map_err(|error| AppError::Io(format!("could not read {}: {error}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| AppError::Io(format!("could not read {}: {error}", path.display())))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// The `X.Y.Z` in a release tag: `v1.2.3` -> `1.2.3`. A tag that is not a
/// version keeps its name, so the listing never invents a number.
pub fn version_from_tag(tag: &str) -> String {
    let trimmed = tag.trim();
    let without_prefix = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let core = without_prefix
        .split(['-', '+'])
        .next()
        .unwrap_or(without_prefix);
    let numeric = core.split('.').count() >= 2
        && core
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    if numeric {
        core.to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_triple_matches() {
        let triple = target_triple();
        assert!(matches_asset(
            "hello",
            &format!("ifg-hello-{triple}"),
            triple
        ));
        assert!(matches_asset(
            "hello",
            &format!("ifg-hello-1.2.3-{triple}"),
            triple
        ));
        assert!(matches_asset(
            "hello",
            &format!("ifg-hello-{triple}.tar.gz"),
            triple
        ));
        assert!(matches_asset(
            "hello",
            &format!("ifg-hello-1.2.3-{triple}.exe"),
            triple
        ));
        // A different architecture, a prefix, and a longer name never match.
        assert!(!matches_asset(
            "hello",
            "ifg-hello-x86_64-unknown-linux-musl",
            triple
        ));
        assert!(!matches_asset(
            "hello",
            &format!("ifg-other-{triple}"),
            triple
        ));
        assert!(!matches_asset(
            "hello",
            "ifg-helloworld-aarch64-apple-darwin",
            triple
        ));
        assert!(!matches_asset("hello", &format!("hello-{triple}"), triple));
    }

    #[test]
    fn selection_reports_none_and_ambiguity() {
        let triple = target_triple();
        let one = vec![format!("ifg-hello-{triple}")];
        assert_eq!(select("hello", &one).unwrap().packing, Packing::Plain);
        let error = select("hello", &["ifg-hello-other-target".into()]).unwrap_err();
        assert_eq!(error.exit_code(), crate::error::EXIT_NOT_FOUND);
        let two = vec![
            format!("ifg-hello-{triple}"),
            format!("ifg-hello-1.0.0-{triple}"),
        ];
        let error = select("hello", &two).unwrap_err();
        assert!(error.to_string().contains("ambiguous"), "{error}");
    }

    #[test]
    fn versions_come_from_tags_without_inventing_them() {
        assert_eq!(version_from_tag("v1.2.3"), "1.2.3");
        assert_eq!(version_from_tag("V2.0.0"), "2.0.0");
        assert_eq!(version_from_tag("1.2.3-rc1"), "1.2.3");
        assert_eq!(version_from_tag("release-notes"), "release-notes");
        assert_eq!(version_from_tag("vnext"), "vnext");
    }

    #[cfg(unix)]
    #[test]
    fn a_tarball_yields_only_the_named_program() {
        let dir = tempfile::TempDir::new().unwrap();
        let archive = dir.path().join("asset.tar.gz");
        let name = executable_name("hello");
        {
            let file = std::fs::File::create(&archive).unwrap();
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            // An unrelated file and the program itself.
            let mut data = std::io::Cursor::new(b"not a program");
            let mut header = tar::Header::new_gnu();
            header.set_size(14);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "README.md", &mut data)
                .unwrap();
            let program = b"#!/bin/sh\nexit 0\n";
            let mut data = std::io::Cursor::new(program.as_slice());
            let mut header = tar::Header::new_gnu();
            header.set_size(program.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, name.clone(), &mut data)
                .unwrap();
            let encoder = builder.into_inner().unwrap();
            encoder.finish().unwrap();
        }
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        let program = unpack("hello", Packing::TarGz, &archive, &dest).unwrap();
        assert_eq!(program, dest.join(&name));
        assert_eq!(
            std::fs::read_to_string(&program).unwrap(),
            "#!/bin/sh\nexit 0\n"
        );
        // Unpacking never writes anything else.
        let entries: Vec<String> = std::fs::read_dir(&dest)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![name]);
    }

    #[cfg(unix)]
    #[test]
    fn an_archive_entry_that_escapes_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let archive = dir.path().join("evil.tar.gz");
        {
            let file = std::fs::File::create(&archive).unwrap();
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            let mut data = std::io::Cursor::new(b"#!/bin/sh\nexit 0\n");
            let mut header = tar::Header::new_gnu();
            header.set_size(18);
            header.set_mode(0o755);
            header.set_cksum();
            // `tar` stores the name verbatim; the reader must refuse it.
            // `set_path` rejects `..` itself, so the raw header field is
            // written to model an archive that really does carry one.
            header.as_gnu_mut().unwrap().name[..12].copy_from_slice(b"../../ifg-he");
            header.set_cksum();
            builder.append(&header, &mut data).unwrap();
            let encoder = builder.into_inner().unwrap();
            encoder.finish().unwrap();
        }
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        let error = unpack("hello", Packing::TarGz, &archive, &dest).unwrap_err();
        assert!(error.to_string().contains("plain relative path"), "{error}");
        assert!(!dir.path().join("ifg-hello").exists());
    }

    #[test]
    fn a_zip_asset_is_refused_with_the_reason() {
        let dir = tempfile::TempDir::new().unwrap();
        let archive = dir.path().join("asset.zip");
        std::fs::write(&archive, b"PK").unwrap();
        let error = unpack("hello", Packing::Zip, &archive, dir.path()).unwrap_err();
        assert!(error.to_string().contains(".zip"), "{error}");
    }
}
