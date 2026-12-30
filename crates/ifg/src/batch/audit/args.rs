use std::path::PathBuf;

use clap::Args;

#[derive(Debug, Args)]
pub struct AuditArgs {
    /// Directory containing the batch manifest and local evidence
    #[arg(long, value_name = "DIR")]
    pub batch: PathBuf,
    /// Use local evidence only
    #[arg(long, required = true)]
    pub offline: bool,
    /// Audit this delivery and its prerequisites (repeatable)
    #[arg(long, value_name = "ID")]
    pub item: Vec<String>,
    /// Print one byte-bounded JSON page
    #[arg(long)]
    pub compact: bool,
    /// Continue a compact report from a previous page
    #[arg(long, requires = "compact")]
    pub cursor: Option<String>,
    /// Return 1 for required local evidence gaps
    #[arg(long)]
    pub strict: bool,
}
