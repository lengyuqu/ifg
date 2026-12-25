//! Credential metadata helpers shared by `auth login`, `auth status` and
//! `auth refresh`.
//!
//! The server route `GET /users/me/credential` describes only the credential
//! that made the request. Older servers answer 404 (or, for a repository-only
//! token, 403 because the path fell under the old `user` scope rule). Anything
//! the server cannot prove stays `unknown`; nothing here ever guesses the
//! current token from its name, id or username.

use std::time::{Duration, SystemTime};

use ifg_client::{Client, CredentialInfo, Error};

use crate::config::CredentialRecord;
use crate::time;

/// A token expiring within this window gets an "expiring soon" hint.
pub const EXPIRING_SOON: Duration = Duration::from_secs(14 * 86_400);

/// Outcome of one metadata request.
pub enum MetadataProbe {
    /// Server answered with the credential's metadata; `state` is `active` or
    /// `expired` (or an unknown state string from a future server).
    Ready(Box<CredentialInfo>),
    /// Route not present on this server (404/405).
    Unsupported,
    /// Older server applied its `user` scope rule to the path (403).
    ScopeDenied,
    /// Server rejected the presented token (401).
    Rejected,
    /// No HTTP response (offline, refused, timeout).
    Unreachable,
    /// Anything else, with a short safe description.
    Failed(String),
}

pub async fn fetch(client: &Client) -> MetadataProbe {
    match client.users().credential().await {
        Ok(info) => MetadataProbe::Ready(Box::new(info)),
        Err(error @ Error::Transport(_)) => {
            let _ = error;
            MetadataProbe::Unreachable
        }
        Err(error) if error.is_not_found() || error.status() == Some(405) => {
            MetadataProbe::Unsupported
        }
        Err(error) if error.status() == Some(403) => MetadataProbe::ScopeDenied,
        Err(error) if error.is_unauthorized() => MetadataProbe::Rejected,
        Err(error) => MetadataProbe::Failed(match error.status() {
            Some(status) => format!("HTTP {status} from credential metadata"),
            None => "credential metadata request failed".into(),
        }),
    }
}

/// What the two existing probes (`/users/me` and `/repos/...`) observed,
/// reduced to the only facts that prove a credential is accepted or rejected.
#[derive(Default, Clone, Copy)]
pub struct ProbeEvidence {
    /// Any probe was answered with a 403: the PAT middleware resolved an
    /// active token and refused it only on scope or allow-list.
    pub scope_denied: bool,
    /// A probe was answered with a 401 (or anonymous auth failure): the
    /// credential was not accepted.
    pub rejected: bool,
    /// A probe succeeded.
    pub accepted: bool,
    /// A probe could not reach the server.
    pub unreachable: bool,
}

impl ProbeEvidence {
    pub fn observe<T>(&mut self, result: &Result<T, Error>) {
        match result {
            Ok(_) => self.accepted = true,
            Err(error) if error.is_unauthorized() => self.rejected = true,
            Err(error) if error.is_forbidden() => self.scope_denied = true,
            Err(Error::Transport(_)) => self.unreachable = true,
            Err(_) => {}
        }
    }
}

/// Diagnostic view of one host's credential. JSON field names are stable.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub kind: Option<String>,
    pub state: String,
    pub basis: String,
    pub username: Option<String>,
    pub token_id: Option<i64>,
    pub scopes: Option<Vec<String>>,
    pub repo_restricted: Option<bool>,
    pub repos: Option<Vec<String>>,
    pub ref_restricted: Option<bool>,
    pub refs: Option<Vec<String>>,
    pub expires_at: Option<String>,
    pub expiry_known: bool,
    pub expired: bool,
    pub expiring_soon: bool,
    pub expires_in_seconds: Option<i64>,
    pub reasons: Vec<String>,
}

fn now() -> SystemTime {
    SystemTime::now()
}

fn parse_time(text: &str) -> Option<SystemTime> {
    time::parse_rfc3339(text)
}

fn expiry_fields(
    expires_at: Option<&str>,
    expiry_known: bool,
) -> (Option<i64>, bool, bool, Option<String>) {
    if !expiry_known {
        return (None, false, false, None);
    }
    let Some(raw) = expires_at else {
        // Known and absent: the server says this credential does not expire.
        return (None, false, false, None);
    };
    let Some(at) = parse_time(raw) else {
        return (
            None,
            false,
            false,
            Some("expiry time is not parseable".into()),
        );
    };
    let current = now();
    if at <= current {
        let seconds = current
            .duration_since(at)
            .ok()
            .map(|d| -(d.as_secs() as i64));
        return (seconds, true, false, None);
    }
    let left = at.duration_since(current).unwrap_or(Duration::ZERO);
    let seconds = i64::try_from(left.as_secs()).unwrap_or(i64::MAX);
    let soon = left <= EXPIRING_SOON;
    (Some(seconds), false, soon, None)
}

