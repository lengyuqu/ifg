//! CI/CD pipelines resource group (design doc §4.5). Log streaming is
//! polling-based (§7.1 option A): the WebSocket endpoint only accepts
//! session JWTs, not PATs.

use serde::Deserialize;
use serde_json::Value;

use crate::error::Error;
use crate::http::Client;
use crate::pagination::Paginator;
use crate::repos::repo_path;

fn expect_debug_ack(value: Value) -> Result<Value, Error> {
    if value.get("debug").and_then(Value::as_bool) != Some(true) {
        return Err(Error::StateMismatch(
            "the server did not confirm debug mode; inspect the run before retrying".into(),
        ));
    }
    Ok(value)
}

/// A pipeline row in `GET …/pipelines` and the detail wrapper.
#[derive(Debug, Clone, Deserialize)]
pub struct Pipeline {
    pub id: i64,
    pub repo_id: i64,
    #[serde(default)]
    pub commit_sha: Option<String>,
    pub ref_name: String,
    pub status: String,
    pub trigger_type: String,
    /// Stable workflow definition id (repository-relative path), or null.
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default, deserialize_with = "triggered_by_string")]
    pub triggered_by: Option<String>,
    /// Triggering account login, when the server resolves it.
    #[serde(default)]
    pub triggered_by_username: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    /// Current attempt number on servers that support attempt history.
    #[serde(default)]
    pub attempt: Option<i64>,
    /// Origin of the current attempt (`initial`, `pipeline_retry`,
    /// `job_rerun`); `serde_json::Value::Null` or absent for old pipelines.
    #[serde(default)]
    pub attempt_source: Option<Value>,
    #[serde(default)]
    pub attempt_count: Option<i64>,
}

/// `triggered_by` is a username string on some server versions and the user id
/// as a number on others (notably retried pipelines). Accept both; callers
/// only render it.
fn triggered_by_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value.map(|value| match value {
        Value::String(text) => text,
        other => other.to_string(),
    }))
}

/// A stage inside a pipeline detail.
/// A CI artifact listed for a pipeline.
#[derive(Debug, Clone, Deserialize)]
pub struct Artifact {
    pub id: i64,
    pub job_id: i64,
    pub name: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    /// Pipeline attempt that produced this artifact (newer servers).
    #[serde(default)]
    pub attempt: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Stage {
    pub id: i64,
    pub pipeline_id: i64,
    pub name: String,
    pub stage_order: i64,
    pub status: String,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub finished_at: Option<String>,
}

/// Bounded failure triage attached to failed jobs by newer servers: the exit
/// code, the last lines of the ANSI-stripped log, and error-looking lines from
/// anywhere in it. [`FailureSummary::from_log`] builds the same shape locally
/// when talking to a server that predates the field.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct FailureSummary {
    #[serde(default)]
    pub exit_code: Option<i64>,
    #[serde(default)]
    pub tail: Vec<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub error_lines: Vec<String>,
}

const SUMMARY_TAIL_LINES: usize = 50;
const MAX_SUMMARY_ERROR_LINES: usize = 10;
const MAX_SUMMARY_LINE_CHARS: usize = 300;

const ERROR_MARKERS: &[&str] = &[
    "error[E",
    "error:",
    "Error:",
    "ERROR",
    "FAILED",
    "FAIL ",
    "panicked at",
    "Traceback (most recent call last)",
    "AssertionError",
    "npm ERR!",
    "fatal:",
];

