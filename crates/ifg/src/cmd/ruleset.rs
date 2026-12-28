//! IronForge branch and tag protection rules (`ifg ruleset …`).
//!
//! IronForge does not have GitHub-style rulesets: branch protection rules and
//! tag protection rules are separate objects with separate ID sequences, and
//! their fields are not the `gh ruleset` model. `list`/`view`/`create`/`edit`/
//! `delete` keep the server's own fields and add `kind`, `model` and
//! `github_ruleset_equivalent: false` so a script cannot mistake them for a
//! GitHub ruleset. `check` calls the server's read-only preflight, which
//! reuses the actual push/direct-commit decision functions and reports
//! `allowed`, `denied` or `unknown` — unknown is never treated as allowed.

use ifg_client::{path_segment, Method};
use serde_json::{json, Map, Value};

use super::{bootstrap, confirm, show, CommandContext};
use crate::cli::{Cli, RulesetCommand, RulesetRuleFields};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

pub async fn run(command: &RulesetCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = || resolve_repo(cli.repo.as_deref(), &ctx.host).map(|repo| repo_base(&repo));
    match command {
        RulesetCommand::List { kind, org, parents } => {
            let scope = rule_scope(cli, org.as_deref(), false, repo)?;
            list(&ctx, cli, &scope, kind.as_deref(), parents.unwrap_or(false)).await
        }
        RulesetCommand::View {
            id,
            kind,
            org,
            parent,
        } => {
            let scope = rule_scope(cli, org.as_deref(), *parent, repo)?;
            view(&ctx, cli, &scope, *id, kind.as_deref().unwrap_or("branch")).await
        }
        RulesetCommand::Effective { branch } => effective(&ctx, cli, &repo()?, branch).await,
        RulesetCommand::Check {
            ref_name,
            kind,
            action,
        } => check(&ctx, cli, &repo()?, ref_name, kind, action).await,
        RulesetCommand::Create {
            kind,
            org,
            pattern,
            fields,
        } => {
            let scope = rule_scope(cli, org.as_deref(), false, repo)?;
            create(
                &ctx,
                cli,
                &scope,
                kind.as_deref().unwrap_or("branch"),
                pattern,
                fields,
            )
            .await
        }
        RulesetCommand::Edit {
            id,
            kind,
            org,
            fields,
            yes,
        } => {
            let scope = rule_scope(cli, org.as_deref(), false, repo)?;
            edit(
                &ctx,
                cli,
                &scope,
                *id,
                kind.as_deref().unwrap_or("branch"),
                fields,
                *yes,
            )
            .await
        }
        RulesetCommand::Delete { id, kind, org, yes } => {
            let scope = rule_scope(cli, org.as_deref(), false, repo)?;
            delete(
                &ctx,
                cli,
                &scope,
                *id,
                kind.as_deref().unwrap_or("branch"),
                *yes,
            )
            .await
        }
    }
}

fn repo_base(repo: &RepoContext) -> String {
    format!(
        "repos/{}/{}",
        path_segment(&repo.owner),
        path_segment(&repo.name)
    )
}

enum RuleScope {
    Repository(String),
    Organization(String),
    Inherited(String),
}

impl RuleScope {
    fn path(&self, kind: &str) -> Result<String, AppError> {
        match self {
            Self::Repository(base) if kind == "branch" => Ok(format!("{base}/branches/protection")),
            Self::Repository(base) => Ok(format!("{base}/tags/protection")),
            Self::Organization(org) if kind == "branch" => {
                Ok(format!("orgs/{}/branches/protection", path_segment(org)))
            }
            Self::Inherited(base) if kind == "branch" => {
                Ok(format!("{base}/branches/protection/inherited"))
            }
            _ => Err(AppError::Usage(
                "organization rules apply to branches only".into(),
            )),
        }
    }

    fn annotate(&self, rule: Value, kind: &str) -> Value {
        let mut rule = annotate(rule, kind);
        if let Some(object) = rule.as_object_mut() {
            match self {
                Self::Organization(org) => {
                    object.insert("source".into(), json!("organization"));
                    object.entry("organization").or_insert_with(|| json!(org));
                }
                Self::Inherited(_) => {
                    object.insert("source".into(), json!("organization"));
                }
                Self::Repository(_) => {}
            }
        }
        rule
    }

    fn api_error(&self, error: ifg_client::Error) -> AppError {
        match self {
            Self::Repository(_) => error.into(),
            _ => super::repo::capability_hint(error, "organization branch protection"),
        }
    }