/// Build a snapshot from what the server said, the locally recorded metadata
/// (if any) and the other probes. Only provable states are named: when the
/// cause cannot be proven the state is `rejected` or `unknown`, with the
/// possibilities listed in `reasons`.
pub fn snapshot(
    probe: &MetadataProbe,
    token_present: bool,
    recorded: Option<&CredentialRecord>,
    token_sha256: Option<&str>,
    evidence: ProbeEvidence,
) -> Snapshot {
    let mut reasons = Vec::new();
    // A local record describes this token only when its fingerprint matches.
    let recorded = recorded.filter(|record| match (&record.token_sha256, token_sha256) {
        (Some(expected), Some(actual)) => expected == actual,
        _ => false,
    });

    let mut snapshot = match probe {
        MetadataProbe::Ready(info) => {
            let token = info.token.as_ref();
            let state = match info.state.as_str() {
                "active" => "active",
                "expired" => "expired",
                other => {
                    reasons.push(format!("server reported credential state '{other}'"));
                    other
                }
            }
            .to_string();
            let scopes = token.map(|token| token.scopes.clone());
            let repo_restricted = token.map(|token| token.repos.is_some());
            let repos = token.and_then(|token| token.repos.clone());
            let ref_restricted = token.map(|token| token.refs.is_some());
            let refs = token.and_then(|token| token.refs.clone());
            let expiry_known = token.is_some();
            let expires_at = token.and_then(|token| token.expires_at.clone());
            let (expires_in, expired, soon, expiry_note) =
                expiry_fields(expires_at.as_deref(), expiry_known);
            if state == "active" {
                reasons.push("credential metadata from the server reports active".into());
            } else if state == "expired" {
                reasons.push("credential metadata from the server reports expired".into());
            }
            if let Some(note) = expiry_note {
                reasons.push(note);
            }
            if expiry_known && expires_at.is_none() {
                reasons.push("server metadata reports that the token does not expire".into());
            }
            if info.kind == "session" {
                reasons.push("login session credential has no token scope/expiry metadata".into());
            }
            if repo_restricted == Some(true) {
                reasons.push(format!(
                    "limited to repositories: {}",
                    repos.as_deref().unwrap_or(&[]).join(", ")
                ));
            } else if repo_restricted == Some(false) {
                reasons.push("not limited to specific repositories".into());
            }
            if expired {
                reasons.push(format!(
                    "expired at {}",
                    expires_at.as_deref().unwrap_or("?")
                ));
            } else if soon {
                reasons.push(format!(
                    "expires soon at {}",
                    expires_at.as_deref().unwrap_or("?")
                ));
            }
            Snapshot {
                kind: Some(info.kind.clone()),
                state,
                basis: "server-metadata".into(),
                username: Some(info.username.clone()),
                token_id: token.map(|token| token.id),
                scopes,
                repo_restricted,
                repos,
                ref_restricted,
                refs,
                expires_at,
                expiry_known,
                expired,
                expiring_soon: soon,
                expires_in_seconds: expires_in,
                reasons: Vec::new(),
            }
        }
        MetadataProbe::Unsupported | MetadataProbe::ScopeDenied => {
            // Old server: use the local record only for display/expiry
            // evidence, never claim scopes the server did not confirm now.
            let mut snapshot = from_record(recorded, "recorded-metadata", &mut reasons);
            match probe {
                MetadataProbe::Unsupported => reasons.push(
                    "server does not expose credential metadata (older IronForge); scope and expiry are unknown unless recorded".into(),
                ),
                _ => reasons.push(
                    "credential metadata unavailable: the server answered 403 for the metadata route (older servers require the user scope on this path)".into(),
                ),
            }
            refine_with_evidence(&mut snapshot, recorded, evidence, &mut reasons);
            snapshot
        }
        MetadataProbe::Rejected => {
            let mut snapshot = from_record(recorded, "recorded-metadata", &mut reasons);
            let recorded_expired = snapshot.expired;
            if recorded.is_some() && recorded_expired {
                snapshot.state = "expired".into();
                snapshot.basis = "recorded-metadata+server-rejection".into();
                reasons.push(
                    "server rejected the credential and the recorded expiry has passed".into(),
                );
            } else if recorded.is_some() {
                snapshot.state = "rejected".into();
                snapshot.basis = "recorded-metadata+server-rejection".into();
                reasons.push(
                    "server rejected the recorded credential. It may have been revoked or deleted, but the server did not confirm the reason.".into(),
                );
            } else {
                snapshot.state = "rejected".into();
                snapshot.basis = "server-rejection".into();
                reasons.push(
                    "server rejected the credential; without recorded metadata the cause (expired, revoked or invalid) cannot be distinguished".into(),
                );
            }
            snapshot
        }
        MetadataProbe::Unreachable => {
            let mut snapshot = if recorded.is_some() {
                from_record(recorded, "recorded-offline", &mut reasons)
            } else {
                from_record(None, "http-offline", &mut reasons)
            };
            snapshot.state = "unreachable".into();
            if recorded.is_some() {
                reasons.push(
                    "server unreachable now; credential fields are the last recorded metadata"
                        .into(),
                );
            } else {
                reasons.push("server unreachable; credential metadata unknown".into());
            }
            snapshot
        }
        MetadataProbe::Failed(message) => {
            let mut snapshot = from_record(recorded, "recorded-metadata", &mut reasons);
            snapshot.state = "unknown".into();
            reasons.push(message.clone());
            refine_with_evidence(&mut snapshot, recorded, evidence, &mut reasons);
            snapshot
        }
    };
    snapshot.reasons.extend(reasons);
    snapshot.normalize(token_present)
}

