//! Local opt-in HTTP cache for `ifg api --cache DURATION`.
//!
//! Only anonymous public GET 200 responses that carry no credentials,
//! Cookie/sensitive custom headers, `Set-Cookie`, Vary on untracked headers,
//! or cache-prohibiting response directives are stored. Entries live under
//! `<config dir>/api-cache`, are named by a SHA-256 hash of the selected
//! instance, encoded path, canonical query, representation headers and
//! config directory, and never contain raw request credentials or URLs.

use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ifg_client::{HeaderMap, HeaderName, HeaderValue};
use sha2::{Digest, Sha256};

use crate::error::AppError;

/// Largest response body stored in a cache entry.
pub const MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;
/// Bound on the total size of the cache directory.
pub const MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
/// Longest accepted TTL.
const MAX_TTL: Duration = Duration::from_secs(365 * 86_400);
const MAGIC: &[u8; 8] = b"IFGCACHE";
const HEADER_LEN: usize = 24;

/// A URL parameter can authenticate a request even without an Authorization
/// header. Bypass both reads and writes, including for encoded or nested keys.
pub fn has_credential_query(path: &str) -> bool {
    let Some((_, query)) = path.split_once('?') else {
        return false;
    };
    url::form_urlencoded::parse(query.as_bytes()).any(|(name, _)| {
        name.split(['[', ']', '.']).any(|part| {
            let key = part.to_ascii_lowercase().replace(['-', '_'], "");
            matches!(
                key.as_str(),
                "auth"
                    | "authorization"
                    | "password"
                    | "passwd"
                    | "pat"
                    | "cookie"
                    | "session"
                    | "sessionid"
                    | "sig"
                    | "key"
                    | "code"
            ) || ["token", "apikey", "secret", "signature", "credential"]
                .iter()
                .any(|suffix| key.ends_with(suffix))
        })
    })
}

/// Request headers that may be sent by a cacheable anonymous GET. Any other
/// custom header (Cookie, API keys, etc.) bypasses the cache entirely.
pub fn is_cache_key_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "accept"
            | "accept-language"
            | "accept-encoding"
            | "origin"
            | "access-control-request-method"
            | "access-control-request-headers"
    )
}

fn is_vary_key_header(name: &str) -> bool {
    matches!(
        name,
        "accept"
            | "accept-language"
            | "accept-encoding"
            | "origin"
            | "access-control-request-method"
            | "access-control-request-headers"
    )
}

/// Parse a cache TTL: bare integers are seconds; units `ms`, `s`, `m`, `h`,
/// `d` may be combined (`1h30m`). Zero and over-one-year values are rejected.
pub fn parse_ttl(raw: &str) -> Result<Duration, AppError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(AppError::Usage(
            "--cache needs a duration such as 60s, 30m or 1h".into(),
        ));
    }
    if raw.bytes().all(|b| b.is_ascii_digit()) {
        let seconds: u64 = raw
            .parse()
            .map_err(|_| AppError::Usage("--cache duration is too large".into()))?;
        let ttl = Duration::from_secs(seconds);
        return validate_ttl(ttl);
    }
    let bytes = raw.as_bytes();
    let mut index = 0usize;
    let mut total_ms = 0u128;
    let mut parts = 0usize;
    while index < bytes.len() {
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if start == index {
            return Err(AppError::Usage(
                "--cache needs a duration such as 60s, 30m or 1h".into(),
            ));
        }
        let number: u128 = raw[start..index]
            .parse()
            .map_err(|_| AppError::Usage("--cache duration is too large".into()))?;
        let unit_start = index;
        while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
            index += 1;
        }
        let unit = &raw[unit_start..index];
        let multiplier: u128 = match unit {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            _ => {
                return Err(AppError::Usage(
                    "invalid --cache duration: use units ms, s, m, h or d (e.g. 60s, 30m, 1h)"
                        .into(),
                ))
            }
        };
        total_ms = total_ms
            .checked_add(
                number
                    .checked_mul(multiplier)
                    .ok_or_else(|| AppError::Usage("--cache duration is too large".into()))?,
            )
            .ok_or_else(|| AppError::Usage("--cache duration is too large".into()))?;
        parts += 1;
    }
    if parts == 0 {
        return Err(AppError::Usage(
            "--cache needs a duration such as 60s, 30m or 1h".into(),
        ));
    }
    let ttl = Duration::from_millis(
        u64::try_from(total_ms)
            .map_err(|_| AppError::Usage("--cache duration is too large".into()))?,
    );
    validate_ttl(ttl)
}