impl FailureSummary {
    /// Bounded summary of `log` using the server's documented rules. Used
    /// only when the server response has no `failure_summary`.
    pub fn from_log(log: Option<&str>, exit_code: Option<i64>) -> Self {
        let Some(log) = log else {
            return Self {
                exit_code,
                ..Self::default()
            };
        };
        let clean = strip_ansi(log);
        let lines: Vec<&str> = clean.lines().collect();
        let tail_start = lines.len().saturating_sub(SUMMARY_TAIL_LINES);
        let tail = lines[tail_start..]
            .iter()
            .map(|line| clip_line(line))
            .collect();
        let mut error_lines = Vec::new();
        for line in &lines {
            if error_lines.len() >= MAX_SUMMARY_ERROR_LINES {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() || !ERROR_MARKERS.iter().any(|marker| trimmed.contains(marker)) {
                continue;
            }
            let clipped = clip_line(trimmed);
            if !error_lines.contains(&clipped) {
                error_lines.push(clipped);
            }
        }
        Self {
            exit_code,
            tail,
            truncated: tail_start > 0,
            error_lines,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tail.is_empty() && self.error_lines.is_empty()
    }
}

fn clip_line(line: &str) -> String {
    if line.chars().count() <= MAX_SUMMARY_LINE_CHARS {
        return line.to_string();
    }
    let mut clipped: String = line.chars().take(MAX_SUMMARY_LINE_CHARS).collect();
    clipped.push('…');
    clipped
}

/// Remove ANSI CSI/OSC escape sequences (the display sanitizer later drops
/// leftover control characters).
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                for next in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(next) = chars.next() {
                    if next == '\u{7}' {
                        break;
                    }
                    if next == '\u{1b}' {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

/// A job inside a stage. `log` carries the accumulated output (§7.1-A).
#[derive(Debug, Clone, Deserialize)]
pub struct Job {
    pub id: i64,
    pub stage_id: i64,
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub exit_code: Option<i64>,
    #[serde(default)]
    pub environment_name: Option<String>,
    #[serde(default)]
    pub allow_failure: Option<bool>,
    #[serde(default)]
    pub log: Option<String>,
    /// Present only for failed jobs on servers with CI feedback support.
    #[serde(default)]
    pub failure_summary: Option<FailureSummary>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub finished_at: Option<String>,
}

impl Job {
    /// Terminal job states: polling stops on these (§7.1-A). `error` is what
    /// the runner records when a job could not run at all.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.status.as_str(),
            "success"
                | "succeeded"
                | "failed"
                | "failure"
                | "error"
                | "canceled"
                | "cancelled"
                | "skipped"
        )
    }

    /// States that never progress on their own: a `manual` job waits to be
    /// played, a `waiting_approval` job for an environment approval.
    /// Polling them would never end.
    pub fn is_blocked(&self) -> bool {
        matches!(self.status.as_str(), "manual" | "waiting_approval")
    }

    /// A job that ran and did not succeed (the statuses failure triage covers).
    pub fn is_failed(&self) -> bool {
        matches!(self.status.as_str(), "failed" | "failure" | "error")
    }

    /// Whether the job can be rerun through the per-job rerun endpoint.
    pub fn is_rerunnable(&self) -> bool {
        self.is_failed() || self.status == "canceled"
    }

    /// The failure summary from the server, or one derived locally from the
    /// log when talking to a server without `failure_summary`.
    pub fn summary(&self) -> FailureSummary {
        self.failure_summary
            .clone()
            .unwrap_or_else(|| FailureSummary::from_log(self.log.as_deref(), self.exit_code))
    }
}

/// `GET …/pipelines/{id}`: pipeline plus stages with their jobs.
#[derive(Debug, Clone, Deserialize)]
pub struct PipelineDetail {
    pub pipeline: Pipeline,
    pub stages: Vec<StageWithJobs>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StageWithJobs {
    pub stage: Stage,
    pub jobs: Vec<Job>,
}

impl PipelineDetail {
    /// All jobs, stage order preserved.
    pub fn jobs(&self) -> Vec<&Job> {
        self.stages
            .iter()
            .flat_map(|stage| stage.jobs.iter())
            .collect()
    }

    /// Find a job by id or by name (first match). Legacy helper; new code
    /// that takes user input should use [`PipelineDetail::select_job`], which
    /// refuses a name shared by several jobs instead of picking one.
    pub fn find_job(&self, selector: &str) -> Option<&Job> {
        self.jobs()
            .into_iter()
            .find(|job| job.id.to_string() == selector || job.name == selector)
    }

    /// Resolve a user selector (`<id>` or exact name) to exactly one job.
    ///
    /// A numeric selector matching an id wins; otherwise every job with that
    /// exact name must be unique. Ambiguous names report all matching ids.
    pub fn select_job(&self, selector: &str) -> Result<&Job, String> {
        let jobs = self.jobs();
        if let Ok(id) = selector.parse::<i64>() {
            if let Some(job) = jobs.iter().find(|job| job.id == id) {
                return Ok(job);
            }
        }
        let by_name: Vec<&Job> = jobs
            .into_iter()
            .filter(|job| job.name == selector)
            .collect();
        match by_name.as_slice() {
            [job] => Ok(job),
            [] => {
                let names: Vec<String> = self
                    .jobs()
                    .into_iter()
                    .map(|job| format!("{} ({})", job.id, job.name))
                    .collect();
                Err(format!(
                    "no job '{selector}' in this pipeline; jobs: {}",
                    if names.is_empty() {
                        "(none)".to_string()
                    } else {
                        names.join(", ")
                    }
                ))
            }
            many => {
                let ids: Vec<String> = many.iter().map(|job| job.id.to_string()).collect();
                Err(format!(
                    "job name '{selector}' is ambiguous (ids {}); pass the job id instead",
                    ids.join(", ")
                ))
            }
        }
    }

    /// Failed jobs in stage/job order, as triage commands show them.
    pub fn failed_jobs(&self) -> Vec<&Job> {
        self.jobs()
            .into_iter()
            .filter(|job| job.is_failed())
            .collect()
    }
}

/// Server-side pipeline list filters. Every field maps to one query
/// parameter the server applies before pagination; `trigger` is named
/// `event` on the CLI.
#[derive(Debug, Clone, Default)]
pub struct PipelineFilters {
    /// Branch name, tag ref or full Git ref (`ref` query parameter).
    pub reference: Option<String>,
    pub status: Option<String>,
    /// Pipeline trigger type (`trigger` query parameter).
    pub trigger: Option<String>,
    /// Exact commit SHA.
    pub commit: Option<String>,
    /// Stable workflow definition id.
    pub workflow: Option<String>,
    /// Triggering username.
    pub user: Option<String>,
    /// Inclusive lower bound on created_at (RFC 3339).
    pub created_after: Option<String>,
    /// Exclusive upper bound on created_at (RFC 3339).
    pub created_before: Option<String>,
}

impl PipelineFilters {
    fn query_suffix(&self) -> String {
        let mut pairs = url::form_urlencoded::Serializer::new(String::new());
        let mut any = false;
        for (key, value) in [
            ("ref", &self.reference),
            ("status", &self.status),
            ("trigger", &self.trigger),
            ("commit", &self.commit),
            ("workflow", &self.workflow),
            ("user", &self.user),
            ("created_after", &self.created_after),
            ("created_before", &self.created_before),
        ] {
            if let Some(value) = value {
                pairs.append_pair(key, value);
                any = true;
            }
        }
        let encoded = pairs.finish();
        if any {
            format!("?{encoded}")
        } else {
            String::new()
        }
    }
}

/// Accessor for CI endpoints of one repository.
pub struct Ci<'a> {
    client: &'a Client,
    owner: String,
    repo: String,
}

impl Client {
    /// CI pipeline endpoints of `owner/repo`.
    pub fn ci(&self, owner: &str, repo: &str) -> Ci<'_> {
        Ci {
            client: self,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }
}

impl Ci<'_> {
    fn pipelines_path(&self) -> String {
        format!("{}/pipelines", repo_path(&self.owner, &self.repo))
    }

    fn pipeline_path(&self, id: i64) -> String {
        format!("{}/{id}", self.pipelines_path())
    }

    /// Trigger a pipeline for a ref. The server resolves the ref to a commit.
    pub async fn trigger(&self, ref_name: Option<&str>) -> Result<Value, Error> {
        let body = match ref_name {
            Some(name) => serde_json::json!({ "ref_name": name }),
            None => serde_json::json!({}),
        };
        self.client
            .send(crate::Method::POST, &self.pipelines_path(), Some(&body))
            .await
    }

    /// List pipelines (paginated; no server-side filters — filter locally).
    pub fn list(&self) -> Paginator<Pipeline> {
        self.client.paginate(self.pipelines_path())
    }

    /// Raw JSON twin of [`Ci::list`].
    pub fn list_raw(&self) -> Paginator<Value> {
        self.client.paginate(self.pipelines_path())
    }

    /// Raw pipeline list with server-side filters applied before pagination.
    pub fn list_filtered(&self, filters: &PipelineFilters) -> Paginator<Value> {
        self.client.paginate(format!(
            "{}{}",
            self.pipelines_path(),
            filters.query_suffix()
        ))
    }

    /// `GET …/pipelines/{id}` — pipeline with stages and jobs.
    pub async fn get(&self, id: i64) -> Result<PipelineDetail, Error> {
        self.client
            .send(crate::Method::GET, &self.pipeline_path(id), None)
            .await
    }

    /// Raw JSON twin of [`Ci::get`].
    pub async fn get_raw(&self, id: i64) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.pipeline_path(id), None)
            .await
    }

    /// `GET …/pipelines/{id}[?attempt=N]` — raw detail of the current or a
    /// historical attempt. Callers that pass `Some(n)` must verify the
    /// response actually carries `pipeline.attempt == n`; an old server
    /// ignores the query parameter and returns the current detail.
    pub async fn get_raw_attempt(&self, id: i64, attempt: Option<i64>) -> Result<Value, Error> {
        let path = match attempt {
            Some(attempt) => format!("{}?attempt={attempt}", self.pipeline_path(id)),
            None => self.pipeline_path(id),
        };
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `DELETE …/pipelines/{id}` — delete a finished pipeline and its
    /// artifacts. Returns the server's report object.
    pub async fn delete_raw(&self, id: i64) -> Result<Value, Error> {
        self.client
            .send(crate::Method::DELETE, &self.pipeline_path(id), None)
            .await
    }

    /// `GET …/pipelines/{id}/jobs/{job_id}` — job detail with the log.
    pub async fn job(&self, pipeline_id: i64, job_id: i64) -> Result<Job, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/jobs/{job_id}", self.pipeline_path(pipeline_id)),
                None,
            )
            .await
    }

    /// Raw JSON twin of [`Ci::job`].
    pub async fn job_raw(&self, pipeline_id: i64, job_id: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/jobs/{job_id}", self.pipeline_path(pipeline_id)),
                None,
            )
            .await
    }

    /// `POST …/pipelines/{id}/retry`.
    pub async fn retry(&self, id: i64) -> Result<Value, Error> {
        self.action(id, "retry").await
    }

    /// Schedule a debug retry after checking the advertised debug capability.
    pub async fn retry_debug(&self, id: i64) -> Result<Value, Error> {
        expect_debug_ack(self.action(id, "retry-debug").await?)
    }

    /// `POST …/pipelines/{id}/cancel`.
    pub async fn cancel(&self, id: i64) -> Result<Value, Error> {
        self.action(id, "cancel").await
    }

    /// `GET …/pipelines/{id}/artifacts` — raw list of artifact objects.
    pub async fn artifacts_raw(&self, pipeline_id: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/artifacts", self.pipeline_path(pipeline_id)),
                None,
            )
            .await
    }

    /// Typed twin of [`Ci::artifacts_raw`].
    pub async fn artifacts(&self, pipeline_id: i64) -> Result<Vec<Artifact>, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/artifacts", self.pipeline_path(pipeline_id)),
                None,
            )
            .await
    }

    /// `GET /artifacts/{id}/download` — the un-read response so the caller can
    /// stream it to a temporary file.
    pub async fn download_artifact(&self, artifact_id: i64) -> Result<reqwest::Response, Error> {
        self.client
            .download_response(&format!("artifacts/{artifact_id}/download"))
            .await
    }

    /// `DELETE /artifacts/{id}`. The server answers 204, so the result is
    /// `null`.
    pub async fn delete_artifact_raw(&self, artifact_id: i64) -> Result<Value, Error> {
        let bytes = self
            .client
            .raw(
                crate::Method::DELETE,
                &format!("artifacts/{artifact_id}"),
                None,
            )
            .await?;
        crate::error::json_or_null(&bytes)
    }

    /// `POST …/jobs/{job_id}/play` — release a manual job.
    pub async fn play_job(&self, pipeline_id: i64, job_id: i64) -> Result<Value, Error> {
        self.job_action(pipeline_id, job_id, "play").await
    }

    /// `POST …/jobs/{job_id}/rerun`.
    pub async fn rerun_job(&self, pipeline_id: i64, job_id: i64) -> Result<Value, Error> {
        self.job_action(pipeline_id, job_id, "rerun").await
    }

    /// Schedule a debug job rerun after checking the advertised debug capability.
    pub async fn rerun_job_debug(&self, pipeline_id: i64, job_id: i64) -> Result<Value, Error> {
        expect_debug_ack(self.job_action(pipeline_id, job_id, "rerun-debug").await?)
    }

    /// `POST …/jobs/{job_id}/approve` — approve an environment-gated job.
    pub async fn approve_job(&self, pipeline_id: i64, job_id: i64) -> Result<Value, Error> {
        self.job_action(pipeline_id, job_id, "approve").await
    }

    async fn action(&self, id: i64, action: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/{action}", self.pipeline_path(id)),
                None,
            )
            .await
    }

    async fn job_action(
        &self,
        pipeline_id: i64,
        job_id: i64,
        action: &str,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/jobs/{job_id}/{action}", self.pipeline_path(pipeline_id)),
                None,
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(status: &str) -> Job {
        serde_json::from_value(serde_json::json!({
            "id": 1, "stage_id": 1, "name": "build", "status": status
        }))
        .unwrap()
    }

    #[test]
    fn error_is_terminal() {
        assert!(job("error").is_terminal());
        assert!(job("failed").is_terminal());
        assert!(!job("running").is_terminal());
        assert!(!job("pending").is_terminal());
    }

    #[test]
    fn manual_and_waiting_approval_are_blocked_not_terminal() {
        for status in ["manual", "waiting_approval"] {
            assert!(job(status).is_blocked(), "{status}");
            assert!(!job(status).is_terminal(), "{status}");
        }
        assert!(!job("running").is_blocked());
    }

    fn pipeline(triggered_by: serde_json::Value) -> Pipeline {
        serde_json::from_value(serde_json::json!({
            "id": 2,
            "repo_id": 3,
            "ref_name": "refs/heads/main",
            "status": "success",
            "trigger_type": "retry",
            "triggered_by": triggered_by,
            "started_at": null,
            "finished_at": null,
            "created_at": null
        }))
        .unwrap()
    }

    #[test]
    fn failure_summary_falls_back_to_log_rules() {
        let mut log = String::from("\u{1b}[31merror[E0308]\u{1b}[0m: mismatched types\n");
        for n in 0..80 {
            log.push_str(&format!("line {n}\n"));
        }
        let summary = FailureSummary::from_log(Some(&log), Some(101));
        assert_eq!(summary.exit_code, Some(101));
        assert!(summary.truncated);
        assert_eq!(summary.tail.len(), SUMMARY_TAIL_LINES);
        assert_eq!(summary.tail.last().unwrap(), "line 79");
        assert_eq!(summary.error_lines, vec!["error[E0308]: mismatched types"]);
        let none = FailureSummary::from_log(None, Some(2));
        assert!(none.is_empty());
        assert_eq!(none.exit_code, Some(2));
    }

    #[test]
    fn job_states_cover_failed_and_rerunnable() {
        assert!(job("failed").is_failed());
        assert!(job("failure").is_failed());
        assert!(job("error").is_failed());
        assert!(!job("canceled").is_failed());
        assert!(job("canceled").is_rerunnable());
        assert!(!job("success").is_rerunnable());
    }

    #[test]
    fn select_job_refuses_duplicate_names_and_accepts_ids() {
        let detail: PipelineDetail = serde_json::from_value(serde_json::json!({
            "pipeline": {"id": 1, "repo_id": 1, "ref_name": "main", "status": "failed",
                         "trigger_type": "push"},
            "stages": [{"stage": {"id": 1, "pipeline_id": 1, "name": "s", "stage_order": 0,
                                  "status": "failed"},
                        "jobs": [
                            {"id": 10, "stage_id": 1, "name": "build", "status": "failed"},
                            {"id": 11, "stage_id": 1, "name": "build", "status": "failed"},
                            {"id": 12, "stage_id": 1, "name": "lint", "status": "success"}
                        ]}]
        }))
        .unwrap();
        assert_eq!(detail.select_job("10").unwrap().id, 10);
        assert_eq!(detail.select_job("lint").unwrap().id, 12);
        let ambiguity = detail.select_job("build").unwrap_err();
        assert!(ambiguity.contains("ambiguous") && ambiguity.contains("10, 11"));
        assert!(detail.select_job("99").is_err());
        assert_eq!(detail.failed_jobs().len(), 2);
    }

    #[test]
    fn pipeline_filters_encode_every_server_parameter() {
        let filters = PipelineFilters {
            reference: Some("refs/heads/feature/ship+qa".into()),
            status: Some("failed".into()),
            trigger: Some("manual".into()),
            commit: Some("a".repeat(40)),
            workflow: Some(".gitea/workflows/release.yml".into()),
            user: None,
            created_after: None,
            created_before: None,
        };
        assert_eq!(
            filters.query_suffix(),
            "?ref=refs%2Fheads%2Ffeature%2Fship%2Bqa&status=failed&trigger=manual&commit=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&workflow=.gitea%2Fworkflows%2Frelease.yml"
        );
        assert_eq!(PipelineFilters::default().query_suffix(), "");
    }

    #[test]
    fn triggered_by_accepts_number_string_and_null() {
        assert_eq!(
            pipeline(serde_json::json!(4)).triggered_by.as_deref(),
            Some("4")
        );
        assert_eq!(
            pipeline(serde_json::json!("alice")).triggered_by.as_deref(),
            Some("alice")
        );
        assert_eq!(pipeline(serde_json::json!(null)).triggered_by, None);
    }
}