fn from_record(
    recorded: Option<&CredentialRecord>,
    basis: &str,
    reasons: &mut Vec<String>,
) -> Snapshot {
    match recorded {
        Some(record) => {
            let (expires_in, expired, soon, note) =
                expiry_fields(record.expires_at.as_deref(), record.expiry_known);
            if let Some(note) = note {
                reasons.push(note);
            }
            reasons.push(format!(
                "last server metadata recorded at {}",
                record.observed_at
            ));
            Snapshot {
                kind: Some(record.kind.clone()),
                state: if expired { "expired" } else { "unknown" }.into(),
                basis: basis.into(),
                username: record.username.clone(),
                token_id: record.token_id,
                scopes: record.scopes.clone(),
                repo_restricted: record.repo_restricted,
                repos: record.repos.clone(),
                ref_restricted: record.ref_restricted,
                refs: record.refs.clone(),
                expires_at: record.expires_at.clone(),
                expiry_known: record.expiry_known,
                expired,
                expiring_soon: soon,
                expires_in_seconds: expires_in,
                reasons: Vec::new(),
            }
        }
        None => Snapshot {
            kind: None,
            state: "unknown".into(),
            basis: basis.to_string(),
            username: None,
            token_id: None,
            scopes: None,
            repo_restricted: None,
            repos: None,
            ref_restricted: None,
            refs: None,
            expires_at: None,
            expiry_known: false,
            expired: false,
            expiring_soon: false,
            expires_in_seconds: None,
            reasons: Vec::new(),
        },
    }
}

fn refine_with_evidence(
    snapshot: &mut Snapshot,
    recorded: Option<&CredentialRecord>,
    evidence: ProbeEvidence,
    reasons: &mut Vec<String>,
) {
    if snapshot.expired {
        snapshot.state = "expired".into();
        reasons.push("recorded expiry has passed".into());
        return;
    }
    if evidence.accepted || evidence.scope_denied {
        // A 403 from the PAT middleware proves the token resolved; a success
        // proves it outright. Neither proves scopes we do not have.
        snapshot.basis = if recorded.is_some() {
            format!("{}+http-probe", snapshot.basis)
        } else {
            "http-probe".into()
        };
        snapshot.state = "active".into();
        if evidence.accepted {
            reasons.push("authenticated probe succeeded".into());
        }
        if evidence.scope_denied {
            reasons.push(
                "a probe was refused by token scope or repository allow-list (403); the token itself was accepted".into(),
            );
        }
        return;
    }
    if evidence.rejected {
        if recorded.is_some() {
            snapshot.basis = "recorded-metadata+server-rejection".into();
            snapshot.state = "rejected".into();
            reasons.push(
                "server rejected the recorded credential. It may have been revoked or deleted, but the server did not confirm the reason.".into(),
            );
        } else {
            snapshot.basis = "http-probe".into();
            snapshot.state = "rejected".into();
            reasons.push(
                "server rejected the credential; the cause (expired, revoked or invalid) cannot be proven without metadata".into(),
            );
        }
        return;
    }
    if evidence.unreachable {
        if recorded.is_none() {
            snapshot.basis = "http-probe".into();
        }
        snapshot.state = "unreachable".into();
        reasons.push("server unreachable".into());
        return;
    }
    if snapshot.state == "unknown" {
        reasons.push("credential state could not be determined".into());
    }
}

impl Snapshot {
    fn normalize(mut self, token_present: bool) -> Snapshot {
        if !token_present {
            self.state = "no_credential".into();
            self.basis = "local-config".into();
            self.reasons
                .push("no token is configured for this host".into());
        }
        self
    }