    fn missing_rule(&self, kind: &str, id: i64) -> AppError {
        let location = match self {
            Self::Repository(_) => "in the selected repository",
            Self::Organization(_) => "in the selected organization",
            Self::Inherited(_) => "among the inherited rules",
        };
        AppError::NotFound(format!(
            "{kind} protection rule {id} was not found {location}"
        ))
    }
}

fn rule_scope(
    cli: &Cli,
    org: Option<&str>,
    inherited: bool,
    repo: impl FnOnce() -> Result<String, AppError>,
) -> Result<RuleScope, AppError> {
    if let Some(org) = org {
        if cli.repo.is_some() {
            return Err(AppError::Usage(
                "--org and --repo cannot be combined".into(),
            ));
        }
        if org.trim().is_empty() || org.contains('/') {
            return Err(AppError::Usage(
                "--org requires an organization name".into(),
            ));
        }
        return Ok(RuleScope::Organization(org.into()));
    }
    if inherited {
        return Ok(RuleScope::Inherited(repo()?));
    }
    Ok(RuleScope::Repository(repo()?))
}

async fn effective(
    ctx: &CommandContext,
    cli: &Cli,
    base: &str,
    branch: &str,
) -> Result<(), AppError> {
    if branch.trim().is_empty() || branch.starts_with("refs/") || branch.contains('*') {
        return Err(AppError::Usage(
            "provide an exact branch name without refs/heads/".into(),
        ));
    }
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("branch", branch)
        .finish();
    let result: Value = ctx
        .client
        .send(
            Method::GET,
            &format!("{base}/branches/protection/effective?{query}"),
            None,
        )
        .await
        .map_err(|error| super::repo::capability_hint(error, "effective branch protection"))?;
    if cli.structured() {
        show(cli, &result);
        return Ok(());
    }
    output::line!("Branch {}", output::sanitize(branch));
    let rows: Vec<Vec<String>> = result["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|rule| {
            vec![
                rule_source(rule),
                value_text(&rule["id"]),
                rule_pattern(rule, "branch").to_owned(),
                branch_summary(rule),
            ]
        })
        .collect();
    if rows.is_empty() {
        output::line!("No matching protection rules.");
    } else {
        output::print_table(&["SOURCE", "ID", "PATTERN", "SUMMARY"], &rows);
        output::line!("Effective {}", branch_summary(&result["effective"]));
        if let Some(ids) = parse_id_list(&result["effective"]["allowed_push_user_ids"]) {
            output::line!("Allowed push user IDs {}", ids_display(&ids));
        }
    }
    Ok(())
}

fn model_name(kind: &str) -> &'static str {
    if kind == "branch" {
        "ironforge_branch_protection"
    } else {
        "ironforge_tag_protection"
    }
}

fn annotate(mut rule: Value, kind: &str) -> Value {
    if let Some(object) = rule.as_object_mut() {
        object.insert("kind".into(), json!(kind));
        object.insert("model".into(), json!(model_name(kind)));
        object.insert("github_ruleset_equivalent".into(), json!(false));
    }
    rule
}

async fn fetch_rules(
    ctx: &CommandContext,
    scope: &RuleScope,
    kind: &str,
) -> Result<Vec<Value>, AppError> {
    let path = scope.path(kind)?;
    ctx.client
        .send(Method::GET, &path, None)
        .await
        .map_err(|error| scope.api_error(error))
}

fn rule_pattern<'a>(rule: &'a Value, kind: &str) -> &'a str {
    if kind == "branch" {
        rule["branch_name"].as_str().unwrap_or("")
    } else {
        rule["pattern"].as_str().unwrap_or("")
    }
}

fn parse_string_list(value: &Value) -> Option<Vec<String>> {
    match value {
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect(),
        Value::String(raw) => serde_json::from_str::<Vec<String>>(raw).ok(),
        _ => None,
    }
}

fn parse_id_list(value: &Value) -> Option<Vec<i64>> {
    match value {
        Value::Array(items) => items.iter().map(Value::as_i64).collect(),
        Value::String(raw) => serde_json::from_str::<Vec<i64>>(raw).ok(),
        _ => None,
    }
}

fn ids_display(ids: &[i64]) -> String {
    if ids.is_empty() {
        "none".to_string()
    } else {
        ids.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn value_text(value: &Value) -> String {
    match value {
        Value::Null => "—".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let rendered: Vec<String> = items.iter().map(value_text).collect();
            rendered.join(", ")
        }
        Value::Object(_) => value.to_string(),
    }
}

fn compact_value(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            let rendered: Vec<String> = items.iter().map(compact_value).collect();
            format!("[{}]", rendered.join(", "))
        }
        Value::String(text) => text.clone(),
        other => value_text(other),
    }
}