fn validate_ttl(ttl: Duration) -> Result<Duration, AppError> {
    if ttl.is_zero() {
        return Err(AppError::Usage(
            "--cache duration must be greater than zero".into(),
        ));
    }
    if ttl > MAX_TTL {
        return Err(AppError::Usage(
            "--cache duration must not exceed 365d".into(),
        ));
    }
    Ok(ttl)
}

/// Effective cache lifetime for a response, or `None` when the response must
/// bypass the cache. Honors `Set-Cookie`, `Cache-Control` (`no-store`,
/// `private`, `no-cache`, `max-age`), `Pragma: no-cache` and `Vary`.
pub fn cacheable_response_ttl(
    status: u16,
    headers: &HeaderMap,
    requested: Duration,
) -> Option<Duration> {
    if status != 200 {
        return None;
    }
    if headers.contains_key("set-cookie") {
        return None;
    }
    let mut max_age: Option<Duration> = None;
    for value in headers.get_all("cache-control") {
        let Ok(text) = value.to_str() else {
            return None;
        };
        for directive in text.split(',') {
            let directive = directive.trim();
            if directive.is_empty() {
                continue;
            }
            let (name, value) = match directive.split_once('=') {
                Some((name, value)) => (
                    name.trim().to_ascii_lowercase(),
                    Some(value.trim().trim_matches('"')),
                ),
                None => (directive.to_ascii_lowercase(), None),
            };
            match name.as_str() {
                "no-store" | "private" | "no-cache" => return None,
                "max-age" | "s-maxage" => {
                    let seconds: u64 = value?.parse().ok()?;
                    if seconds == 0 {
                        return None;
                    }
                    let cap = Duration::from_secs(seconds);
                    max_age = Some(max_age.map_or(cap, |previous| previous.min(cap)));
                }
                _ => {}
            }
        }
    }
    for value in headers.get_all("pragma") {
        if let Ok(text) = value.to_str() {
            if text
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("no-cache"))
            {
                return None;
            }
        }
    }
    for value in headers.get_all("vary") {
        let Ok(text) = value.to_str() else {
            return None;
        };
        for token in text.split(',') {
            let token = token.trim().to_ascii_lowercase();
            if token.is_empty() {
                continue;
            }
            if token == "*" || !is_vary_key_header(&token) {
                return None;
            }
        }
    }
    let age = match headers.get("age") {
        Some(age) => Duration::from_secs(age.to_str().ok()?.trim().parse().ok()?),
        None => Duration::ZERO,
    };
    let ttl = max_age
        .unwrap_or(requested)
        .saturating_sub(age)
        .min(requested);
    (!ttl.is_zero()).then_some(ttl)
}

pub struct CacheStore {
    dir: PathBuf,
    config_dir: String,
    max_entry: usize,
    max_total: u64,
}

impl CacheStore {
    pub fn open(config_dir: &Path) -> Result<Self, AppError> {
        Self::with_limits(config_dir, MAX_ENTRY_BYTES, MAX_TOTAL_BYTES)
    }

