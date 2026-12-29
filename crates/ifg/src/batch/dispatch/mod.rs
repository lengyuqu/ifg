//! Opt-in platform dispatch with a local write-ahead ledger.
mod execute;
mod input;
mod journal;
mod plan;
mod remote;

use std::time::SystemTime;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::batch::prepare::files;
use crate::cli::dispatch_args::*;
use crate::cli::Cli;
use crate::error::AppError;

use execute::{Execution, StepError};
use input::{Binding, Inputs};
use journal::{Journal, Writer};
use plan::{Action, Plan};
use remote::Remote;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Failure {
    ActorChanged,
    Denied,
    Dependency,
    GroupChanged,
    InvalidParameters,
    Mismatch,
    NotAttempted,
    NotFound,
    Session,
    Unavailable,
    Unknown,
    Unsupported,
    KeyConflict,
    Rejected,
}

impl Failure {
    fn code(self) -> &'static str {
        match self {
            Self::ActorChanged => "DISPATCH_IDENTITY_CHANGED",
            Self::Denied => "PLATFORM_PERMISSION_DENIED",
            Self::Dependency => "DISPATCH_DEPENDENCY_BLOCKED",
            Self::GroupChanged => "GROUP_VERSION_OR_LINKS_CHANGED",
            Self::InvalidParameters => "DISPATCH_TEMPLATE_PARAMETERS_INVALID",
            Self::Mismatch => "PLATFORM_BINDING_MISMATCH",
            Self::NotAttempted => "DISPATCH_ACTION_NOT_ATTEMPTED",
            Self::NotFound => "PLATFORM_OBJECT_UNAVAILABLE",
            Self::Session => "DISPATCH_SESSION_UNAVAILABLE",
            Self::Unavailable => "PLATFORM_UNAVAILABLE",
            Self::Unknown => "REMOTE_RESULT_UNKNOWN",
            Self::Unsupported => "DISPATCH_CAPABILITY_UNAVAILABLE",
            Self::KeyConflict => "DISPATCH_REQUEST_KEY_CONFLICT",
            Self::Rejected => "DISPATCH_REQUEST_REJECTED",
        }
    }

    fn read(error: ifg_client::Error) -> Self {
        if error.is_unauthorized() || error.is_forbidden() {
            return Self::Denied;
        }
        if error.is_not_found() {
            return Self::NotFound;
        }
        if error.status() == Some(405) {
            return Self::Unsupported;
        }
        Self::Unavailable
    }

    fn write(error: ifg_client::Error) -> Self {
        match error.code() {
            Some("IDEMPOTENCY_KEY_REUSED") => Self::KeyConflict,
            Some("SESSION_EXPIRED" | "SESSION_CREDENTIALS_REQUIRED") => Self::Session,
            Some("VERSION_CONFLICT" | "LINK_ALREADY_EXISTS") => Self::GroupChanged,
            _ => match error.status() {
                Some(401 | 403) => Self::Denied,
                Some(404 | 405) => Self::NotFound,
                Some(400 | 409 | 422) => Self::Rejected,
                _ => Self::Unknown,
            },
        }
    }
}

fn invalid(reason: &str) -> AppError {
    AppError::Usage(reason.into())
}

fn changed() -> AppError {
    AppError::Other("PLAN_CHANGED: dispatch input, approval or recorded binding changed; inspect the preview and journal".into())
}

fn now() -> String {
    crate::time::format_rfc3339(SystemTime::now()).unwrap_or_default()
}

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn json_digest(value: &Value) -> String {
    digest(&serde_json::to_vec(value).expect("serializable JSON"))
}

impl Commands {
    pub async fn run(&self, cli: &Cli) -> Result<(), AppError> {
        match self {
            Self::Dispatch(args) => dispatch(args, cli).await,
        }
    }
}

