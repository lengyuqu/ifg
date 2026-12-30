use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Inspect and explicitly collect a batch's build resources.
    Resources(ResourcesArgs),
    /// Inspect, collect, or import candidate-bound validation runs.
    Runs(RunsArgs),
}

impl Commands {
    pub fn summary(&self) -> bool {
        match self {
            Self::Resources(args) => args.summary,
            Self::Runs(args) => args.summary,
        }
    }
}

#[derive(Debug, Args)]
pub struct ResourcesArgs {
    #[arg(long)]
    pub batch: PathBuf,
    #[arg(long, global = true)]
    pub summary: bool,
    /// Explain saved snapshots and evidence applicability as JSON without collecting resources.
    #[arg(long, conflicts_with = "summary")]
    pub advice: bool,
    /// Use an explicit disk budget input with --advice or --summary.
    #[arg(long)]
    pub budget: Option<PathBuf>,
    #[command(subcommand)]
    pub action: Option<ResourceAction>,
}

#[derive(Debug, Subcommand)]
pub enum ResourceAction {
    /// Collect effective target paths and filesystem capacity for one bound repository.
    Collect {
        #[arg(long)]
        repo_id: String,
        #[arg(long, value_enum)]
        phase: Phase,
        /// Inspect the registered build directories for allocated bytes.
        #[arg(long)]
        sizes: bool,
        /// Space reserved on each filesystem, in bytes.
        #[arg(long, default_value_t)]
        reserve_bytes: u64,
        /// Estimated extra bytes per build from a comparable run.
        #[arg(long)]
        estimate_bytes: Option<u64>,
        /// Import a bounded local peak series with --phase after.
        #[arg(long)]
        peak_sample: Option<PathBuf>,
    },
    /// Register an additional local build directory for the next collection.
    Register {
        #[arg(long)]
        repo_id: String,
        #[arg(long)]
        path: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Phase {
    Before,
    After,
}

#[derive(Debug, Args)]
pub struct RunsArgs {
    #[arg(long)]
    pub batch: PathBuf,
    #[arg(long, global = true)]
    pub summary: bool,
    #[command(subcommand)]
    pub action: Option<RunAction>,
}

#[derive(Debug, Subcommand)]
pub enum RunAction {
    /// Read a sealed run.
    Show { run_id: String },
    /// Execute a fixed check from an isolated checkout of the selected candidate.
    Collect(RunSpec),
    /// Parse an external transcript as manual evidence.
    Import {
        #[command(flatten)]
        spec: RunSpec,
        #[arg(long)]
        transcript: PathBuf,
        #[arg(long)]
        exit_code: i32,
    },
}

#[derive(Debug, Args)]
pub struct RunSpec {
    #[arg(long)]
    pub repo_id: String,
    /// Exact local checkout of the bound repository.
    #[arg(long)]
    pub checkout: PathBuf,
    #[arg(long)]
    pub candidate: String,
    #[arg(long, value_enum)]
    pub kind: RunKind,
    /// ifg or ironforge for full/docs, a fixed E2E scenario, or a fixed targeted test.
    #[arg(long)]
    pub selection: String,
    /// Approve a specific reported skipped test by CASE=REASON.
    #[arg(long = "allow-skip")]
    pub allowed_skips: Vec<String>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum RunKind {
    Cargo,
    Nextest,
    Docs,
    Full,
    E2e,
}
