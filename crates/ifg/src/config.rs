//! `hosts.toml` (design doc §5.1). Its directory is, in order: `IRONFORGE_CONFIG_DIR`
//! (used as given), `$XDG_CONFIG_HOME/ironforge`, then the platform-native
//! config directory (`$HOME/.config/ironforge` on POSIX, `%APPDATA%\ironforge`
//! on Windows). On POSIX it is written with 0600 permissions; a file with wider
//! permissions is loaded but its tokens are refused (`*.ai/guardrails.md`
//! credential policy).
//!
//! `IRONFORGE_CONFIG_DIR` also turns the OS keychain off: keychain entries are
//! keyed by host only, so two config directories would share one token.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Environment variable naming the config directory (see the module docs).
pub const CONFIG_DIR_ENV: &str = "IRONFORGE_CONFIG_DIR";

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_host: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub aliases: BTreeMap<String, String>,
    /// Inactive identities, kept in their on-disk form (keyring secrets never hydrated).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accounts: BTreeMap<String, BTreeMap<String, HostEntry>>,
    /// Token storage backend: `"file"` (default) or `"keyring"` (D6 — the
    /// PAT lives in the system keychain and never in this file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_store: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hosts: BTreeMap<String, HostEntry>,
    /// Host keys whose token was read from the keychain in this process.
    /// They must never be written back: the file would then hold a plaintext
    /// copy of a secret the user asked to keep in the keychain.
    #[serde(skip)]
    keyring_tokens: BTreeSet<String>,
}

impl Config {
    pub fn park(&mut self, key: &str) {
        if let Some(mut entry) = self.hosts.remove(key) {
            if self.keyring_tokens.remove(key) {
                entry.token = None;
            }
            if let Some(user) = entry.user.clone() {
                self.accounts
                    .entry(key.into())
                    .or_default()
                    .insert(user, entry);
            }
        }
    }

    /// Whether tokens belong in the system keychain instead of the file. An
    /// explicit `IRONFORGE_CONFIG_DIR` always answers no (see [`keyring_allowed`]).
    pub fn uses_keyring(&self) -> bool {
        self.token_store.as_deref() == Some("keyring") && keyring_allowed()
    }

    /// Keep `token` in the file for this host. Used when the keychain is
    /// selected but unavailable, so the fallback is not cleared by
    /// [`for_disk`] on save.
    pub fn set_file_token(&mut self, key: &str, token: String) {
        if let Some(entry) = self.hosts.get_mut(key) {
            entry.token = Some(token);
        }
        self.keyring_tokens.remove(key);
    }

    /// Drop this host's token from the in-memory config as well as from the
    /// set that must never be written back.
    pub fn clear_token(&mut self, key: &str) {
        if let Some(entry) = self.hosts.get_mut(key) {
            entry.token = None;
        }
        self.keyring_tokens.remove(key);
    }
}

/// Last credential metadata the server reported for a host entry.
///
/// Stored without secrets so `auth refresh` can still check the identity and
/// restrictions of an expired credential, and so offline diagnostics can show
/// the last known state with a `recorded` basis. Only `token_sha256` (a
/// truncated hash of the token) is kept, to recognise when the stored token no
/// longer matches the metadata that described it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRecord {
    /// `personal_access_token` or `session`
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_id: Option<i64>,
    /// Stable account identity within the configured instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_restricted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repos: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_restricted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refs: Option<Vec<String>>,
    /// RFC 3339 expiry; `None` with `expiry_known = true` means no expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub expiry_known: bool,
    /// RFC 3339 time the server reported this metadata.
    pub observed_at: String,
    /// First 16 hex digits of SHA-256 of the token described above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_sha256: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct HostEntry {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Repository used to verify a credential without account scope.
    /// Used by authentication diagnostics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validated_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_protocol: Option<String>,
    /// Legacy credentials use the host name. New entries use one slot per identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyring_slot: Option<String>,
    /// Server-reported metadata of the stored token, when the server exposes
    /// it. Absent on old configs and old servers ("unknown").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<CredentialRecord>,
}