async fn dispatch(args: &DispatchArgs, cli: &Cli) -> Result<(), AppError> {
    if !input::repository_name(&args.anchor) {
        return Err(invalid("--anchor must be OWNER/REPO"));
    }
    let root = files::existing_dir(&args.batch)?;
    let Some(mapping) = &args.mapping else {
        if args.apply.is_some()
            || args.reconcile.is_some()
            || args.publish.is_some()
            || !args.sessions.is_empty()
        {
            return Err(invalid(
                "dispatch apply, reconcile, publish, and sessions require --mapping",
            ));
        }
        let (manifest, bytes) = input::read_manifest(&root)?;
        let batch = super::observe::records::parse_manifest(manifest)?;
        emit(
            args,
            json!({
                "schema": "ifg.collab.dispatch/1", "batch_id": batch.batch_id, "revision": batch.revision,
                "manifest_digest": digest(&bytes), "observed_at": now(), "status": "unbound",
                "reason": "DISPATCH_MAPPING_NOT_SELECTED", "actions": Vec::<Value>::new(),
                "remote_requests": 0, "writes_performed": false
            }),
        );
        return Ok(());
    };

    let explicit = crate::context::env_url().ok_or_else(|| {
        invalid("set IRONFORGE_URL to the explicitly selected IronForge instance")
    })?;
    let url = url::Url::parse(explicit.trim()).map_err(|_| invalid("invalid IRONFORGE_URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(
            "IRONFORGE_URL must be an HTTP(S) instance URL without credentials, query or fragment",
        ));
    }
    let ctx = crate::cmd::bootstrap(cli)
        .map_err(|_| AppError::Auth("could not open the selected dispatch account".into()))?;
    if ctx.host.token.is_none() {
        return Err(AppError::Auth(
            "dispatch needs authentication to the selected instance".into(),
        ));
    }
    let instance = ctx.client.base_url();
    if instance.origin() != url.origin()
        || instance.path().trim_end_matches('/') != url.path().trim_end_matches('/')
    {
        return Err(invalid(
            "resolved dispatch instance differs from IRONFORGE_URL",
        ));
    }
    let instance_digest = digest(instance.as_str().trim_end_matches('/').as_bytes());
    let inputs = Inputs::load(root, &args.anchor, mapping, instance)?;
    let sessions = inputs.sessions(args, &ctx.host.url)?;
    let remote = Remote(&ctx.client);
    let saved = journal::read(&inputs.root)?;
    validate_saved(saved.as_ref(), &inputs, &instance_digest)?;
    execute::validate_bindings(&inputs, saved.as_ref())?;

    let is_write = args.apply.is_some() || args.publish.is_some() || args.bind.is_some();
    if let Some(op_id) = &args.reconcile {
        if args.bind.is_none() {
            let journal = saved
                .as_ref()
                .ok_or_else(|| AppError::NotFound("dispatch journal was not found".into()))?;
            let action = find_action(journal, op_id)?;
            let mut row = action_row(&inputs, action, journal.receipts.get(op_id), None, None);
            row.as_object_mut()
                .expect("action object")
                .remove("template");
            emit(
                args,
                report(
                    &inputs,
                    Some(&journal.plan),
                    "reconcile",
                    None,
                    0,
                    false,
                    vec![row],
                ),
            );
            return Ok(());
        }
    }

    let account = match remote.account().await {
        Ok(account) => account,
        Err(error) => return blocked(args, &inputs, saved.as_ref(), error, is_write),
    };

    if let Some(id) = &args.bind {
        if !input::object_id(id) {
            return Err(invalid(
                "--bind requires an independently verified IronForge object ID",
            ));
        }
        let (mut writer, mut journal) = open_saved(&inputs, &instance_digest)?;
        let action = find_action(
            &journal,
            args.reconcile.as_deref().expect("clap dependency"),
        )?
        .clone();
        let mut work = Execution {
            remote: &remote,
            inputs: &inputs,
            account,
            sessions: &sessions,
            writer: &mut writer,
            journal: &mut journal,
            requests: 0,
        };
        let result = work.bind(&action, id).await;
        let reason = match result {
            Ok(()) => None,
            Err(StepError::Remote(error)) => Some(error),
            Err(StepError::Local(error)) => return Err(error),
        };
        let row = action_row(
            &inputs,
            &action,
            journal.receipts.get(&action.op_id),
            reason,
            reason.is_none().then_some(id),
        );
        emit(
            args,
            report(
                &inputs,
                Some(&journal.plan),
                if reason.is_none() { "bound" } else { "blocked" },
                reason,
                0,
                reason.is_none(),
                vec![row],
            ),
        );
        return if reason.is_none() {
            Ok(())
        } else {
            Err(AppError::Exit(1))
        };
    }

    if let Some(confirmation) = &args.publish {
        let (mut writer, mut journal) = open_saved(&inputs, &instance_digest)?;
        if journal.plan.digest() != *confirmation {
            return Err(changed());
        }
        let publication_retry = journal.publication.as_ref().is_some_and(|publication| {
            publication.manifest_digest == inputs.manifest_digest
                && publication.revision == inputs.revision
        });
        if !publication_retry
            && (journal.plan.revision != inputs.revision
                || journal.plan.manifest_digest != inputs.manifest_digest)
        {
            return Err(changed());
        }
        let mut rows = Vec::new();
        let mut failure = None;
        for action in &journal.plan.actions {
            let result = async {
                let id = journal.bound_id(action).ok_or(Failure::Dependency)?;
                execute::check_access(&remote, &inputs, account, action).await?;
                execute::verify_object(&remote, &inputs, &journal, action, id).await?;
                Ok::<_, Failure>(id)
            }
            .await;
            if let Err(error) = result {
                failure = Some(error);
            }
            rows.push(action_row(
                &inputs,
                action,
                journal.receipts.get(&action.op_id),
                result.err(),
                result.ok(),
            ));
        }
        if let Some(error) = failure {
            emit(
                args,
                report(
                    &inputs,
                    Some(&journal.plan),
                    "blocked",
                    Some(error),
                    0,
                    false,
                    rows,
                ),
            );
            return Err(AppError::Exit(1));
        }
        let published = writer.publish(&mut journal)?;
        let mut result = report(
            &inputs,
            Some(&journal.plan),
            "published",
            None,
            0,
            published,
            rows,
        );
        result["publication"] = json!(journal.publication);
        emit(args, result);
        return Ok(());
    }

    let Some(confirmation) = &args.apply else {
        let plan = match &saved {
            Some(journal) if journal.plan.account_id != account => {
                return blocked(args, &inputs, saved.as_ref(), Failure::ActorChanged, false);
            }
            Some(journal) if journal.plan.revision == inputs.revision => journal.plan.clone(),
            Some(journal)
                if journal.publication.as_ref().is_some_and(|publication| {
                    publication.manifest_digest == inputs.manifest_digest
                        && publication.revision == inputs.revision
                }) =>
            {
                journal.plan.clone()
            }
            Some(journal) => journal.plan.with_revision(&inputs),
            None => match plan::plan(&remote, &inputs, instance_digest, account, &sessions).await {
                Ok(plan) => plan,
                Err(error) => return blocked(args, &inputs, None, error, false),
            },
        };
        let mut rows = Vec::new();
        for action in &plan.actions {
            let receipt = saved
                .as_ref()
                .and_then(|journal| journal.receipts.get(&action.op_id));
            let result = execute::check_access(&remote, &inputs, account, action).await;
            rows.push(action_row(&inputs, action, receipt, result.err(), None));
        }
        let mut value = report(&inputs, Some(&plan), "preview", None, 0, false, rows);
        let already_published = saved
            .as_ref()
            .and_then(|saved| saved.publication.as_ref())
            .is_some_and(|publication| publication.manifest_digest == inputs.manifest_digest);
        value["publication_pending"] =
            json!(inputs.binding == Binding::Required && !already_published);
        emit(args, value);
        return Ok(());
    };

    let plan = match &saved {
        Some(journal) if journal.plan.account_id != account => {
            return blocked(args, &inputs, saved.as_ref(), Failure::ActorChanged, true);
        }
        Some(journal) => approved_revision(journal, &inputs),
        None => match plan::plan(
            &remote,
            &inputs,
            instance_digest.clone(),
            account,
            &sessions,
        )
        .await
        {
            Ok(plan) => plan,
            Err(error) => return blocked(args, &inputs, None, error, true),
        },
    };
    if plan.digest() != *confirmation {
        return Err(changed());
    }
    let (mut writer, current) = Writer::open(&inputs)?;
    validate_saved(current.as_ref(), &inputs, &instance_digest)?;
    let update_plan = current.as_ref().is_none_or(|journal| journal.plan != plan);
    let mut journal = match current {
        Some(mut journal) => {
            if approved_revision(&journal, &inputs) != plan {
                return Err(changed());
            }
            journal.plan = plan;
            journal
        }
        None => Journal::new(plan),
    };
    execute::validate_bindings(&inputs, Some(&journal))?;
    if update_plan {
        writer.save(&journal, true)?;
    }
    let actions = journal.plan.actions.clone();
    let mut work = Execution {
        remote: &remote,
        inputs: &inputs,
        account,
        sessions: &sessions,
        writer: &mut writer,
        journal: &mut journal,
        requests: 0,
    };
    let mut rows = Vec::new();
    let mut failed = false;
    let mut failed_tasks = std::collections::BTreeSet::new();
    let mut group_ready = false;
    let mut prior_links_ready = true;
    for action in &actions {
        let dependency_blocked = match action.kind {
            plan::Kind::Group => false,
            plan::Kind::Task => execute::group_id(work.journal).is_none(),
            plan::Kind::Link => {
                !group_ready || !prior_links_ready || failed_tasks.contains(&action.index)
            }
        };
        let result = if dependency_blocked {
            Err(StepError::Remote(Failure::Dependency))
        } else {
            work.action(action).await
        };
        let (id, reason) = match result {
            Ok(id) => (Some(id), None),
            Err(StepError::Remote(error)) => {
                failed = true;
                match action.kind {
                    plan::Kind::Group => {}
                    plan::Kind::Task => {
                        failed_tasks.insert(action.index);
                    }
                    plan::Kind::Link => {
                        prior_links_ready = false;
                    }
                }
                (None, Some(error))
            }
            Err(StepError::Local(error)) => return Err(error),
        };
        if action.kind == plan::Kind::Group {
            group_ready = id.is_some();
        }
        rows.push(action_row(
            &inputs,
            action,
            work.journal.receipts.get(&action.op_id),
            reason,
            id.as_deref(),
        ));
    }
    let requests = work.requests;
    let wrote = work.writer.wrote;
    let mut value = report(
        &inputs,
        Some(&journal.plan),
        if failed { "partial" } else { "verified" },
        None,
        requests,
        wrote,
        rows,
    );
    value["publication_pending"] = json!(
        inputs.binding == Binding::Required
            && !journal
                .publication
                .as_ref()
                .is_some_and(|publication| publication.manifest_digest == inputs.manifest_digest)
    );
    emit(args, value);
    if failed {
        Err(AppError::Exit(1))
    } else {
        Ok(())
    }
}