    pub(crate) fn with_limits(
        config_dir: &Path,
        max_entry: usize,
        max_total: u64,
    ) -> Result<Self, AppError> {
        let dir = config_dir.join("api-cache");
        fs::create_dir_all(&dir)
            .map_err(|e| AppError::Io(format!("cannot create cache directory: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
        Ok(Self {
            dir,
            config_dir: config_dir.to_string_lossy().into_owned(),
            max_entry,
            max_total,
        })
    }

    pub fn key(
        &self,
        base: &url::Url,
        path: &str,
        headers: &[(HeaderName, HeaderValue)],
    ) -> String {
        let (path_only, query) = match path.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (path, None),
        };
        let canonical_query = canonical_query(query);
        let mut base_path = base.path().trim_end_matches('/').to_string();
        if base.path() == "/" {
            base_path.clear();
        }
        let mut hasher = Sha256::new();
        hasher.update(b"ifg-api-cache-v1\n");
        hasher.update(self.config_dir.as_bytes());
        hasher.update(b"\n");
        hasher.update(base.origin().ascii_serialization().as_bytes());
        hasher.update(base_path.as_bytes());
        hasher.update(b"\n");
        hasher.update(path_only.as_bytes());
        hasher.update(b"\n");
        hasher.update(canonical_query.as_bytes());
        hasher.update(b"\n");
        let mut header_entries: Vec<(Vec<u8>, Vec<u8>)> = headers
            .iter()
            .map(|(name, value)| (name.as_str().as_bytes().to_vec(), value.as_bytes().to_vec()))
            .collect();
        header_entries.sort();
        for (name, value) in header_entries {
            hasher.update(name);
            hasher.update(b":");
            hasher.update(value);
            hasher.update(b"\n");
        }
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for byte in digest {
            hex.push_str(&format!("{byte:02x}"));
        }
        hex
    }

    fn path_for(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.cache"))
    }

    pub fn lookup(&self, key: &str) -> Option<Vec<u8>> {
        self.lookup_at(key, now_ms())
    }

    fn lookup_at(&self, key: &str, now: u64) -> Option<Vec<u8>> {
        let path = self.path_for(key);
        let bytes = fs::read(&path).ok()?;
        if let Some(body) = decode_entry(&bytes, now) {
            Some(body)
        } else {
            let _ = fs::remove_file(&path);
            None
        }
    }

    pub fn store(&self, key: &str, body: &[u8], ttl: Duration) {
        if body.len() > self.max_entry || ttl.is_zero() {
            return;
        }
        let Some(expires_at) = now_ms().checked_add(ttl.as_millis().min(u64::MAX as u128) as u64)
        else {
            return;
        };
        if fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let path = self.path_for(key);
        let mut temp = match tempfile::Builder::new()
            .prefix(".api-cache-")
            .suffix(".tmp")
            .tempfile_in(&self.dir)
        {
            Ok(file) => file,
            Err(_) => return,
        };
        let mut header = Vec::with_capacity(HEADER_LEN);
        header.extend_from_slice(MAGIC);
        header.extend_from_slice(&expires_at.to_be_bytes());
        header.extend_from_slice(&(body.len() as u64).to_be_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = temp
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o600));
        }
        if temp.write_all(&header).is_err()
            || temp.write_all(body).is_err()
            || temp.as_file().sync_all().is_err()
        {
            return;
        }
        if temp.persist(&path).is_err() {
            return;
        }
        let keep = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
        self.cleanup(keep);
    }

    fn cleanup(&self, keep: &str) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut alive: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
        let mut total = 0u64;
        let now = now_ms();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            if !name.ends_with(".cache") {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let Ok(mut file) = fs::File::open(&path) else {
                continue;
            };
            let mut header = [0u8; HEADER_LEN];
            let valid = file.read_exact(&mut header).is_ok()
                && &header[..8] == MAGIC
                && u64::from_be_bytes(header[8..16].try_into().unwrap()) > now;
            if !valid {
                let _ = fs::remove_file(&path);
                continue;
            }
            let size = metadata.len();
            total = total.saturating_add(size);
            alive.push((path, metadata.modified().unwrap_or(UNIX_EPOCH), size));
        }
        if total <= self.max_total {
            return;
        }
        alive.sort_by_key(|entry| entry.1);
        for (path, _, size) in alive {
            if total <= self.max_total {
                break;
            }
            if path.file_name().and_then(OsStr::to_str) == Some(keep) {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(size);
            }
        }
    }
}

