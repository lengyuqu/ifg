use std::path::PathBuf;

#[derive(Debug, clap::Subcommand)]
pub enum Commands {
    /// Preview or explicitly apply an IronForge dispatch plan.
    Dispatch(DispatchArgs),
}

#[derive(Debug, clap::Args)]
pub struct DispatchArgs {
    /// Directory containing batch.json.
    #[arg(long)]
    pub batch: PathBuf,
    /// Explicit IronForge coordination repository, OWNER/REPO.
    #[arg(long, value_name = "OWNER/REPO")]
    pub anchor: String,
    /// Coordinator-approved IronForge mapping specification.
    #[arg(long)]
    pub mapping: Option<PathBuf>,
    /// Existing private session file for a mapped OWNER/REPO. Repeat per repository.
    #[arg(long = "session", value_name = "OWNER/REPO=FILE")]
    pub sessions: Vec<String>,
    /// Execute exactly the preview identified by this digest.
    #[arg(long, value_name = "PLAN_DIGEST", conflicts_with_all = ["reconcile", "publish"])]
    pub apply: Option<String>,
    /// Publish verified task IDs as the next P0 batch revision.
    #[arg(long, value_name = "PLAN_DIGEST", conflicts_with = "reconcile")]
    pub publish: Option<String>,
    /// Inspect the recorded request and evidence needed for this action.
    #[arg(long, value_name = "OP_ID")]
    pub reconcile: Option<String>,
    /// Confirm an independently identified remote object after validating it.
    #[arg(long, value_name = "OBJECT_ID", requires = "reconcile")]
    pub bind: Option<String>,
    /// Print a compact human-readable report instead of JSON.
    #[arg(long)]
    pub summary: bool,
}

impl Commands {
    pub fn summary(&self) -> bool {
        match self {
            Self::Dispatch(args) => args.summary,
        }
    }
}