fn approved_revision(journal: &Journal, inputs: &Inputs) -> Plan {
    if journal.publication.as_ref().is_some_and(|publication| {
        publication.manifest_digest == inputs.manifest_digest
            && publication.revision == inputs.revision
    }) {
        journal.plan.clone()
    } else {
        journal.plan.with_revision(inputs)
    }
}

fn open_saved<'a>(inputs: &'a Inputs, instance: &str) -> Result<(Writer<'a>, Journal), AppError> {
    let (writer, journal) = Writer::open(inputs)?;
    let journal =
        journal.ok_or_else(|| AppError::NotFound("dispatch journal was not found".into()))?;
    validate_saved(Some(&journal), inputs, instance)?;
    execute::validate_bindings(inputs, Some(&journal))?;
    Ok((writer, journal))
}

fn validate_saved(
    saved: Option<&Journal>,
    inputs: &Inputs,
    instance: &str,
) -> Result<(), AppError> {
    if saved.is_some_and(|journal| {
        !journal.plan.matches_inputs(inputs, instance)
            || !(journal.plan.compatible_revision(inputs)
                || journal.publication.as_ref().is_some_and(|publication| {
                    inputs.previous_revision == Some(publication.revision)
                        && inputs.revision > publication.revision
                }))
            || !journal.plan.valid_layout(inputs)
    }) {
        return Err(changed());
    }
    Ok(())
}

