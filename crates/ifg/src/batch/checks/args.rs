use std::path::PathBuf;

#[derive(Debug, clap::Subcommand)]
pub enum Commands {
    /// Recommend focused checks or run one reviewed local selection
    Check(CheckArgs),
    /// Submit existing run evidence as a new delivery attempt
    Submit(SubmitArgs),
    /// Preview, accept or revoke local evidence for one delivery attempt
    Review(ReviewArgs),
}

#[derive(Debug, clap::Args)]
pub struct CheckArgs {
    /// Local batch records directory
    #[arg(long)]
    pub batch: PathBuf,
    /// Delivery item ID
    #[arg(long)]
    pub item: String,
    /// Run one declared check ID
    #[arg(long, requires = "trust_worktree")]
    pub run: Option<String>,
    /// Explicitly authorize running the fixed selection in this absolute worktree
    #[arg(long, requires = "run", value_name = "ABSOLUTE_PATH")]
    pub trust_worktree: Option<PathBuf>,
    /// Run one exact named test for development feedback
    #[arg(long, requires = "run", conflicts_with = "supersedes")]
    pub case: Option<String>,
    /// Explicitly replace a failed run after redoing its full selection
    #[arg(long, requires = "run", value_name = "RUN_ID")]
    pub supersedes: Vec<String>,
    /// Display a human-readable report
    #[arg(long)]
    pub summary: bool,
}

#[derive(Debug, clap::Args)]
pub struct SubmitArgs {
    /// Local batch records directory
    #[arg(long)]
    pub batch: PathBuf,
    /// Delivery item ID
    #[arg(long)]
    pub item: String,
    /// Include a sealed run; repeat for several checks
    #[arg(long, required = true, value_name = "RUN_ID")]
    pub run_id: Vec<String>,
    /// Display a human-readable report
    #[arg(long)]
    pub summary: bool,
}

#[derive(Debug, clap::Args)]
pub struct ReviewArgs {
    /// Local batch records directory
    #[arg(long)]
    pub batch: PathBuf,
    /// Delivery item ID
    #[arg(long)]
    pub item: String,
    /// Delivery attempt ID
    #[arg(long)]
    pub attempt: String,
    /// Accept the evidence selected by the preview digest
    #[arg(long, conflicts_with = "revoke", value_name = "DIGEST")]
    pub accept: Option<String>,
    /// Revoke acknowledgement of this attempt using the preview digest
    #[arg(long, conflicts_with = "basis", value_name = "DIGEST")]
    pub revoke: Option<String>,
    /// Reason for acknowledging the previewed evidence
    #[arg(long, conflicts_with = "basis")]
    pub reason: Option<String>,
    /// JSON mapping selected evidence IDs to their individual reasons
    #[arg(long, requires = "accept")]
    pub basis: Option<PathBuf>,
    /// Coordinator name, otherwise use the bound Git user.name
    #[arg(long)]
    pub reviewer: Option<String>,
    /// Display a human-readable report
    #[arg(long)]
    pub summary: bool,
}

impl Commands {
    pub fn summary(&self) -> bool {
        match self {
            Self::Check(args) => args.summary,
            Self::Submit(args) => args.summary,
            Self::Review(args) => args.summary,
        }
    }
}
