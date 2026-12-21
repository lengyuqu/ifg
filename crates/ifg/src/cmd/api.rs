//! `ifg api` — raw pass-through to the IronForge REST API (paths relative to
//! `/api/v1/`). The implementation lives in the `api_*` modules; this module
//! only keeps the command entry point stable.

use crate::cli::{ApiArgs, Cli};
use crate::error::AppError;

pub async fn run(args: &ApiArgs, cli: &Cli) -> Result<(), AppError> {
    super::api_ext::run(args, cli).await
}