fn find_action<'a>(journal: &'a Journal, id: &str) -> Result<&'a Action, AppError> {
    journal
        .plan
        .actions
        .iter()
        .find(|action| action.op_id == id)
        .ok_or_else(|| AppError::NotFound("dispatch action was not found".into()))
}

fn blocked(
    args: &DispatchArgs,
    inputs: &Inputs,
    saved: Option<&Journal>,
    error: Failure,
    write: bool,
) -> Result<(), AppError> {
    emit(
        args,
        report(
            inputs,
            saved.map(|saved| &saved.plan),
            "blocked",
            Some(error),
            0,
            false,
            Vec::new(),
        ),
    );
    if write {
        Err(AppError::Exit(if error == Failure::Denied { 4 } else { 1 }))
    } else {
        Ok(())
    }
}

fn action_row(
    inputs: &Inputs,
    action: &Action,
    receipt: Option<&journal::Receipt>,
    error: Option<Failure>,
    id: Option<&str>,
) -> Value {
    let status = match (id, receipt, error) {
        (Some(_), _, _) => "verified",
        (None, Some(receipt), _) if !receipt.verified => "unknown",
        (None, _, Some(_)) => "blocked",
        (None, Some(_), None) => "recorded",
        _ => "ready",
    };
    let detail = error.or_else(|| receipt.and_then(|receipt| receipt.last_failure));
    let reason = if status == "unknown" {
        Some(Failure::Unknown)
    } else {
        error
    };
    let mut value = json!({
        "op_id": action.op_id, "kind": action.kind, "status": status,
        "item_id": action.index.map(|index| &inputs.targets[index].item.id),
        "reason": reason.map(Failure::code), "detail": detail.map(Failure::code),
        "attempts": receipt.map_or(0, |receipt| receipt.attempts),
        "request_body_digest": receipt.map(|receipt| &receipt.payload_digest)
    });
    if let Some(id) = id {
        value["object_id"] = json!(id);
        value["proof"] = json!(receipt.and_then(|receipt| receipt.proof));
    }
    if error.is_none() {
        if let Some(template) = &action.template {
            value["template"] = json!({
                "id": template.id, "version": template.version, "snapshot_digest": template.snapshot_digest,
                "rules_commit": template.rules_commit, "rules_digest": template.rules_digest
            });
        }
    }
    value
}