fn decode_entry(bytes: &[u8], now: u64) -> Option<Vec<u8>> {
    if bytes.len() < HEADER_LEN || &bytes[..8] != MAGIC {
        return None;
    }
    let expires_at = u64::from_be_bytes(bytes[8..16].try_into().ok()?);
    if expires_at <= now {
        return None;
    }
    let body_len = u64::from_be_bytes(bytes[16..24].try_into().ok()?);
    if body_len != (bytes.len() - HEADER_LEN) as u64 {
        return None;
    }
    Some(bytes[HEADER_LEN..].to_vec())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

fn canonical_query(query: Option<&str>) -> String {
    let Some(query) = query else {
        return String::new();
    };
    let mut pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    // Stable sort: parameter order between distinct keys does not matter, but
    // repeated values for one key keep their original order.
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in pairs {
        serializer.append_pair(&key, &value);
    }
    serializer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_parsing_supports_units_and_composites() {
        assert_eq!(parse_ttl("60").unwrap(), Duration::from_secs(60));
        assert_eq!(parse_ttl("90s").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_ttl("60m").unwrap(), Duration::from_secs(3600));
        assert_eq!(parse_ttl("1h").unwrap(), Duration::from_secs(3600));
        assert_eq!(parse_ttl("1h30m").unwrap(), Duration::from_secs(5400));
        assert_eq!(parse_ttl("250ms").unwrap(), Duration::from_millis(250));
        assert_eq!(parse_ttl("7d").unwrap(), Duration::from_secs(7 * 86400));
        for bad in [
            "",
            "0",
            "0s",
            "soon",
            "1x",
            "-5s",
            "1.5h",
            "999999999999999999999s",
            "400d",
        ] {
            assert!(parse_ttl(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn canonical_query_normalizes_order_and_encoding_but_keeps_duplicate_order() {
        assert_eq!(canonical_query(Some("b=2&a=1")), "a=1&b=2");
        assert_eq!(canonical_query(Some("a=1&b=2")), "a=1&b=2");
        assert_eq!(canonical_query(Some("q=a%20b&x=1")), "q=a+b&x=1");
        assert_eq!(canonical_query(Some("q=a+b&x=1")), "q=a+b&x=1");
        assert_eq!(canonical_query(Some("a=2&a=1&b=x")), "a=2&a=1&b=x");
        assert_eq!(canonical_query(None), "");
        assert_eq!(canonical_query(Some("")), "");
    }

    #[test]
    fn key_isolates_base_path_headers_and_config_dir() {
        let home_a = tempfile::tempdir().unwrap();
        let home_b = tempfile::tempdir().unwrap();
        let store_a = CacheStore::open(home_a.path()).unwrap();
        let store_b = CacheStore::open(home_b.path()).unwrap();
        let base = url::Url::parse("https://forge.example.com/forge").unwrap();
        let base2 = url::Url::parse("https://forge.example.com/other").unwrap();
        let headers = vec![(
            HeaderName::from_static("accept"),
            HeaderValue::from_static("application/json"),
        )];
        let key = store_a.key(&base, "repos?b=2&a=1", &headers);
        assert_eq!(key.len(), 64);
        assert_eq!(key, store_a.key(&base, "repos?a=1&b=2", &headers));
        assert_ne!(key, store_a.key(&base2, "repos?a=1&b=2", &headers));
        assert_ne!(key, store_b.key(&base, "repos?a=1&b=2", &headers));
        let headers_other = vec![(
            HeaderName::from_static("accept"),
            HeaderValue::from_static("text/plain"),
        )];
        assert_ne!(key, store_a.key(&base, "repos?a=1&b=2", &headers_other));
        assert_ne!(key, store_a.key(&base, "other?a=1&b=2", &headers));
    }

    #[test]
    fn response_policy_honors_cache_prohibitions_and_vary() {
        let mut headers = HeaderMap::new();
        let requested = Duration::from_secs(3600);
        assert_eq!(
            cacheable_response_ttl(200, &headers, requested),
            Some(requested)
        );
        assert_eq!(cacheable_response_ttl(204, &headers, requested), None);
        headers.insert(
            "cache-control",
            HeaderValue::from_static("private, max-age=60"),
        );
        assert_eq!(cacheable_response_ttl(200, &headers, requested), None);
        headers.insert("cache-control", HeaderValue::from_static("max-age=30"));
        assert_eq!(
            cacheable_response_ttl(200, &headers, requested),
            Some(Duration::from_secs(30))
        );
        headers.insert("cache-control", HeaderValue::from_static("max-age=0"));
        assert_eq!(cacheable_response_ttl(200, &headers, requested), None);
        headers.remove("cache-control");
        headers.insert("vary", HeaderValue::from_static("*"));
        assert_eq!(cacheable_response_ttl(200, &headers, requested), None);
        headers.insert(
            "vary",
            HeaderValue::from_static(
                "Accept, Accept-Language, Origin, Access-Control-Request-Method, Access-Control-Request-Headers",
            ),
        );
        assert_eq!(
            cacheable_response_ttl(200, &headers, requested),
            Some(requested)
        );
        headers.insert("set-cookie", HeaderValue::from_static("sid=1"));
        assert_eq!(cacheable_response_ttl(200, &headers, requested), None);
    }

    #[test]
    fn respect_remaining_response_lifetime() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "cache-control",
            HeaderValue::from_static("max-age=30, s-maxage=120"),
        );
        headers.insert("age", HeaderValue::from_static("20"));
        let ttl = Duration::from_secs(90);
        assert_eq!(
            cacheable_response_ttl(200, &headers, ttl),
            Some(Duration::from_secs(10))
        );
        headers.insert("age", HeaderValue::from_static("30"));
        assert_eq!(cacheable_response_ttl(200, &headers, ttl), None);
    }

    #[test]
    fn entries_expire_are_corrupt_safe_and_respect_limits() {
        let home = tempfile::tempdir().unwrap();
        let store = CacheStore::with_limits(home.path(), 16, 40).unwrap();
        // Test the exact boundary without racing the file sync or the scheduler.
        store.store("aa", b"12345678", Duration::from_secs(60));
        let bytes = fs::read(store.path_for("aa")).unwrap();
        let expiry = u64::from_be_bytes(bytes[8..16].try_into().unwrap());
        assert_eq!(
            store.lookup_at("aa", expiry - 1).as_deref(),
            Some(b"12345678".as_slice())
        );
        assert_eq!(store.lookup_at("aa", expiry), None);
        assert!(!store.path_for("aa").exists());

        // Oversized single entries are skipped.
        let store = CacheStore::with_limits(home.path(), 8, 40).unwrap();
        store.store("bb", b"123456789", Duration::from_secs(60));
        assert_eq!(store.lookup("bb"), None);
        // Total limit evicts older entries but keeps the newest.
        store.store("cc", b"12345678", Duration::from_secs(60));
        store.store("dd", b"12345678", Duration::from_secs(60));
        store.store("ee", b"12345678", Duration::from_secs(60));
        assert!(store.lookup("cc").is_none());
        assert_eq!(store.lookup("ee").as_deref(), Some(b"12345678".as_slice()));
        let total: u64 = fs::read_dir(&store.dir)
            .unwrap()
            .flatten()
            .map(|e| e.metadata().unwrap().len())
            .sum();
        assert!(total <= 40, "total {total}");
        // Corrupt files are a miss and removed.
        fs::write(store.path_for("bad"), b"garbage").unwrap();
        assert_eq!(store.lookup("bad"), None);
        assert!(!store.path_for("bad").exists());
    }
}
