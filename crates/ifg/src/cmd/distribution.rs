//! Shared diagnostic vocabulary for `extension upgrade` and `skill update`.
//!
//! Source verification and publisher-signature trust are reported as two
//! separate facts. These previews do not fetch Release attestations.
//! A server digest alone does not establish who published the bytes.

use serde_json::{json, Value};

/// The publisher-signature / attestation part of a diagnostics report.
pub(crate) fn signature_report() -> Value {
    json!({
        "status": "unavailable",
        "verified": false,
        "provided": false,
        "detail": "This command does not check publisher-signature trust. A digest verifies integrity only. For a release asset use ifg release verify-asset --require-attestation with a trust file."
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
