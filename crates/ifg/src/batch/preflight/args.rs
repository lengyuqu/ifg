use std::path::PathBuf;

#[derive(Debug, clap::Subcommand)]
pub enum Commands {
    /// Check actual changes and try the selected merge order in isolation
    Preflight {
        /// Directory containing batch.json and local.json
        #[arg(long, value_name = "DIR")]
        batch: PathBuf,
        /// Explicit order file (otherwise p1/order.json or manifest order)
        #[arg(long, value_name = "FILE")]
        order: Option<PathBuf>,
        /// Require current, selected deliveries and a successful ordered merge
        #[arg(long)]
        strict: bool,
        /// Use only local facts (preflight always runs without network access)
        #[arg(long)]
        offline: bool,
        /// Print a human-readable summary (default output is one JSON report)
        #[arg(long)]
        summary: bool,
    },
}

impl Commands {
    pub fn summary(&self) -> bool {
        let Self::Preflight { summary, .. } = self;
        *summary
    }
}