fn report(
    inputs: &Inputs,
    plan: Option<&Plan>,
    status: &str,
    reason: Option<Failure>,
    requests: usize,
    wrote: bool,
    actions: Vec<Value>,
) -> Value {
    json!({
        "schema": "ifg.collab.dispatch/1", "batch_id": inputs.batch_id,
        "revision": inputs.revision, "manifest_digest": inputs.manifest_digest,
        "plan_digest": plan.map(Plan::digest), "binding": inputs.binding,
        "status": status, "reason": reason.map(Failure::code), "observed_at": now(),
        "remote_requests": requests, "writes_performed": wrote, "actions": actions
    })
}

fn emit(args: &DispatchArgs, report: Value) {
    if args.summary {
        println!(
            "Dispatch {} for {} (revision {}).",
            report["status"].as_str().unwrap_or_default(),
            report["batch_id"].as_str().unwrap_or_default(),
            report["revision"]
        );
        if let Some(digest) = report["plan_digest"].as_str() {
            println!("Plan digest {digest}");
        }
        if let Some(reason) = report["reason"].as_str() {
            println!("{reason}");
        }
        if let Some(rows) = report["actions"].as_array() {
            for row in rows {
                println!(
                    "{} {} {}",
                    row["kind"].as_str().unwrap_or_default(),
                    row["op_id"].as_str().unwrap_or_default(),
                    row["status"].as_str().unwrap_or_default()
                );
                if let Some(reason) = row["detail"].as_str().or(row["reason"].as_str()) {
                    println!("  {reason}");
                }
            }
        }
    } else {
        crate::output::print_json(&report);
    }
}