impl std::fmt::Debug for HostEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostEntry")
            .field("url", &self.url)
            .field("user", &self.user)
            .field("validated_repo", &self.validated_repo)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("git_protocol", &self.git_protocol)
            .finish()
    }
}

impl HostEntry {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            user: None,
            validated_repo: None,
            token: None,
            git_protocol: None,
            keyring_slot: None,
            credential: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{0}")]
    Invalid(String),
    #[error("config I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("config parse error in {path}: {message}")]
    Parse { path: PathBuf, message: String },
}

/// The config directory, by precedence: `IRONFORGE_CONFIG_DIR` (used as given,
/// not joined with `ironforge`), then `$XDG_CONFIG_HOME/ironforge`, then the
/// platform-native location. Deliberately not `dirs::config_dir()`, which would
/// return `~/Library/Application Support` on macOS (design doc §5.2).
pub fn config_dir() -> Option<PathBuf> {
    resolve_config_dir(|name| std::env::var_os(name))
}

/// The explicit `IRONFORGE_CONFIG_DIR` override, when set and non-empty.
pub fn config_dir_override() -> Option<PathBuf> {
    std::env::var_os(CONFIG_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Whether the OS keychain may be read or written by this process. An explicit
/// config directory turns it off so that two directories never share a token.
pub fn keyring_allowed() -> bool {
    config_dir_override().is_none()
}

/// [`config_dir`] over an injectable environment lookup. Empty values count as
/// unset at every step.
fn resolve_config_dir(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |name: &str| env(name).filter(|value| !value.is_empty());
    if let Some(dir) = set(CONFIG_DIR_ENV) {
        return Some(PathBuf::from(dir));
    }
    let base = set("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| native_config_base(&set))?;
    Some(base.join("ironforge"))
}

/// `%APPDATA%` is the Windows convention and is set for every interactive
/// user; `HOME` usually is not, so without this fallback `auth login` could
/// not persist anything from PowerShell or cmd.
#[cfg(windows)]
fn native_config_base(get: &impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    get("APPDATA").map(PathBuf::from)
}

#[cfg(not(windows))]
fn native_config_base(get: &impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    get("HOME").map(|home| PathBuf::from(home).join(".config"))
}

pub fn config_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("hosts.toml"))
}

/// The config for resolving a host. With env-only credentials (`IRONFORGE_URL`
/// and `IRONFORGE_PAT` both set) the stored file and the keychain are not read
/// at all, so the command creates nothing and prompts for nothing.
pub fn load() -> Result<Config, ConfigError> {
    if crate::context::env_credentials_active() {
        return Ok(Config::default());
    }
    load_stored()
}

/// Inspect aliases without hydrating credentials from the keychain.
pub(crate) fn load_aliases() -> Result<BTreeMap<String, String>, ConfigError> {
    if crate::context::env_credentials_active() {
        return Ok(BTreeMap::new());
    }
    Ok(config_path()
        .map(|path| read_config(&path))
        .transpose()?
        .map_or_else(BTreeMap::new, |config| config.aliases))
}

/// The stored config, even when env-only credentials are active. Only for the
/// commands that manage the stored file itself (`auth login`, `auth logout`).
/// A missing file yields an empty config. When the file is more permissive than
/// 0600, a warning is printed and tokens are dropped.
pub fn load_stored() -> Result<Config, ConfigError> {
    match config_path() {
        Some(path) => load_from(&path),
        None => Ok(Config::default()),
    }
}

fn load_from(path: &Path) -> Result<Config, ConfigError> {
    load_with_keyring(path, crate::keyring::load)
}

fn load_with_keyring(
    path: &Path,
    mut keyring_token: impl FnMut(&str) -> Option<String>,
) -> Result<Config, ConfigError> {
    let insecure = has_group_or_other_permissions(path);
    let mut config = read_config(path)?;
    if insecure {
        eprintln!(
            "ifg: warning: {} is readable by others; tokens were not loaded. \
             Run `chmod 600 {}`.",
            path.display(),
            path.display()
        );
        for entry in config
            .hosts
            .values_mut()
            .chain(config.accounts.values_mut().flat_map(|m| m.values_mut()))
        {
            entry.token = None;
        }
    }
    // Keychain-backed tokens: the file only carries a marker-free entry. The
    // keys are remembered so a later save never writes them back to disk.
    if config.uses_keyring() {
        let keys: Vec<String> = config.hosts.keys().cloned().collect();
        for key in keys {
            // An explicit file token is the durable fallback after a failed
            // keychain write. A recovered keychain may still contain the old
            // token, which must not override or erase that fallback.
            if config.hosts[&key].token.is_some() {
                continue;
            }
            if let Some(token) =
                keyring_token(config.hosts[&key].keyring_slot.as_deref().unwrap_or(&key))
            {
                if let Some(entry) = config.hosts.get_mut(&key) {
                    entry.token = Some(token);
                }
                config.keyring_tokens.insert(key);
            }
        }
    }
    Ok(config)
}

fn read_config(path: &Path) -> Result<Config, ConfigError> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let text = fs::read_to_string(path)?;
    toml::from_str(&text).map_err(|error| {
        // Parser diagnostics can contain the original line or value, including
        // a PAT. Use only the position supplied by the parser.
        let message = if let Some(span) = error.span() {
            let prefix = &text.as_bytes()[..span.start.min(text.len())];
            let line = prefix.iter().filter(|&&byte| byte == b'\n').count() + 1;
            format!("invalid TOML configuration on line {line}")
        } else {
            "invalid TOML configuration".into()
        };
        ConfigError::Parse {
            path: path.to_path_buf(),
            message,
        }
    })
}