    pub fn scope_known(&self) -> bool {
        self.scopes.is_some()
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": self.kind,
            "state": self.state,
            "basis": self.basis,
            "username": self.username,
            "token_id": self.token_id,
            "scopes": self.scopes,
            "scope_status": if self.scopes.is_some() { "known" } else { "unknown" },
            "repo_restricted": self.repo_restricted,
            "repos": self.repos,
            "ref_restricted": self.ref_restricted,
            "refs": self.refs,
            "expires_at": self.expires_at,
            "expiry_known": self.expiry_known,
            "expired": self.expired,
            "expiring_soon": self.expiring_soon,
            "expires_in_seconds": self.expires_in_seconds,
            "diagnosis": {
                "state": self.state,
                "basis": self.basis,
                "reasons": self.reasons,
            },
        })
    }

    /// One human-readable line for the text output (stderr), without secrets.
    pub fn summary_line(&self) -> String {
        let mut parts = Vec::new();
        parts.push(format!(
            "credential {} {} (basis: {})",
            self.kind.as_deref().unwrap_or("unknown"),
            self.state,
            self.basis
        ));
        match &self.scopes {
            Some(scopes) => parts.push(format!("scopes {}", scopes.join(","))),
            None => parts.push("scopes unknown".into()),
        }
        match self.repo_restricted {
            Some(true) => parts.push(format!(
                "limited to repositories {}",
                self.repos.as_deref().unwrap_or(&[]).join(",")
            )),
            Some(false) => parts.push("repositories unrestricted".into()),
            None => parts.push("repository restriction unknown".into()),
        }
        if self.expiry_known {
            match &self.expires_at {
                None => parts.push("no expiry".into()),
                Some(at) if self.expired => parts.push(format!("expired at {at}")),
                Some(at) if self.expiring_soon => parts.push(format!(
                    "expires soon at {at} ({})",
                    format_remaining(self.expires_in_seconds)
                )),
                Some(at) => parts.push(format!(
                    "expires at {at} ({})",
                    format_remaining(self.expires_in_seconds)
                )),
            }
        } else {
            parts.push("expiry unknown".into());
        }
        parts.join("; ")
    }
}

pub fn format_remaining(seconds: Option<i64>) -> String {
    match seconds {
        Some(value) if value < 0 => {
            let ago = value.unsigned_abs();
            format!("expired {} ago", duration_text(ago))
        }
        Some(value) => format!("in {}", duration_text(value as u64)),
        None => "unknown".into(),
    }
}

fn duration_text(seconds: u64) -> String {
    if seconds >= 86_400 {
        format!("{}d", seconds / 86_400)
    } else if seconds >= 3_600 {
        format!("{}h", seconds / 3_600)
    } else if seconds >= 60 {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}

pub fn token_fingerprint(token: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex_prefix(&hasher.finalize(), 8)
}

fn hex_prefix(bytes: &[u8], count: usize) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(count * 2);
    for byte in bytes.iter().take(count) {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

pub fn now_rfc3339() -> String {
    time::format_rfc3339(SystemTime::now()).unwrap_or_default()
}

/// Convert live server metadata into the local record stored in `hosts.toml`.
pub fn record_from_info(info: &CredentialInfo, token: &str) -> Option<CredentialRecord> {
    let token_info = info.token.as_ref()?;
    Some(CredentialRecord {
        kind: info.kind.clone(),
        token_id: Some(token_info.id),
        user_id: Some(info.user_id),
        username: Some(info.username.clone()),
        scopes: Some(token_info.scopes.clone()),
        repo_restricted: Some(token_info.repos.is_some()),
        repos: token_info.repos.clone(),
        ref_restricted: Some(token_info.refs.is_some()),
        refs: token_info.refs.clone(),
        expires_at: token_info.expires_at.clone(),
        expiry_known: true,
        observed_at: now_rfc3339(),
        token_sha256: Some(token_fingerprint(token)),
    })
}

/// Normalised set comparison for scope and list checks.
pub fn same_set(left: &[String], right: &[String]) -> bool {
    let mut left = left.to_vec();
    let mut right = right.to_vec();
    left.sort();
    left.dedup();
    right.sort();
    right.dedup();
    left == right
}

/// Whether a granted scope list covers `required`, mirroring the server's
/// hierarchy (`admin` implies everything; `repo` covers narrower repo scopes).
pub fn grants_scope(granted: &[String], required: &str) -> bool {
    const REPO_LADDER: &[&str] = &["repo", "repo:write", "repo:collab", "repo:read"];
    granted.iter().any(|scope| {
        let scope = scope.trim();
        if scope == "admin" || scope == required {
            return true;
        }
        match required {
            "repo:read" => REPO_LADDER.contains(&scope),
            "repo:collab" => matches!(scope, "repo" | "repo:write" | "repo:collab"),
            "repo:write" => matches!(scope, "repo" | "repo:write"),
            _ => false,
        }
    })
}
