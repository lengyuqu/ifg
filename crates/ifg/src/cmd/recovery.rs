//! Private journals for multi-step writes and creation with an uncertain result.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::CommandContext;
use crate::{config, context::RepoContext, error::AppError, secure_file};

pub(super) mod batch;
mod create;
pub(super) use create::{begin_create, recover_create, CreateInput, FollowUps, Upload};

const VERSION: u32 = 1;
const MAX_RECORD: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Operation {
    IssueCreate,
    PrCreate,
    IssueAttachments,
    PrAttachments,
}

impl Operation {
    fn is_issue(self) -> bool {
        matches!(self, Self::IssueCreate | Self::IssueAttachments)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::IssueCreate => "issue-create",
            Self::PrCreate => "pr-create",
            Self::IssueAttachments => "issue-attachments",
            Self::PrAttachments => "pr-attachments",
        }
    }

    fn command(self) -> &'static str {
        match self {
            Self::IssueCreate => "issue create",
            Self::PrCreate => "pr create",
            Self::IssueAttachments => "issue attachment resume",
            Self::PrAttachments => "pr attachment resume",
        }
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Scope {
    instance: String,
    pub repo_id: i64,
    pub actor_id: i64,
    pub recoverable_attachments: bool,
    pub review_attachments: bool,
    operation: Operation,
}