/// Read-modify-write under an exclusive lock. Two `ifg auth` runs that touch
/// different hosts must not drop each other's entries: the load and the write
/// happen inside one lock, and the write is atomic.
///
/// The lock is a separate `.hosts.toml.lock` file because the rename in
/// [`write_atomic`] replaces the inode the config lock would be held on.
pub fn update<T>(
    change: impl FnOnce(&mut Config) -> Result<T, ConfigError>,
) -> Result<T, ConfigError> {
    let (dir, path) = config_locations()?;
    fs::create_dir_all(&dir)?;
    update_at(&dir, &path, change)
}

fn update_at<T>(
    dir: &Path,
    path: &Path,
    change: impl FnOnce(&mut Config) -> Result<T, ConfigError>,
) -> Result<T, ConfigError> {
    let _lock = lock(dir)?;
    let mut config = load_from(path)?;
    let value = change(&mut config)?;
    write_atomic(dir, path, &config)?;
    Ok(value)
}

fn config_locations() -> Result<(PathBuf, PathBuf), ConfigError> {
    let path = config_path().ok_or_else(|| {
        ConfigError::Io(std::io::Error::other(if cfg!(windows) {
            "neither XDG_CONFIG_HOME nor APPDATA is set"
        } else {
            "neither XDG_CONFIG_HOME nor HOME is set"
        }))
    })?;
    let dir = path
        .parent()
        .ok_or_else(|| ConfigError::Io(std::io::Error::other("invalid config path")))?
        .to_path_buf();
    Ok((dir, path))
}

