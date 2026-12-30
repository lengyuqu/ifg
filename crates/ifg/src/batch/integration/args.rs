use std::path::PathBuf;

#[derive(Debug, clap::Subcommand)]
pub enum Commands {
    /// Read integration stages or explicitly bind local evidence
    Integration(IntegrationArgs),
}

impl Commands {
    pub fn summary(&self) -> bool {
        match self {
            Self::Integration(args) => args.summary,
        }
    }
}

#[derive(Debug, Default, clap::Args)]
#[command(group(clap::ArgGroup::new("integration_write").multiple(false).args([
    "record_candidate", "record_pr", "record_run", "record_baseline", "record_observation"
])))]
pub struct IntegrationArgs {
    /// Directory containing the collaboration batch
    #[arg(long, value_name = "DIR")]
    pub batch: PathBuf,
    /// Forbid every network source and show earlier observations as historical
    #[arg(long, conflicts_with_all = ["github", "ironforge"])]
    pub offline: bool,
    /// Allow read-only GitHub API requests through gh
    #[arg(long)]
    pub github: bool,
    /// Allow read-only requests to the instance in IRONFORGE_URL
    #[arg(long)]
    pub ironforge: bool,
    /// Render a compact human-readable report
    #[arg(long)]
    pub summary: bool,
    /// Print one paginated JSON handoff report (at most 8192 bytes per page)
    #[arg(long, conflicts_with_all = ["summary", "integration_write"])]
    pub compact: bool,
    /// Compare this compact view with an explicitly saved local snapshot
    #[arg(long, requires = "compact", value_name = "FILE")]
    pub since: Option<PathBuf>,
    /// Continue from the previous page of the same compact view
    #[arg(long, requires = "compact", value_name = "CURSOR")]
    pub cursor: Option<String>,
    /// Exit 1 while a required integration stage is outstanding
    #[arg(long)]
    pub strict: bool,
    /// Record a real local candidate commit for a repository
    #[arg(long, value_name = "REPO=OID")]
    pub record_candidate: Option<String>,
    /// Require the observed target to match a full commit OID
    #[arg(long, requires = "record_candidate", value_name = "OID")]
    pub candidate_target: Option<String>,
    /// Explicitly acknowledge a candidate path changed by conflict resolution or extra edits
    #[arg(long, requires = "record_candidate", value_name = "PATH")]
    pub extra_path: Vec<String>,
    /// Reason for the manually acknowledged candidate paths
    #[arg(long, requires = "extra_path", value_name = "TEXT")]
    pub extra_reason: Option<String>,
    /// Bind a pull request number to the current recorded candidate
    #[arg(long, value_name = "REPO=NUMBER")]
    pub record_pr: Option<String>,
    /// Require all CI checks reported for the exact pull request head
    #[arg(long, requires = "record_pr")]
    pub require_ci: bool,
    /// Bind a sealed B4 integration run by ID
    #[arg(long, value_name = "RUN_ID")]
    pub record_run: Option<String>,
    /// Bind the run as a post-sync smoke check for the current live target
    #[arg(long, requires = "record_run")]
    pub post_sync: bool,
    /// Record an authenticated baseline for the merged server repository
    #[arg(long, requires_all = ["ironforge", "baseline_container", "baseline_snapshot", "batch_exemptions"], value_name = "SERVER_REPO")]
    pub record_baseline: Option<String>,
    /// Client repository ID when the server supplies more than one baseline
    #[arg(long, requires = "record_baseline", value_name = "CLIENT_REPO")]
    pub baseline_client: Option<String>,
    /// Local Docker container ID serving the selected IronForge URL
    #[arg(long, requires = "record_baseline", value_name = "CONTAINER_ID")]
    pub baseline_container: Option<String>,
    /// Tracked OpenAPI snapshot path in the current client candidate
    #[arg(long, requires = "record_baseline", value_name = "PATH")]
    pub baseline_snapshot: Option<String>,
    /// JSON array of temporary client exemption lines owned by this batch
    #[arg(long, requires = "record_baseline", value_name = "FILE")]
    pub batch_exemptions: Option<PathBuf>,
    /// Controlled B4 scenario when the contract requires combined E2E
    #[arg(long, requires = "record_baseline", value_name = "NAME")]
    pub e2e_selection: Option<String>,
    /// Refresh the stored observation of an already bound pull request
    #[arg(long, value_name = "REPO")]
    pub record_observation: Option<String>,
}