impl Scope {
    /// Old servers and older permission surfaces can continue to run the
    /// established single-write command. Recovery requires a server identity
    /// and an atomic create receipt before it enables replay.
    pub async fn resolve(
        ctx: &CommandContext,
        repo: &RepoContext,
        operation: Operation,
    ) -> Result<Option<Self>, AppError> {
        let metadata = match ctx.client.repos().get_raw(&repo.owner, &repo.name).await {
            Ok(value) => value,
            Err(error) if error.is_not_found() => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        Self::from_repository(ctx, operation, &metadata)
    }

    pub fn from_repository(
        ctx: &CommandContext,
        operation: Operation,
        metadata: &Value,
    ) -> Result<Option<Self>, AppError> {
        if metadata["supports_write_recovery"] != true {
            return Ok(None);
        }
        let id = |field: &str| {
            metadata[field]
                .as_i64()
                .filter(|id| *id > 0)
                .ok_or_else(|| {
                    AppError::Other("server did not identify the recovery target".into())
                })
        };
        // Only the non-secret identity is needed locally. Do not retain any
        // configured URL userinfo, headers or source authentication.
        let mut url = url::Url::parse(&ctx.host.url)
            .map_err(|_| AppError::Usage("invalid recovery instance URL".into()))?;
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.set_query(None);
        url.set_fragment(None);
        Ok(Some(Self {
            instance: sha256(url.as_str().trim_end_matches('/').as_bytes()),
            repo_id: id("id")?,
            actor_id: id("recovery_actor_id").map_err(|_| {
                AppError::Auth(
                    "write recovery needs an authenticated account for the selected repository"
                        .into(),
                )
            })?,
            recoverable_attachments: metadata["supports_recoverable_attachments"] == true,
            review_attachments: metadata["supports_pr_review_attachments"] == true,
            operation,
        }))
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Object {
    pub id: i64,
    pub number: i64,
}

impl Object {
    pub fn from_response(value: &Value) -> Result<Self, AppError> {
        match (value["id"].as_i64(), value["number"].as_i64()) {
            (Some(id), Some(number)) if id > 0 && number > 0 => Ok(Self { id, number }),
            _ => Err(AppError::Other(
                "server response lacks a stable object ID or number; inspect the operation before retrying".into(),
            )),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct InputFile {
    path: PathBuf,
    digest: String,
}

impl InputFile {
    pub fn body(source: &str, body: &str) -> Result<Self, AppError> {
        let path = if source == "-" {
            PathBuf::from("-")
        } else {
            fs::canonicalize(source).map_err(journal_io)?
        };
        Ok(Self {
            path,
            digest: sha256(body.as_bytes()),
        })
    }

    pub fn read_body(&self, stdin_requested: bool) -> Result<String, AppError> {
        if self.path == Path::new("-") && !stdin_requested {
            return Err(AppError::Usage(
                "recovery needs the original standard input again; pass --body-file -".into(),
            ));
        }
        let path = self
            .path
            .to_str()
            .ok_or_else(|| AppError::Usage("body path is not valid UTF-8".into()))?;
        let body = super::read_input(path, "body")?;
        let body = super::strip_bom(&body);
        if sha256(body.as_bytes()) != self.digest {
            return Err(AppError::Other(
                "the original body file changed; restore the original file or provide explicit new input".into(),
            ));
        }
        Ok(body.into())
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    id: String,
    scope: Scope,
    /// JSON request input only. File contents are reconstructed from the
    /// original path and checked against its digest before writing.
    request: Value,
    body_file: Option<InputFile>,
    follow_ups: Value,
    object: Option<Object>,
}

pub(super) struct Journal {
    path: PathBuf,
    record: Record,
    _lock: File,
}

impl Journal {
    pub fn begin(
        scope: Scope,
        mut request: Value,
        body_file: Option<InputFile>,
        follow_ups: Value,
    ) -> Result<Self, AppError> {
        let (directory, lock) = lock_scope(&scope)?;
        let id = new_id()?;
        if body_file.is_some() {
            request["body"] = Value::Null;
        }
        let journal = Self {
            path: directory.join(format!("{id}.json")),
            record: Record {
                version: VERSION,
                id,
                scope,
                request,
                body_file,
                follow_ups,
                object: None,
            },
            _lock: lock,
        };
        journal.save()?;
        Ok(journal)
    }

    pub fn load(scope: Scope, selection: &str) -> Result<Self, AppError> {
        let (directory, lock) = lock_scope(&scope)?;
        let path = if selection == "latest" {
            latest_record(&directory)?
        } else if valid_id(selection) {
            directory.join(format!("{selection}.json"))
        } else {
            return Err(AppError::Usage("invalid recovery record ID".into()));
        };
        let record = load_private(&path)?;
        if record.version != VERSION
            || record.scope != scope
            || !valid_id(&record.id)
            || path.file_stem().and_then(|name| name.to_str()) != Some(&record.id)
        {
            return Err(AppError::Other(
                "recovery record does not match this instance, account, repository and command"
                    .into(),
            ));
        }
        Ok(Self {
            path,
            record,
            _lock: lock,
        })
    }

    pub fn id(&self) -> &str {
        &self.record.id
    }

    pub fn scope(&self) -> &Scope {
        &self.record.scope
    }

    pub fn update_input(
        &mut self,
        mut value: Value,
        file: Option<InputFile>,
    ) -> Result<(), AppError> {
        if file.is_some() {
            value["body"] = Value::Null;
        }
        self.record.request = value;
        self.record.body_file = file;
        self.save()
    }

    pub fn known_object(&self) -> Option<Object> {
        self.record.object
    }

    pub fn confirm_object(&mut self, object: Object) -> Result<(), AppError> {
        if self.record.object.is_some_and(|known| known != object) {
            return Err(AppError::Other(
                "create receipt changed its object identity".into(),
            ));
        }
        self.record.object = Some(object);
        self.save()
    }

    pub fn request(&self, stdin_requested: bool) -> Result<Value, AppError> {
        let mut request = self.record.request.clone();
        if let Some(file) = &self.record.body_file {
            request["body"] = Value::String(file.read_body(stdin_requested)?);
        }
        Ok(request)
    }

    pub fn follow_ups(&self) -> &Value {
        &self.record.follow_ups
    }

    pub fn checkpoint_follow_ups(&mut self, value: Value) -> Result<(), AppError> {
        self.record.follow_ups = value;
        self.save()
    }

    pub fn finish(self) -> Result<(), AppError> {
        fs::remove_file(&self.path).map_err(journal_io)?;
        sync_parent(&self.path)
    }

    fn retry_command(&self, repo: &RepoContext) -> String {
        let operation = self.record.scope.operation;
        let repo = crate::output::sanitize(&repo.to_string()).replace('\'', "'\\''");
        let command = operation.command();
        let id = self.id();
        if matches!(
            operation,
            Operation::IssueAttachments | Operation::PrAttachments
        ) {
            format!("ifg -R '{repo}' {command} {id}")
        } else {
            format!("ifg -R '{repo}' {command} --recover={id}")
        }
    }

    pub fn with_retry_hint(&self, repo: &RepoContext, error: AppError) -> AppError {
        eprintln!(
            "With the same instance and account, run: {}",
            self.retry_command(repo)
        );
        error
    }

    fn save(&self) -> Result<(), AppError> {
        let bytes = serde_json::to_vec(&self.record)
            .map_err(|_| AppError::Other("failed to serialize recovery record".into()))?;
        if bytes.len() as u64 > MAX_RECORD {
            return Err(AppError::Usage("recovery record exceeds 32 MiB".into()));
        }
        // Write the new snapshot before renaming. A crash leaves either a
        // complete old record or a complete new record, never partial JSON.
        let temp = self.path.with_extension(format!("{}.tmp", new_id()?));
        let mut file = secure_file::create_private(&temp).map_err(journal_io)?;
        let written = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        let result = written.and_then(|()| fs::rename(&temp, &self.path));
        if let Err(error) = result {
            let _ = fs::remove_file(&temp);
            return Err(journal_io(error));
        }
        sync_parent(&self.path)
    }
}

fn latest_record(directory: &Path) -> Result<PathBuf, AppError> {
    let mut latest = None;
    for entry in fs::read_dir(directory).map_err(journal_io)? {
        let entry = entry.map_err(journal_io)?;
        let path = entry.path();
        if entry.file_type().map_err(journal_io)?.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == "json")
            && path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(valid_id)
        {
            let timestamp = entry
                .metadata()
                .and_then(|m| m.modified())
                .map_err(journal_io)?;
            let candidate = (timestamp, path);
            if latest.as_ref().is_none_or(|newest| &candidate > newest) {
                latest = Some(candidate);
            }
        }
    }
    latest.map(|(_, path)| path).ok_or_else(|| {
        AppError::NotFound("no failed operation for this account and repository".into())
    })
}

fn lock_scope(scope: &Scope) -> Result<(PathBuf, File), AppError> {
    let root = config::config_dir()
        .ok_or_else(|| AppError::Io("set IRONFORGE_CONFIG_DIR to store recovery records".into()))?;
    fs::create_dir_all(&root).map_err(journal_io)?;
    let directory = root.join("recovery");
    private_directory(&directory)?;
    let encoded = serde_json::to_vec(scope)
        .map_err(|_| AppError::Other("failed to serialize recovery scope".into()))?;
    let directory = directory.join(format!("{}-{}", scope.operation.name(), sha256(&encoded)));
    private_directory(&directory)?;
    let lock_path = directory.join("lock");
    let lock = match secure_file::create_private(&lock_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            check_regular_file(&lock_path)?;
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock_path)
                .map_err(journal_io)?
        }
        Err(error) => return Err(journal_io(error)),
    };
    secure_file::assert_private_open_file(&lock).map_err(journal_io)?;
    lock.try_lock().map_err(|error| {
        AppError::Io(format!(
            "cannot lock the recovery directory; another process may be using it ({error})"
        ))
    })?;
    Ok((directory, lock))
}

fn private_directory(path: &Path) -> Result<(), AppError> {
    let mut options = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        options.mode(0o700);
    }
    match options.create(path) {
        Ok(()) => sync_parent(path)?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(journal_io(error)),
    }
    let metadata = fs::symlink_metadata(path).map_err(journal_io)?;
    if !metadata.file_type().is_dir() {
        return Err(AppError::Io("invalid recovery directory".into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(AppError::Io("recovery directory must be owner-only".into()));
        }
    }
    Ok(())
}

fn check_regular_file(path: &Path) -> Result<(), AppError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(AppError::Io(
            "recovery record must be a regular file".into(),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(AppError::NotFound(
            "recovery record not found for this account and repository".into(),
        )),
        Err(error) => Err(journal_io(error)),
    }
}

fn load_private(path: &Path) -> Result<Record, AppError> {
    check_regular_file(path)?;
    let file = File::open(path).map_err(journal_io)?;
    secure_file::assert_private_open_file(&file).map_err(journal_io)?;
    let mut bytes = Vec::new();
    file.take(MAX_RECORD + 1)
        .read_to_end(&mut bytes)
        .map_err(journal_io)?;
    if bytes.len() as u64 > MAX_RECORD {
        return Err(AppError::Io("recovery record exceeds 32 MiB".into()));
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| AppError::Io("invalid or unsupported recovery record".into()))
}

fn sync_parent(path: &Path) -> Result<(), AppError> {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(journal_io)?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(super) fn new_id() -> Result<String, AppError> {
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random)
        .map_err(|error| AppError::Io(format!("cannot generate a recovery ID: {error}")))?;
    Ok(hex(&random))
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(result, "{byte:02x}");
    }
    result
}

fn journal_io(error: io::Error) -> AppError {
    AppError::Io(format!("could not access private recovery state: {error}"))
}
