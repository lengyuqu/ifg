//! Account- and instance-scoped local filter definitions.

use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};

use super::CommandContext;
use crate::error::AppError;

const MAX_BYTES: usize = 64 * 1024;

pub(super) async fn path(
    ctx: &CommandContext,
    group: &'static str,
    name: &str,
) -> Result<PathBuf, AppError> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(AppError::Usage(
            "filter names must contain 1-64 letters, digits, '-' or '_'".into(),
        ));
    }
    let user_id = ctx.current_user().await?.id;
    let url = url::Url::parse(&ctx.host.url)
        .map_err(|_| AppError::Other("invalid filter instance URL".into()))?;
    let instance = format!(
        "{}{}",
        url.origin().ascii_serialization(),
        url.path().trim_end_matches('/')
    );
    let instance = format!("{:x}", Sha256::digest(instance));
    let config = crate::config::config_path()
        .ok_or_else(|| AppError::Other("cannot find the ifg configuration directory".into()))?;
    let dir = config
        .parent()
        .ok_or_else(|| AppError::Other("invalid ifg configuration directory".into()))?;
    Ok(dir
        .join("saved-filters-v1")
        .join(instance)
        .join(user_id.to_string())
        .join(group)
        .join(format!("{}.json", name.to_ascii_lowercase())))
}

pub(super) fn read<T: DeserializeOwned>(path: &Path) -> Result<T, AppError> {
    let missing =
        || AppError::NotFound("saved filter not found for this instance and account".into());
    let file = std::fs::File::open(path).map_err(|err| {
        if err.kind() == ErrorKind::NotFound {
            missing()
        } else {
            AppError::Other(format!("could not open saved filter: {err}"))
        }
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| AppError::Other(format!("could not read saved filter: {err}")))?;
    if bytes.len() > MAX_BYTES {
        return Err(AppError::Other("saved filter exceeds 64 KiB".into()));
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| AppError::Other("invalid saved filter definition".into()))
}

pub(super) fn save<T: Serialize>(path: &Path, value: &T) -> Result<(), AppError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| AppError::Other("could not encode saved filter definition".into()))?;
    if bytes.len() > MAX_BYTES {
        return Err(AppError::Usage("saved filter exceeds 64 KiB".into()));
    }
    let dir = path
        .parent()
        .ok_or_else(|| AppError::Other("invalid saved filter path".into()))?;
    let result = (|| {
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path).map_err(|err| err.error)?;
        Ok::<_, std::io::Error>(())
    })();
    match result {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Err(AppError::Usage(
            "a saved filter with that name already exists".into(),
        )),
        Err(err) => Err(AppError::Other(format!("could not save filter: {err}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_creates_do_not_replace_existing_definitions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("filter.json");
        save(&path, &vec!["first"]).unwrap();
        assert!(save(&path, &vec!["second"]).is_err());
        assert_eq!(read::<Vec<String>>(&path).unwrap(), vec!["first"]);
        assert!(matches!(
            read::<String>(&dir.path().join("missing")),
            Err(AppError::NotFound(_))
        ));
    }
}