fn branch_summary(rule: &Value) -> String {
    let mut parts = Vec::new();
    let require_pr = rule["require_pr"].as_bool().unwrap_or(false);
    let allow_force_push = rule["allow_force_push"].as_bool().unwrap_or(false);
    if require_pr {
        parts.push("requires PR".to_string());
    } else if !allow_force_push {
        parts.push("direct push refused".to_string());
    } else {
        parts.push("direct push allowed".to_string());
    }
    if rule["require_signed_commits"].as_bool().unwrap_or(false) {
        parts.push("signed commits".to_string());
    }
    if rule["require_approval"].as_bool().unwrap_or(false) {
        parts.push(format!(
            "approvals {}",
            rule["required_approvals"].as_i64().unwrap_or(1)
        ));
    }
    if rule["require_status_check"].as_bool().unwrap_or(false) {
        let checks = parse_string_list(&rule["required_status_checks"]).unwrap_or_default();
        if checks.is_empty() {
            parts.push("status checks (none listed)".to_string());
        } else {
            parts.push(format!("checks {}", checks.join(", ")));
        }
    }
    if let Some(ids) = parse_id_list(&rule["allowed_push_user_ids"]) {
        if !ids.is_empty() {
            parts.push(format!("push allowlist {}", ids_display(&ids)));
        }
    }
    parts.join(", ")
}

fn tag_summary(rule: &Value) -> String {
    let ids = parse_id_list(&rule["allowed_user_ids"]).unwrap_or_default();
    format!("allowed users: {}", ids_display(&ids))
}

async fn list(
    ctx: &CommandContext,
    cli: &Cli,
    scope: &RuleScope,
    kind: Option<&str>,
    parents: bool,
) -> Result<(), AppError> {
    let kinds: &[&str] = match kind {
        Some("branch") => &["branch"],
        Some("tag") => &["tag"],
        None if matches!(scope, RuleScope::Organization(_)) => &["branch"],
        _ => &["branch", "tag"],
    };
    let mut items = Vec::new();
    for selected in kinds {
        for rule in fetch_rules(ctx, scope, selected).await? {
            let mut rule = scope.annotate(rule, selected);
            if parents && rule.is_object() {
                rule["source"] = json!("repository");
            }
            items.push(rule);
        }
    }
    if let RuleScope::Repository(base) = scope {
        if parents && kinds.contains(&"branch") {
            let inherited = RuleScope::Inherited(base.clone());
            for rule in fetch_rules(ctx, &inherited, "branch").await? {
                items.push(inherited.annotate(rule, "branch"));
            }
        }
    }
    if cli.structured() {
        show(cli, &Value::Array(items));
        return Ok(());
    }
    if items.is_empty() {
        output::line!("No protection rules.");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|rule| {
            let rule_kind = rule["kind"].as_str().unwrap_or("");
            let summary = if rule_kind == "branch" {
                branch_summary(rule)
            } else {
                tag_summary(rule)
            };
            let mut row = vec![
                rule_kind.to_string(),
                rule["id"].to_string(),
                rule_pattern(rule, rule_kind).to_string(),
                summary,
            ];
            if parents || matches!(scope, RuleScope::Organization(_)) {
                row.insert(0, rule_source(rule));
            }
            row
        })
        .collect();
    if parents || matches!(scope, RuleScope::Organization(_)) {
        output::print_table(&["SOURCE", "KIND", "ID", "PATTERN", "SUMMARY"], &rows);
    } else {
        output::print_table(&["KIND", "ID", "PATTERN", "SUMMARY"], &rows);
    }
    Ok(())
}

fn rule_source(rule: &Value) -> String {
    rule["organization"]
        .as_str()
        .map(|org| format!("organization {org}"))
        .unwrap_or_else(|| value_text(&rule["source"]))
}

