use std::path::PathBuf;

use clap::Args;

#[derive(Debug, Args)]
pub struct AuditArgs {
    /// Directory containing the batch manifest and trusted local bindings
    #[arg(long, value_name = "DIR", required_unless_present = "from")]
    pub batch: Option<PathBuf>,
    /// Use local evidence only
    #[arg(long, required = true)]
    pub offline: bool,
    /// Audit this delivery and its prerequisites (repeatable)
    #[arg(long, value_name = "ID", conflicts_with = "from")]
    pub item: Vec<String>,
    /// Print one byte-bounded JSON page
    #[arg(long, conflicts_with_all = ["export", "from", "recap"])]
    pub compact: bool,
    /// Continue a compact report from a previous page
    #[arg(long, requires = "compact")]
    pub cursor: Option<String>,
    /// Return 1 for required evidence gaps
    #[arg(long)]
    pub strict: bool,
    /// Create a redacted review bundle at a new directory
    #[arg(long, value_name = "DIR", requires = "batch", conflicts_with_all = ["from", "recap"])]
    pub export: Option<PathBuf>,
    /// Verify a review bundle, optionally comparing an explicitly bound local batch
    #[arg(long, value_name = "DIR", conflicts_with = "recap")]
    pub from: Option<PathBuf>,
    /// Compare a new local controlled integration run (repeatable)
    #[arg(long, value_name = "ID", requires_all = ["from", "batch"])]
    pub rerun: Vec<String>,
    /// Summarize execution and review counts from existing local records
    #[arg(long)]
    pub recap: bool,
}
