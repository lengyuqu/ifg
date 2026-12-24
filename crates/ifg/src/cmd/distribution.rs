//! Shared diagnostic vocabulary for `extension upgrade` and `skill update`.
//!
//! Source verification and publisher-signature trust are reported as two
//! separate facts. IronForge exposes no signed release attestation or
//! publisher-signature API, so digests recorded on the same server prove
//! integrity of the downloaded bytes, never who published them.

use serde_json::{json, Value};

/// The publisher-signature / attestation part of a diagnostics report.
pub(crate) fn signature_report() -> Value {
    json!({
        "status": "unavailable",
        "verified": false,
        "provided": false,
        "detail": "IronForge exposes no signed release attestation, skill-signing or publisher-signature API; a digest from the same server verifies integrity only, not who published the artifact."
    })
}

/// The source-verification part of a diagnostics report.
///
/// `verified`: `true` when the downloaded bytes were checked, `false` when a
/// check ran and refused, `null` when the preview did not download anything.
pub(crate) fn source_report(status: &str, verified: Option<bool>, detail: &str) -> Value {
    json!({
        "status": status,
        "verified": verified,
        "detail": detail,
    })
}

/// Combine both independent parts under `verification`.
pub(crate) fn verification(source: Value) -> Value {
    json!({
        "source": source,
        "signature": signature_report(),
    })
}
