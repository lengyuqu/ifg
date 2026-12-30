//! Allowlisted records shared by the writer and the v1 parser.
use serde_json::{json, Map, Value};

use crate::batch::{observe::records::full_oid, targets};

use super::digest;

pub(in crate::batch::audit) fn row(value: &Value) -> Option<Value> {
    let kind = value["kind"].as_str()?;
    let fields: &[&str] = match kind {
        "item" => &[
            "id",
            "repo",
            "selected",
            "required",
            "stage",
            "verdict",
            "own_verdict",
            "source",
            "candidate_oid",
            "local_oid",
            "target_oid",
            "disposition",
            "attempt",
            "base_oid",
            "delivery_digest",
            "recorded_revision",
            "replaced_by",
            "worktree",
        ],
        "check" => &["item", "check_id", "verdict", "source", "evidence_id"],
        "evidence" => &[
            "item",
            "check_id",
            "id",
            "source",
            "acknowledged_source",
            "recorded_outcome",
            "verdict",
            "candidate_oid",
            "run_id",
        ],
        "dependency" => &[
            "item",
            "stage",
            "prerequisite",
            "resolved_item",
            "requires",
            "verdict",
        ],
        "gap" => &["ref", "reason", "category", "source", "required", "item"],
        "impact" => &["ref", "item", "stage", "indirect", "required", "potential"],
        "run" => &[
            "id",
            "reason",
            "source",
            "revision",
            "digest",
            "selection",
            "outcome",
            "candidate_oid",
            "tree_oid",
            "unreferenced",
        ],
        "run_reference" => &["item", "stage", "run_id", "reason"],
        "run_replacement" => &["run_id", "supersedes"],
        "integration" => &[
            "repo",
            "stage",
            "reason",
            "required",
            "source",
            "verdict",
            "run_id",
            "ref",
            "candidate_oid",
            "tree_oid",
            "target_oid",
        ],
        "integration_run" => &[
            "repo",
            "run_id",
            "stage",
            "reason",
            "required",
            "source",
            "verdict",
            "outcome",
            "candidate_scope",
            "candidate_oid",
            "tree_oid",
            "digest",
            "input_digest",
            "input_platform",
            "lock_digest",
            "image_id",
            "server_commit",
            "binary_digest",
            "run_kind",
            "selection",
            "recorded_at",
            "ref",
        ],
        _ => return None,
    };
    let mut result = Map::new();
    result.insert("kind".into(), json!(kind));
    for &key in fields {
        if let Some(field) = value.get(key).filter(|field| allowed(key, field)) {
            result.insert(key.into(), field.clone());
        }
    }
    Some(Value::Object(result))
}

fn allowed(key: &str, value: &Value) -> bool {
    if value.is_null() {
        return true;
    }
    match key {
        "required" | "selected" | "indirect" | "potential" | "unreferenced" => {
            return value.is_boolean()
        }
        "revision" | "recorded_revision" => {
            return value.as_u64().is_some_and(|revision| revision > 0)
        }
        _ => {}
    }
    let Some(text) = value.as_str() else {
        return false;
    };
    match key {
        "candidate_oid" | "local_oid" | "target_oid" | "tree_oid" | "base_oid"
        | "server_commit" => full_oid(text),
        "delivery_digest" | "input_digest" | "ref" | "evidence_id" | "image_id" => {
            prefixed_digest(text)
        }
        "digest" | "lock_digest" | "binary_digest" => {
            unprefixed_digest(text) || prefixed_digest(text)
        }
        "input_platform" => platform(text),
        "recorded_at" => timestamp(text),
        "selection" => selection(text),
        "reason" => {
            text.len() <= 96
                && !text.is_empty()
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        }
        "source" | "acknowledged_source" => matches!(
            text,
            "manual"
                | "legacy"
                | "mixed"
                | "controlled"
                | "unknown"
                | "manifest"
                | "local_record"
                | "local_git"
                | "platform"
                | "delivery_evaluator"
                | "offline"
                | "local"
                | "historical"
                | "saved"
                | "local_review"
                | "agent_report"
                | "not_queried"
        ),
        "stage" | "requires" => matches!(
            text,
            "handoff"
                | "combine"
                | "integration"
                | "delivery"
                | "candidate"
                | "validation"
                | "smoke"
                | "server_full"
                | "client_docs"
                | "client_full"
                | "client_e2e"
                | "baseline"
                | "pull_request"
                | "ci"
                | "merge"
                | "sync"
        ),
        "verdict" | "own_verdict" => matches!(text, "ready" | "blocked" | "unknown" | "stale"),
        "outcome" | "recorded_outcome" => {
            matches!(text, "passed" | "failed" | "unknown" | "incomplete")
        }
        "run_kind" => matches!(text, "docs" | "full" | "cargo" | "nextest" | "e2e"),
        "disposition" => matches!(text, "active" | "replaced" | "cancelled" | "not_applicable"),
        "worktree" => matches!(
            text,
            "clean" | "dirty" | "unrelated" | "wrong_branch" | "unavailable" | "unbound"
        ),
        "candidate_scope" => matches!(text, "known" | "unknown"),
        "category" => matches!(
            text,
            "unstable"
                | "unfinished"
                | "failed"
                | "incomparable"
                | "not_queried"
                | "manual"
                | "verified"
                | "missing"
                | "invalid"
                | "unavailable"
                | "outdated"
                | "unconfirmed"
        ),
        "id" => id(text) || prefixed_digest(text),
        "item" | "repo" | "check_id" | "attempt" | "run_id" | "supersedes" | "prerequisite"
        | "resolved_item" | "replaced_by" => id(text),
        _ => false,
    }
}

pub(super) fn id(text: &str) -> bool {
    text.len() <= 128
        && text
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && !text.ends_with('.')
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

pub(super) fn timestamp(text: &str) -> bool {
    text.len() <= 64
        && text.as_bytes().get(13) == Some(&b':')
        && text.as_bytes().get(16) == Some(&b':')
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b"-:+. TZz".contains(&byte))
        && crate::time::parse_rfc3339(text).is_some()
}

fn platform(text: &str) -> bool {
    text.split_once('/').is_some_and(|(os, arch)| {
        matches!(
            os,
            "linux"
                | "macos"
                | "windows"
                | "freebsd"
                | "netbsd"
                | "openbsd"
                | "dragonfly"
                | "illumos"
                | "solaris"
        ) && matches!(
            arch,
            "aarch64"
                | "x86_64"
                | "x86"
                | "arm"
                | "powerpc64"
                | "riscv64"
                | "s390x"
                | "loongarch64"
        )
    })
}

fn selection(text: &str) -> bool {
    matches!(
        text,
        "docs" | "ifg" | "ironforge" | "collab-context" | "collab-registry"
    ) || text
        .split_once(':')
        .is_some_and(|target| targets::TESTS.contains(&target))
}

pub(super) fn prefixed_digest(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(unprefixed_digest)
}

fn unprefixed_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

pub(in crate::batch::audit) fn opaque(value: &Value) -> Value {
    if value.is_null() {
        Value::Null
    } else {
        json!(digest(value.to_string().as_bytes()))
    }
}