fn lock(dir: &Path) -> Result<fs::File, ConfigError> {
    let path = dir.join(".hosts.toml.lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    // Blocking: a second `ifg auth` waits for the first to finish rather than
    // clobbering it. The lock is released when `file` is dropped.
    file.lock()?;
    Ok(file)
}

fn write_atomic(dir: &Path, path: &Path, config: &Config) -> Result<(), ConfigError> {
    let disk = for_disk(config);
    let text = toml::to_string_pretty(&disk).map_err(|e| ConfigError::Parse {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    let mut temp = tempfile::Builder::new()
        .prefix(".hosts-")
        .suffix(".toml")
        .tempfile_in(dir)?;
    // `tempfile` creates 0600 already; set it explicitly so the guarantee does
    // not depend on that detail.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|error| ConfigError::Io(error.error))?;
    Ok(())
}

/// The copy that may be written to disk: tokens loaded from the keychain are
/// cleared, because the file must never hold a secret the user put in the
/// keychain (a `logout` of one host used to persist every other host's PAT).
fn for_disk(config: &Config) -> Config {
    let mut disk = config.clone();
    for key in &disk.keyring_tokens {
        if let Some(entry) = disk.hosts.get_mut(key) {
            entry.token = None;
        }
    }
    disk.keyring_tokens.clear();
    disk
}

/// Config key for a URL: `host` or `host:port` (non-default ports only).
pub fn host_key_for_url(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    let host = parsed.host_str()?.to_string();
    let default_port = match parsed.scheme() {
        "http" => 80,
        "https" => 443,
        _ => return Some(host),
    };
    match parsed.port() {
        Some(port) if port != default_port => Some(format!("{host}:{port}")),
        _ => Some(host),
    }
}

/// Stored credentials belong to one HTTP origin and deployment base path.
/// A host/port key alone cannot authorize a downgrade from HTTPS to HTTP.
pub fn same_base_url(left: &str, right: &str) -> bool {
    let (Ok(left), Ok(right)) = (url::Url::parse(left), url::Url::parse(right)) else {
        return false;
    };
    matches!(left.scheme(), "http" | "https")
        && left.origin() == right.origin()
        && left.path().trim_end_matches('/') == right.path().trim_end_matches('/')
}

#[cfg(unix)]
fn has_group_or_other_permissions(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o077 != 0)
        .unwrap_or(false)
}

// Windows ACLs are not POSIX mode bits. Access is governed by the ACL inherited
// from the user profile directory, which is private to the user by default, so
// the group/other warning does not apply and no tightening is needed. Returning
// false (rather than true) keeps the warning silent instead of pretending the
// file was checked.
#[cfg(not(unix))]
fn has_group_or_other_permissions(_path: &std::path::Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_contains_the_token() {
        let mut entry = HostEntry::new("https://forge.example.com");
        entry.token = Some("ifp_supersecret".into());
        let shown = format!("{entry:?}");
        assert!(!shown.contains("supersecret"), "{shown}");
        assert!(shown.contains("redacted"), "{shown}");
        let config = Config {
            hosts: BTreeMap::from([("forge".into(), entry)]),
            ..Config::default()
        };
        let shown = format!("{config:?}");
        assert!(!shown.contains("supersecret"), "{shown}");
    }

    /// Exercise recovery against an actual native keychain entry. The write
    /// failure itself is represented by the same durable fallback state as
    /// auth login; no user's keychain settings or credentials are changed.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn native_file_fallback_recovery() {
        #[cfg(target_os = "macos")]
        if std::env::var_os("IFG_KEYRING_TEST").is_none() {
            return;
        }
        struct EntryCleanup(String);
        impl Drop for EntryCleanup {
            fn drop(&mut self) {
                let _ = crate::keyring::delete(&self.0);
            }
        }
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let host = format!("ifg-native-fallback-{}-{nonce}", std::process::id());
        let _cleanup = EntryCleanup(host.clone());
        crate::keyring::store(&host, "old-native-test-credential").unwrap();
        assert_eq!(
            crate::keyring::load(&host).as_deref(),
            Some("old-native-test-credential")
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts.toml");
        let mut config = Config {
            token_store: Some("keyring".into()),
            ..Default::default()
        };
        config
            .hosts
            .insert(host.clone(), HostEntry::new("https://native-test.invalid"));
        config.set_file_token(&host, "new-native-test-credential".into());
        write_atomic(dir.path(), &path, &config).unwrap();
        let loaded = load_from(&path).unwrap();
        assert_eq!(
            loaded.hosts[&host].token.as_deref(),
            Some("new-native-test-credential")
        );
        write_atomic(dir.path(), &path, &loaded).unwrap();
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("new-native-test-credential"));
        crate::keyring::store(&host, "new-native-test-credential").unwrap();
        let mut config = loaded;
        config.clear_token(&host);
        write_atomic(dir.path(), &path, &config).unwrap();
        let loaded = load_from(&path).unwrap();
        assert_eq!(
            loaded.hosts[&host].token.as_deref(),
            Some("new-native-test-credential")
        );
        write_atomic(dir.path(), &path, &loaded).unwrap();
        assert!(!std::fs::read_to_string(&path)
            .unwrap()
            .contains("new-native-test-credential"));
        crate::keyring::delete(&host).expect("remove the temporary native credential");
        // The native credential service may briefly return the old value.
        // Keep the cleanup guard for assertion failures and verify deletion.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while crate::keyring::load(&host).is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "native credential still present after deletion"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn file_fallback_survives_keychain_recovery_and_config_updates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts.toml");
        let mut config = Config {
            token_store: Some("keyring".into()),
            ..Default::default()
        };
        config
            .hosts
            .insert("forge".into(), HostEntry::new("https://forge.example.com"));
        config.set_file_token("forge", "new-token".into());
        write_atomic(dir.path(), &path, &config).unwrap();

        let loaded =
            load_with_keyring(&path, |_| panic!("old keychain token must not be loaded")).unwrap();
        assert_eq!(loaded.hosts["forge"].token.as_deref(), Some("new-token"));
        write_atomic(dir.path(), &path, &loaded).unwrap();
        let loaded = load_with_keyring(&path, |_| Some("old-token".into())).unwrap();
        assert_eq!(loaded.hosts["forge"].token.as_deref(), Some("new-token"));

        let mut keychain_only = loaded;
        keychain_only.clear_token("forge");
        write_atomic(dir.path(), &path, &keychain_only).unwrap();
        let loaded = load_with_keyring(&path, |_| Some("keychain-token".into())).unwrap();
        assert_eq!(
            loaded.hosts["forge"].token.as_deref(),
            Some("keychain-token")
        );
        assert!(for_disk(&loaded).hosts["forge"].token.is_none());
    }

    #[test]
    fn credential_scope_includes_protocol_port_and_base_path() {
        assert!(same_base_url(
            "https://forge.example.com/forge/",
            "https://forge.example.com:443/forge"
        ));
        assert!(!same_base_url(
            "https://forge.example.com",
            "http://forge.example.com"
        ));
        assert!(!same_base_url(
            "https://forge.example.com:8443",
            "https://forge.example.com:9443"
        ));
        assert!(!same_base_url(
            "https://forge.example.com/one",
            "https://forge.example.com/two"
        ));
    }

    #[test]
    fn host_key_uses_port_only_when_non_default() {
        assert_eq!(
            host_key_for_url("https://forge.example.com"),
            Some("forge.example.com".into())
        );
        assert_eq!(
            host_key_for_url("https://forge.example.com:8443/git/a/b"),
            Some("forge.example.com:8443".into())
        );
        assert_eq!(
            host_key_for_url("http://127.0.0.1:8080"),
            Some("127.0.0.1:8080".into())
        );
        assert_eq!(host_key_for_url("not a url"), None);
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_creates_a_private_file_and_no_litter() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts.toml");
        let mut config = Config::default();
        config
            .hosts
            .insert("h".into(), HostEntry::new("https://h.example.com"));

        write_atomic(dir.path(), &path, &config).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "token files must not be group/other readable");
        assert!(!has_group_or_other_permissions(&path));
        assert!(load_from(&path).unwrap().hosts.contains_key("h"));

        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != "hosts.toml")
            .collect();
        assert!(leftovers.is_empty(), "leftover files: {leftovers:?}");
    }

    /// A token read from the keychain must never be written back: `logout` of
    /// one host used to persist every other host's PAT in plaintext.
    #[test]
    fn keyring_tokens_never_reach_the_file() {
        let mut config = Config {
            token_store: Some("keyring".into()),
            ..Default::default()
        };
        let mut entry = HostEntry::new("https://a.example.com");
        entry.token = Some("ifp_from_keyring".into());
        config.hosts.insert("a".into(), entry);
        config.keyring_tokens.insert("a".into());

        let disk = for_disk(&config);
        assert!(disk.hosts["a"].token.is_none());
        // The in-memory copy keeps the token for the rest of this run.
        assert_eq!(config.hosts["a"].token.as_deref(), Some("ifp_from_keyring"));
    }

    /// Two writers that touch different hosts must both survive: the read and
    /// the write happen under one lock, so the second one cannot overwrite the
    /// first with a stale snapshot.
    #[test]
    fn concurrent_updates_keep_every_host() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts.toml");
        let spawn = |prefix: &'static str, start: usize| {
            let dir = dir.path().to_path_buf();
            let path = path.clone();
            std::thread::spawn(move || {
                for index in start..start + 10 {
                    update_at(&dir, &path, |config| {
                        config.hosts.insert(
                            format!("{prefix}{index}"),
                            HostEntry::new("https://example.com"),
                        );
                        Ok(())
                    })
                    .unwrap();
                }
            })
        };
        let first = spawn("a", 0);
        let second = spawn("b", 10);
        first.join().unwrap();
        second.join().unwrap();

        let config = load_from(&path).unwrap();
        assert_eq!(
            config.hosts.len(),
            20,
            "lost updates: {:?}",
            config.hosts.keys().collect::<Vec<_>>()
        );
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: BTreeMap<String, OsString> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), OsString::from(value)))
            .collect();
        move |name| map.get(name).cloned()
    }

    /// `IRONFORGE_CONFIG_DIR` wins over XDG and HOME and is used as given.
    #[test]
    fn config_dir_override_takes_precedence_and_is_not_joined() {
        let dir = resolve_config_dir(env_of(&[
            (CONFIG_DIR_ENV, "/agents/a"),
            ("XDG_CONFIG_HOME", "/xdg"),
            ("HOME", "/home/u"),
        ]));
        assert_eq!(dir, Some(PathBuf::from("/agents/a")));
    }

    #[test]
    fn xdg_config_home_wins_over_home() {
        let dir = resolve_config_dir(env_of(&[("XDG_CONFIG_HOME", "/xdg"), ("HOME", "/home/u")]));
        assert_eq!(dir, Some(PathBuf::from("/xdg/ironforge")));
    }

    /// An empty value is the same as an unset one at every step.
    #[test]
    fn empty_values_are_ignored() {
        let dir = resolve_config_dir(env_of(&[
            (CONFIG_DIR_ENV, ""),
            ("XDG_CONFIG_HOME", ""),
            ("HOME", "/home/u"),
        ]));
        #[cfg(not(windows))]
        assert_eq!(dir, Some(PathBuf::from("/home/u/.config/ironforge")));
        #[cfg(windows)]
        assert_eq!(dir, None);
    }

    #[cfg(not(windows))]
    #[test]
    fn home_is_the_last_resort_and_nothing_gives_none() {
        assert_eq!(
            resolve_config_dir(env_of(&[("HOME", "/home/u")])),
            Some(PathBuf::from("/home/u/.config/ironforge"))
        );
        assert_eq!(resolve_config_dir(env_of(&[])), None);
    }

    #[test]
    fn roundtrip_serialization() {
        let config = Config {
            default_host: Some("forge.example.com".into()),
            token_store: None,
            hosts: [(
                "forge.example.com".to_string(),
                HostEntry {
                    url: "https://forge.example.com".into(),
                    user: Some("alice".into()),
                    validated_repo: None,
                    token: Some("ifp_x".into()),
                    git_protocol: Some("https".into()),
                    keyring_slot: None,
                    credential: None,
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let text = toml::to_string_pretty(&config).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.default_host.as_deref(), Some("forge.example.com"));
        assert_eq!(
            back.hosts["forge.example.com"].token.as_deref(),
            Some("ifp_x")
        );
    }
}