async fn view(
    ctx: &CommandContext,
    cli: &Cli,
    scope: &RuleScope,
    id: i64,
    kind: &str,
) -> Result<(), AppError> {
    let rules = fetch_rules(ctx, scope, kind).await?;
    let rule = rules
        .iter()
        .find(|rule| rule["id"].as_i64() == Some(id))
        .ok_or_else(|| scope.missing_rule(kind, id))?;
    let rule = scope.annotate(rule.clone(), kind);
    if cli.structured() {
        show(cli, &rule);
        return Ok(());
    }
    let mut rows: Vec<Vec<String>> = vec![
        vec!["ID".into(), rule["id"].to_string()],
        vec!["Kind".into(), kind.to_string()],
        vec!["Pattern".into(), rule_pattern(&rule, kind).to_string()],
    ];
    if rule["source"].is_string() {
        rows.push(vec!["Source".into(), rule_source(&rule)]);
    }
    if kind == "branch" {
        rows.push(vec!["Require PR".into(), value_text(&rule["require_pr"])]);
        rows.push(vec![
            "Require status check".into(),
            value_text(&rule["require_status_check"]),
        ]);
        let checks = match parse_string_list(&rule["required_status_checks"]) {
            Some(list) => {
                if list.is_empty() {
                    "none".to_string()
                } else {
                    list.join(", ")
                }
            }
            None => value_text(&rule["required_status_checks"]),
        };
        rows.push(vec!["Required status checks".into(), checks]);
        rows.push(vec![
            "Require approval".into(),
            value_text(&rule["require_approval"]),
        ]);
        let approvals = match rule["required_approvals"].as_i64() {
            Some(count) => count.to_string(),
            None => "— (default 1 when approval is required)".to_string(),
        };
        rows.push(vec!["Required approvals".into(), approvals]);
        rows.push(vec![
            "Allow force push".into(),
            value_text(&rule["allow_force_push"]),
        ]);
        rows.push(vec![
            "Require signed commits".into(),
            value_text(&rule["require_signed_commits"]),
        ]);
        let allowlist = parse_id_list(&rule["allowed_push_user_ids"])
            .map(|ids| ids_display(&ids))
            .unwrap_or_else(|| value_text(&rule["allowed_push_user_ids"]));
        rows.push(vec!["Allowed push user IDs".into(), allowlist]);
    } else {
        let allowlist = parse_id_list(&rule["allowed_user_ids"])
            .map(|ids| ids_display(&ids))
            .unwrap_or_else(|| value_text(&rule["allowed_user_ids"]));
        rows.push(vec!["Allowed user IDs".into(), allowlist]);
    }
    rows.push(vec![
        "Created".into(),
        output::human_time(rule["created_at"].as_str()),
    ]);
    rows.push(vec![
        "Updated".into(),
        output::human_time(rule["updated_at"].as_str()),
    ]);
    output::print_table(&["FIELD", "VALUE"], &rows);
    Ok(())
}

fn map_preflight_error(error: ifg_client::Error) -> AppError {
    match &error {
        ifg_client::Error::Api {
            status: 404 | 405,
            code: None,
            ..
        } => AppError::Other(
            "server does not support protection preflight \
             (GET /repos/{owner}/{name}/protection/check); it is older than this ifg — \
             upgrade IronForge"
                .into(),
        ),
        _ => AppError::Client(error),
    }
}

async fn check(
    ctx: &CommandContext,
    cli: &Cli,
    base: &str,
    ref_name: &str,
    kind: &str,
    action: &str,
) -> Result<(), AppError> {
    if ref_name.trim().is_empty() {
        return Err(AppError::Usage(
            "provide a branch or tag name (without refs/heads/ or refs/tags/)".into(),
        ));
    }
    let api_action = match action {
        "direct-commit" => "direct_commit",
        _ => "push",
    };
    if kind == "tag" && api_action == "direct_commit" {
        return Err(AppError::Usage(
            "--action direct-commit applies to branches only; tags have no direct-commit path"
                .into(),
        ));
    }
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query
        .append_pair("kind", kind)
        .append_pair("ref_name", ref_name)
        .append_pair("action", api_action);
    let path = format!("{base}/protection/check?{}", query.finish());
    let value: Value = ctx
        .client
        .send(Method::GET, &path, None)
        .await
        .map_err(map_preflight_error)?;
    if cli.structured() {
        show(cli, &value);
        return Ok(());
    }
    print_check(&value, kind, action);
    Ok(())
}

fn print_check(value: &Value, kind: &str, action: &str) {
    let decision = value["decision"].as_str().unwrap_or("unknown");
    output::line!(
        "Ref: {} ({}, action {})",
        output::sanitize(value["ref"].as_str().unwrap_or("")),
        kind,
        action
    );
    output::line!("Decision: {}", decision.to_ascii_uppercase());
    let viewer = &value["viewer"];
    output::line!(
        "Viewer: authenticated={}, can_write={}, can_admin={}, allowlisted={}",
        viewer["authenticated"],
        viewer["can_write"],
        viewer["can_admin"],
        viewer["allowlisted"]
    );

    let reasons = value["reasons"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if reasons.is_empty() {
        output::line!("Rejection reasons: none");
    } else {
        output::line!("Rejection reasons:");
        for reason in reasons {
            let mut origin = reason["source"].as_str().unwrap_or("").to_string();
            if let Some(id) = reason["rule_id"].as_i64() {
                origin.push_str(&format!(", rule #{id}"));
            }
            output::line!(
                "  - [{}] {} ({})",
                output::sanitize(reason["code"].as_str().unwrap_or("")),
                output::sanitize(reason["message"].as_str().unwrap_or("")),
                origin
            );
        }
    }

    let rules = value["matched_rules"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if rules.is_empty() {
        output::line!("Matched rules: none");
    } else {
        output::line!("Matched rules ({}):", rules.len());
        for rule in rules {
            output::line!(
                "  - {} #{} pattern '{}' (allowlisted: {})",
                rule["kind"].as_str().unwrap_or(kind),
                rule["id"],
                output::sanitize(rule_pattern(rule, kind)),
                rule["allowlisted"]
            );
        }
    }

    output::line!("Applies to:");
    if rules.is_empty() {
        output::line!(
            "  - no protection rule matches; Git writes still require repository write permission, \
             a token with repo:write and any token branch limit"
        );
    } else {
        for rule in rules {
            let id = &rule["id"];
            let pattern = output::sanitize(rule_pattern(rule, kind));
            if kind == "branch" {
                let ids = parse_id_list(&rule["allowed_push_user_ids"]).unwrap_or_default();
                let audience = if ids.is_empty() {
                    "everyone (no push allowlist)".to_string()
                } else {
                    format!(
                        "everyone except allowlisted user IDs [{}]",
                        ids_display(&ids)
                    )
                };
                let mut line =
                    format!("  - branch #{id} '{pattern}': push restrictions apply to {audience}");
                if rule["require_signed_commits"].as_bool() == Some(true) {
                    line.push_str("; signed commits apply to everyone (allowlist does not waive)");
                }
                if rule["allowlisted"].as_bool() == Some(true) {
                    line.push_str("; this viewer is allowlisted for push restrictions");
                }
                output::line!("{}", line);
            } else {
                let ids = parse_id_list(&rule["allowed_user_ids"]).unwrap_or_default();
                let audience = if ids.is_empty() {
                    "nobody (the allowlist is empty)".to_string()
                } else {
                    format!("only allowlisted user IDs [{}]", ids_display(&ids))
                };
                output::line!(
                    "  - tag #{id} '{pattern}': tag creation/update is allowed for {audience}"
                );
            }
        }
    }
    let token = &viewer["token"];
    match token["type"].as_str() {
        Some("pat") => {
            let allow = token["ref_allowlist"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            output::line!(
                "  - token: PAT scopes '{}', branch-limited: {}, ref allowlist: {}",
                output::sanitize(token["scopes"].as_str().unwrap_or("")),
                token["branch_limited"],
                if allow.is_empty() {
                    "none"
                } else {
                    allow.as_str()
                }
            );
        }
        Some("session") => output::line!("  - token: login session (no PAT scope or branch limit)"),
        _ => output::line!("  - token: anonymous (no write credential)"),
    }

    let requirements = value["requirements"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let effective: Vec<&Value> = requirements
        .iter()
        .filter(|item| item["effective"].as_bool() == Some(true))
        .collect();
    if effective.is_empty() {
        output::line!("Effective requirements: none");
    } else {
        output::line!("Effective requirements:");
        for item in effective {
            output::line!(
                "  - {}={} (rule #{} '{}')",
                output::sanitize(item["requirement"].as_str().unwrap_or("")),
                compact_value(&item["value"]),
                item["rule_id"],
                output::sanitize(item["rule_pattern"].as_str().unwrap_or(""))
            );
        }
    }

    let unknowns = value["unknowns"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if unknowns.is_empty() {
        output::line!("Unknowns: none");
    } else {
        output::line!("Unknowns:");
        for unknown in unknowns {
            output::line!(
                "  - [{}] {}",
                output::sanitize(unknown["code"].as_str().unwrap_or("")),
                output::sanitize(unknown["message"].as_str().unwrap_or(""))
            );
        }
    }

    if let Some(merge) = value["merge"].as_object() {
        output::line!(
            "Merge: {} (evaluated: {}; {}; use `ifg pr readiness <number>` for PR gates)",
            merge
                .get("decision")
                .and_then(Value::as_str)
                .unwrap_or("unknown"),
            merge
                .get("evaluated")
                .cloned()
                .unwrap_or(Value::Bool(false)),
            if merge.get("rule_matching").and_then(Value::as_str)
                == Some("first_repository_rule_and_all_organization_rules")
            {
                "repository and inherited rules"
            } else {
                "first matching branch rule only"
            }
        );
        match merge.get("rule").and_then(Value::as_object) {
            Some(rule) => output::line!(
                "  - rule: branch #{} '{}'",
                rule.get("id").cloned().unwrap_or(Value::Null),
                output::sanitize(rule.get("pattern").and_then(Value::as_str).unwrap_or(""))
            ),
            None => output::line!("  - rule: none"),
        }
        if let Some(items) = merge.get("requirements").and_then(Value::as_array) {
            for item in items {
                output::line!(
                    "  - {}={} (rule #{} '{}')",
                    output::sanitize(item["requirement"].as_str().unwrap_or("")),
                    compact_value(&item["value"]),
                    item["rule_id"],
                    output::sanitize(item["rule_pattern"].as_str().unwrap_or(""))
                );
            }
        }
        if let Some(items) = merge.get("unknowns").and_then(Value::as_array) {
            for item in items {
                output::line!(
                    "  - unknown [{}] {}",
                    output::sanitize(item["code"].as_str().unwrap_or("")),
                    output::sanitize(item["message"].as_str().unwrap_or(""))
                );
            }
        }
    }
}

fn bool_flag(positive: bool, negative: bool) -> Option<bool> {
    if positive {
        Some(true)
    } else if negative {
        Some(false)
    } else {
        None
    }
}

fn validate_pattern(kind: &str, pattern: &str) -> Result<String, AppError> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err(AppError::Usage(format!("{kind} pattern must not be empty")));
    }
    if trimmed.chars().count() > 255 {
        return Err(AppError::Usage(format!(
            "{kind} pattern must be at most 255 characters"
        )));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(AppError::Usage(format!(
            "{kind} pattern must not contain whitespace or control characters"
        )));
    }
    if trimmed.starts_with("refs/") {
        return Err(AppError::Usage(
            "omit the refs/heads/ or refs/tags/ prefix from the pattern".into(),
        ));
    }
    if trimmed.contains("..") {
        return Err(AppError::Usage("pattern must not contain '..'".into()));
    }
    Ok(trimmed.to_string())
}

fn validate_checks(checks: &[String]) -> Result<(), AppError> {
    for check in checks {
        if check.trim().is_empty() || check.chars().any(char::is_control) {
            return Err(AppError::Usage(
                "required status check names must be non-empty printable strings".into(),
            ));
        }
    }
    Ok(())
}

fn validate_fields_for_kind(kind: &str, fields: &RulesetRuleFields) -> Result<(), AppError> {
    if kind == "tag" {
        let branch_option_used = fields.require_pr
            || fields.no_require_pr
            || fields.require_status_check
            || fields.no_require_status_check
            || fields.require_approval
            || fields.no_require_approval
            || fields.allow_force_push
            || fields.no_allow_force_push
            || fields.require_signed_commits
            || fields.no_require_signed_commits
            || !fields.required_status_checks.is_empty()
            || fields.clear_required_status_checks
            || fields.required_approvals.is_some()
            || !fields.allowed_push_users.is_empty()
            || fields.clear_allowed_push_users;
        if branch_option_used {
            return Err(AppError::Usage(
                "branch rule options cannot be used with --kind tag; tag rules only take \
                 --allowed-user/--clear-allowed-users (and --pattern on create)"
                    .into(),
            ));
        }
    } else if !fields.allowed_users.is_empty() || fields.clear_allowed_users {
        return Err(AppError::Usage(
            "--allowed-user/--clear-allowed-users are tag rule options; use \
             --allowed-push-user/--clear-allowed-push-users for branch rules"
                .into(),
        ));
    }
    Ok(())
}

fn build_create_body(
    kind: &str,
    pattern: &str,
    fields: &RulesetRuleFields,
) -> Result<Value, AppError> {
    validate_fields_for_kind(kind, fields)?;
    if fields.clear_required_status_checks
        || fields.clear_allowed_push_users
        || fields.clear_allowed_users
    {
        return Err(AppError::Usage(
            "--clear-* options are only valid with `ifg ruleset edit`".into(),
        ));
    }
    let pattern = validate_pattern(kind, pattern)?;
    let mut body = Map::new();
    if kind == "branch" {
        body.insert("branch_name".into(), json!(pattern));
        if let Some(value) = bool_flag(fields.require_pr, fields.no_require_pr) {
            body.insert("require_pr".into(), json!(value));
        }
        if let Some(value) = bool_flag(fields.require_status_check, fields.no_require_status_check)
        {
            body.insert("require_status_check".into(), json!(value));
        }
        if !fields.required_status_checks.is_empty() {
            validate_checks(&fields.required_status_checks)?;
            body.insert(
                "required_status_checks".into(),
                json!(fields.required_status_checks),
            );
        }
        if let Some(value) = bool_flag(fields.require_approval, fields.no_require_approval) {
            body.insert("require_approval".into(), json!(value));
        }
        if let Some(count) = fields.required_approvals {
            body.insert("required_approvals".into(), json!(count));
        }
        if let Some(value) = bool_flag(fields.allow_force_push, fields.no_allow_force_push) {
            body.insert("allow_force_push".into(), json!(value));
        }
        if let Some(value) = bool_flag(
            fields.require_signed_commits,
            fields.no_require_signed_commits,
        ) {
            body.insert("require_signed_commits".into(), json!(value));
        }
        if !fields.allowed_push_users.is_empty() {
            body.insert(
                "allowed_push_user_ids".into(),
                json!(fields.allowed_push_users),
            );
        }
    } else {
        body.insert("pattern".into(), json!(pattern));
        if !fields.allowed_users.is_empty() {
            body.insert("allowed_user_ids".into(), json!(fields.allowed_users));
        }
    }
    Ok(Value::Object(body))
}

fn build_edit_body(kind: &str, fields: &RulesetRuleFields) -> Result<Value, AppError> {
    validate_fields_for_kind(kind, fields)?;
    let mut body = Map::new();
    if kind == "branch" {
        if let Some(value) = bool_flag(fields.require_pr, fields.no_require_pr) {
            body.insert("require_pr".into(), json!(value));
        }
        if let Some(value) = bool_flag(fields.require_status_check, fields.no_require_status_check)
        {
            body.insert("require_status_check".into(), json!(value));
        }
        if !fields.required_status_checks.is_empty() {
            validate_checks(&fields.required_status_checks)?;
            body.insert(
                "required_status_checks".into(),
                json!(fields.required_status_checks),
            );
        } else if fields.clear_required_status_checks {
            body.insert("required_status_checks".into(), json!([]));
        }
        if let Some(value) = bool_flag(fields.require_approval, fields.no_require_approval) {
            body.insert("require_approval".into(), json!(value));
        }
        if let Some(count) = fields.required_approvals {
            body.insert("required_approvals".into(), json!(count));
        }
        if let Some(value) = bool_flag(fields.allow_force_push, fields.no_allow_force_push) {
            body.insert("allow_force_push".into(), json!(value));
        }
        if let Some(value) = bool_flag(
            fields.require_signed_commits,
            fields.no_require_signed_commits,
        ) {
            body.insert("require_signed_commits".into(), json!(value));
        }
        if !fields.allowed_push_users.is_empty() {
            body.insert(
                "allowed_push_user_ids".into(),
                json!(fields.allowed_push_users),
            );
        } else if fields.clear_allowed_push_users {
            body.insert("allowed_push_user_ids".into(), json!([]));
        }
    } else if !fields.allowed_users.is_empty() {
        body.insert("allowed_user_ids".into(), json!(fields.allowed_users));
    } else if fields.clear_allowed_users {
        body.insert("allowed_user_ids".into(), json!([]));
    }
    if body.is_empty() {
        return Err(AppError::Usage(
            "provide at least one field to change".into(),
        ));
    }
    Ok(Value::Object(body))
}

async fn create(
    ctx: &CommandContext,
    cli: &Cli,
    scope: &RuleScope,
    kind: &str,
    pattern: &str,
    fields: &RulesetRuleFields,
) -> Result<(), AppError> {
    let body = build_create_body(kind, pattern, fields)?;
    let path = scope.path(kind)?;
    let created: Value = ctx
        .client
        .send(Method::POST, &path, Some(&body))
        .await
        .map_err(|error| scope.api_error(error))?;
    let created = scope.annotate(created, kind);
    if cli.structured() {
        show(cli, &created);
        return Ok(());
    }
    output::line!(
        "Created {} protection rule {} ('{}').",
        kind,
        created["id"],
        output::sanitize(rule_pattern(&created, kind))
    );
    Ok(())
}

async fn edit(
    ctx: &CommandContext,
    cli: &Cli,
    scope: &RuleScope,
    id: i64,
    kind: &str,
    fields: &RulesetRuleFields,
    yes: bool,
) -> Result<(), AppError> {
    let body = build_edit_body(kind, fields)?;
    let rules = fetch_rules(ctx, scope, kind).await?;
    let existing = rules
        .iter()
        .find(|rule| rule["id"].as_i64() == Some(id))
        .ok_or_else(|| scope.missing_rule(kind, id))?;
    let pattern = rule_pattern(existing, kind).to_string();
    if !yes
        && !confirm(&format!(
            "Update {kind} protection rule {id} ('{}')?",
            output::sanitize(&pattern)
        ))?
    {
        output::line!("Aborted.");
        return Ok(());
    }
    let path = format!("{}/{}", scope.path(kind)?, id);
    let updated: Value = ctx
        .client
        .send(Method::PATCH, &path, Some(&body))
        .await
        .map_err(|error| scope.api_error(error))?;
    let mut updated = scope.annotate(updated, kind);
    if let Some(object) = updated.as_object_mut() {
        object.insert("concurrency".into(), json!("unchecked_last_write_wins"));
    }
    if cli.structured() {
        show(cli, &updated);
    } else {
        output::line!(
            "Updated {} protection rule {} ('{}').",
            kind,
            id,
            output::sanitize(rule_pattern(&updated, kind))
        );
        eprintln!(
            "note: the server has no version precondition for protection rules; concurrent edits are last-write-wins."
        );
    }
    Ok(())
}

async fn delete(
    ctx: &CommandContext,
    cli: &Cli,
    scope: &RuleScope,
    id: i64,
    kind: &str,
    yes: bool,
) -> Result<(), AppError> {
    let rules = fetch_rules(ctx, scope, kind).await?;
    let existing = rules
        .iter()
        .find(|rule| rule["id"].as_i64() == Some(id))
        .ok_or_else(|| scope.missing_rule(kind, id))?;
    let pattern = rule_pattern(existing, kind).to_string();
    if !yes
        && !confirm(&format!(
            "Delete {kind} protection rule {id} ('{}')?",
            output::sanitize(&pattern)
        ))?
    {
        output::line!("Aborted.");
        return Ok(());
    }
    let path = format!("{}/{}", scope.path(kind)?, id);
    ctx.client
        .raw(Method::DELETE, &path, None)
        .await
        .map_err(|error| scope.api_error(error))?;
    if cli.structured() {
        let result = json!({"kind": kind, "id": id, "deleted": true});
        let result = match scope {
            RuleScope::Repository(_) => result,
            _ => scope.annotate(result, kind),
        };
        show(cli, &result);
    } else {
        output::line!(
            "Deleted {} protection rule {} ('{}').",
            kind,
            id,
            output::sanitize(&pattern)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_fields() -> RulesetRuleFields {
        RulesetRuleFields {
            require_pr: false,
            no_require_pr: false,
            require_status_check: false,
            no_require_status_check: false,
            require_approval: false,
            no_require_approval: false,
            allow_force_push: false,
            no_allow_force_push: false,
            require_signed_commits: false,
            no_require_signed_commits: false,
            required_status_checks: Vec::new(),
            clear_required_status_checks: false,
            required_approvals: None,
            allowed_push_users: Vec::new(),
            clear_allowed_push_users: false,
            allowed_users: Vec::new(),
            clear_allowed_users: false,
        }
    }

    #[test]
    fn edit_body_contains_only_the_fields_given() {
        let mut fields = empty_fields();
        fields.no_require_pr = true;
        let body = build_edit_body("branch", &fields).unwrap();
        assert_eq!(body, json!({"require_pr": false}));

        let mut fields = empty_fields();
        fields.clear_required_status_checks = true;
        fields.allowed_push_users = vec![4, 7];
        let body = build_edit_body("branch", &fields).unwrap();
        assert_eq!(
            body,
            json!({"required_status_checks": [], "allowed_push_user_ids": [4, 7]})
        );

        assert!(build_edit_body("branch", &empty_fields()).is_err());
        assert!(build_edit_body("tag", &empty_fields()).is_err());

        let mut tag = empty_fields();
        tag.clear_allowed_users = true;
        assert_eq!(
            build_edit_body("tag", &tag).unwrap(),
            json!({"allowed_user_ids": []})
        );
    }

    #[test]
    fn kind_specific_options_and_patterns_are_validated() {
        let mut tag_with_branch = empty_fields();
        tag_with_branch.require_pr = true;
        assert!(build_create_body("tag", "v*", &tag_with_branch).is_err());

        let mut branch_with_tag = empty_fields();
        branch_with_tag.allowed_users = vec![3];
        assert!(build_create_body("branch", "main", &branch_with_tag).is_err());

        let fields = empty_fields();
        assert!(build_create_body("tag", "refs/tags/v*", &fields).is_err());
        assert!(build_create_body("tag", "bad pattern", &fields).is_err());
        assert!(build_create_body("tag", "v..1", &fields).is_err());
        assert_eq!(
            build_create_body("tag", " v* ", &fields).unwrap(),
            json!({"pattern": "v*"})
        );
        assert_eq!(
            build_create_body("branch", "release/*", &fields).unwrap(),
            json!({"branch_name": "release/*"})
        );
    }
}
