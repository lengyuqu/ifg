//! `ifg repo …` (design doc §4.2): list, view, create, clone.
//! `--ssh` and credential injection land with `auth git-credential` in M3.

#[path = "repo_local.rs"]
mod local;

use serde_json::Value;

use super::{bootstrap, repo_content, repo_publish, CommandContext};
use crate::cli::{Cli, RepoCollaboratorsCommand, RepoCommand, RepoTemplateCommand};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

const DEFAULT_LIMIT: u64 = 30;

pub async fn run(command: &RepoCommand, cli: &Cli) -> Result<(), AppError> {
    if let RepoCommand::SetDefault {
        target,
        view,
        unset,
    } = command
    {
        return set_default(cli, target.as_deref(), *view, *unset);
    }
    let ctx = bootstrap(cli)?;
    match command {
        RepoCommand::SetDefault { .. } => unreachable!(),
        RepoCommand::Sync {
            source,
            branch,
            fork,
        } => {
            if *fork {
                fork_sync(&ctx, cli, branch.as_deref()).await
            } else {
                if cli.structured() {
                    return Err(AppError::Usage(
                        "--json/--template need `repo sync --fork`; local sync prints plain status"
                            .into(),
                    ));
                }
                sync(&ctx, cli, source.as_deref(), branch.as_deref())
            }
        }
        RepoCommand::Collaborators { command } => {
            let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
            collaborators(&ctx, cli, &repo, command).await
        }
        RepoCommand::List {
            owner,
            limit,
            visibility,
            archived,
            no_archived,
            language,
            fork,
            topic,
        } => {
            list(
                &ctx,
                cli,
                owner.clone(),
                *limit,
                visibility.as_deref(),
                if *no_archived { Some(false) } else { *archived },
                language.as_deref(),
                *fork,
                topic.as_deref(),
            )
            .await
        }
        RepoCommand::ReadDir { path, git_ref } => {
            repo_content::read_dir(&ctx, cli, path.as_deref(), git_ref.as_deref()).await
        }
        RepoCommand::ReadFile {
            path,
            git_ref,
            output: out_file,
            clobber,
        } => {
            repo_content::read_file(
                &ctx,
                cli,
                path,
                git_ref.as_deref(),
                out_file.as_deref(),
                *clobber,
            )
            .await
        }
        RepoCommand::Gitignore { command } => {
            repo_content::template_view(&ctx, cli, "gitignores", command).await
        }
        RepoCommand::License { command } => {
            repo_content::template_view(&ctx, cli, "licenses", command).await
        }
        RepoCommand::View {
            target,
            branch,
            web,
        } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            if let Some(branch) = branch {
                return repo_content::view_branch(&ctx, cli, &repo, branch, *web).await;
            }
            if *web {
                return crate::web::open(&crate::web::repo_url(&ctx.host.url, &repo));
            }
            view(&ctx, cli, &repo).await
        }
        RepoCommand::Edit {
            target,
            description,
            clear_description,
            homepage,
            clear_homepage,
            visibility,
            default_branch,
            expected_version,
            add_topic,
            remove_topic,
            enable_issues,
            enable_wiki,
            merge_policy,
        } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            let homepage = match (homepage.as_deref(), clear_homepage) {
                (Some(""), _) | (_, true) => Some(Value::Null),
                (Some(site), _) => Some(Value::String(validate_homepage(site)?.to_owned())),
                _ => None,
            };
            let topic_changes = !add_topic.is_empty() || !remove_topic.is_empty();
            let feature_changes = enable_issues.is_some() || enable_wiki.is_some();
            let policy = serde_json::json!({
                "default_merge_method": merge_policy.default_merge_method,
                "allow_merge": merge_policy.allow_merge,
                "allow_squash": merge_policy.allow_squash,
                "allow_rebase": merge_policy.allow_rebase,
                "delete_branch_on_merge": merge_policy.delete_branch_on_merge,
            });
            let mut policy = policy.as_object().cloned().expect("policy is an object");
            policy.retain(|_, value| !value.is_null());
            let policy_changes = !policy.is_empty();
            if merge_policy.expected_merge_policy_version.is_some() && !policy_changes {
                return Err(AppError::Usage(
                    "--expected-merge-policy-version requires a merge policy change".into(),
                ));
            }
            if description.is_none()
                && !clear_description
                && homepage.is_none()
                && visibility.is_none()
                && default_branch.is_none()
                && !topic_changes
                && !policy_changes
                && !feature_changes
            {
                return Err(AppError::Usage(
                    "provide at least one setting to change".into(),
                ));
            }
            let topic_update = if topic_changes {
                Some(plan_topic_changes(add_topic, remove_topic)?)
            } else {
                None
            };
            let repos = ctx.client.repos();
            let fetched = if expected_version.is_none()
                || topic_changes
                || policy_changes
                || homepage.is_some()
                || feature_changes
            {
                Some(repos.get(&repo.owner, &repo.name).await?)
            } else {
                None
            };
            if homepage.is_some()
                && !fetched
                    .as_ref()
                    .is_some_and(|repo| repo.supports_repo_homepage)
            {
                return Err(AppError::Other(
                    "server does not advertise homepage settings; upgrade IronForge before using --homepage".into(),
                ));
            }
            if let Some(current) = &fetched {
                for (flag, required, supported) in [
                    (
                        "--enable-issues",
                        enable_issues.is_some(),
                        current.issues_enabled.is_some(),
                    ),
                    (
                        "--enable-wiki",
                        enable_wiki.is_some(),
                        current.wiki_enabled.is_some(),
                    ),
                ] {
                    if required && !supported {
                        return Err(AppError::Other(format!(
                            "server does not advertise support for {flag}; upgrade IronForge before editing repository features"
                        )));
                    }
                }
            }
            let feature_version = if feature_changes {
                Some(fetched.as_ref().and_then(|repo| repo.feature_settings_version)
                    .ok_or_else(|| AppError::Other(
                        "server does not expose a version for repository features; upgrade IronForge".into(),
                    ))?)
            } else {
                None
            };
            let version = match expected_version {
                Some(v) => v.clone(),
                None => fetched
                    .as_ref()
                    .and_then(|repo| repo.settings_version.clone())
                    .ok_or_else(|| {
                        AppError::Other(
                            "server does not expose a repository settings version".into(),
                        )
                    })?,
            };
            let mut body = serde_json::json!({"expected_version": version});
            if let Some(site) = homepage.as_ref() {
                body["site"] = site.clone();
            }
            if *clear_description {
                body["description"] = Value::Null;
            }
            if let Some(description) = description {
                body["description"] = serde_json::json!(description);
            }
            if let Some(visibility) = visibility {
                body["is_private"] = serde_json::json!(visibility == "private");
            }
            if let Some(version) = feature_version {
                body["expected_feature_settings_version"] = serde_json::json!(version);
            }
            if let Some(enabled) = enable_issues {
                body["issues_enabled"] = serde_json::json!(enabled);
            }
            if let Some(enabled) = enable_wiki {
                body["wiki_enabled"] = serde_json::json!(enabled);
            }
            if let Some(branch) = default_branch {
                body["default_branch"] = serde_json::json!(branch);
            }
            if let Some((add, remove)) = topic_update {
                let current = fetched
                    .as_ref()
                    .and_then(|repo| repo.topics.clone())
                    .unwrap_or_default();
                let topics = apply_topic_changes(current, &add, &remove);
                if topics.len() > 20 {
                    return Err(AppError::Usage(
                        "a repository may have at most 20 topics".into(),
                    ));
                }
                body["topics"] = serde_json::json!(topics);
            }
            if policy_changes {
                let current = fetched
                    .as_ref()
                    .filter(|repo| repo.supports_repo_merge_policy)
                    .and_then(|repo| repo.merge_policy.as_ref())
                    .ok_or_else(|| {
                        AppError::Other(
                            "server does not advertise repository merge policy support; upgrade IronForge before editing it".into(),
                        )
                    })?;
                body["expected_merge_policy_version"] = serde_json::json!(merge_policy
                    .expected_merge_policy_version
                    .unwrap_or(current.version));
                body["merge_policy"] = Value::Object(policy);
            }
            let updated = repos
                .update_settings(&repo.owner, &repo.name, &body)
                .await?;
            verify_homepage(&updated, homepage.as_ref().map(Value::as_str))?;
            for (field, expected) in [
                ("issues_enabled", *enable_issues),
                ("wiki_enabled", *enable_wiki),
            ] {
                if let Some(expected) = expected {
                    if updated[field].as_bool() != Some(expected) {
                        return Err(AppError::Other(format!(
                            "repository update did not confirm {field}={expected}; run `ifg repo view --json` to check the current settings"
                        )));
                    }
                }
            }
            if cli.structured() {
                super::show(cli, &updated);
            } else {
                output::line!("Updated repository settings for {repo}.");
            }
            Ok(())
        }
        RepoCommand::Create {
            name,
            description,
            homepage,
            private,
            org,
            init,
            default_branch,
            template_repo,
            readme,
            license,
            gitignore,
            source,
            push,
            remote,
            clone,
        } => {
            let args = CreateArgs {
                name: name.clone(),
                description: description.clone(),
                homepage: homepage.clone(),
                private: *private,
                org: org.clone(),
                init: *init,
                default_branch: default_branch.clone(),
                template: template_repo.clone(),
                readme: readme.clone(),
                license: license.clone(),
                gitignore: gitignore.clone(),
                source: source.clone(),
                push: *push,
                remote: remote.clone(),
                clone: *clone,
            };
            create(&ctx, cli, &args).await
        }
        RepoCommand::Fork {
            target,
            org,
            remote,
            fork_name,
            default_branch_only,
            clone,
            remote_name,
        } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            local::fork(
                &ctx,
                cli,
                &repo,
                local::ForkArgs {
                    org: org.as_deref(),
                    remote: remote.as_deref().or(remote_name.as_deref()),
                    name: fork_name.as_deref(),
                    default_branch_only: *default_branch_only,
                    clone: *clone,
                },
            )
            .await
        }
        RepoCommand::Star { target } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            super::repo_ops::star(&ctx, cli, &repo).await
        }
        RepoCommand::Unstar { target } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            super::repo_ops::unstar(&ctx, cli, &repo).await
        }
        RepoCommand::Watch { target, state } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            super::repo_ops::watch(&ctx, cli, &repo, state).await
        }
        RepoCommand::Unwatch { target } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            super::repo_ops::unwatch(&ctx, cli, &repo).await
        }
        RepoCommand::Stargazers { target, limit } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            super::repo_ops::stargazers(&ctx, cli, &repo, *limit).await
        }
        RepoCommand::Watchers { target, limit } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            super::repo_ops::watchers(&ctx, cli, &repo, *limit).await
        }
        RepoCommand::Transfer { new_owner, yes } => {
            super::repo_ops::transfer(&ctx, cli, new_owner, *yes).await
        }
        RepoCommand::Mirror { command } => super::repo_ops::mirror(&ctx, cli, command).await,
        RepoCommand::PushMirror { command } => {
            super::repo_ops::push_mirror(&ctx, cli, command).await
        }
        RepoCommand::Autolink { command } => super::repo_ops::autolink(&ctx, cli, command).await,
        RepoCommand::Import { command } => super::imports::run(&ctx, command, cli).await,
        RepoCommand::Clone {
            target,
            dir,
            ssh,
            depth,
            branch,
            single_branch,
            no_checkout,
            no_tags,
            origin,
            no_upstream,
            upstream_remote_name,
        } => {
            local::clone(
                &ctx,
                target,
                dir.as_deref(),
                local::CloneArgs {
                    ssh: *ssh,
                    depth: *depth,
                    branch: branch.as_deref(),
                    single_branch: *single_branch,
                    no_checkout: *no_checkout,
                    no_tags: *no_tags,
                    origin: origin.as_deref(),
                    no_upstream: *no_upstream,
                    upstream_name: upstream_remote_name.as_deref(),
                },
            )
            .await
        }
        RepoCommand::Delete { target, yes } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            delete(&ctx, &repo, *yes).await
        }
        RepoCommand::Rename {
            new_name,
            expected_version,
            yes,
        } => rename(&ctx, cli, new_name, expected_version.as_deref(), *yes).await,
        RepoCommand::Archive { target, yes } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            set_archived(&ctx, cli, &repo, true, *yes).await
        }
        RepoCommand::Unarchive { target, yes } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            set_archived(&ctx, cli, &repo, false, *yes).await
        }
        RepoCommand::Template { command } => template(&ctx, cli, command).await,
        RepoCommand::DeployKey { command } => {
            let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
            super::deploy_key::run(&ctx, cli, &repo, command).await
        }
    }
}

/// A 404/405 with no JSON error code means the route is absent on this
/// server (an older IronForge), not a missing resource. Say so plainly.
pub(crate) fn capability_hint(error: ifg_client::Error, capability: &str) -> AppError {
    let unsupported = |capability: &str| {
        AppError::Other(format!(
            "server does not support {capability}; it is older than this ifg — upgrade IronForge"
        ))
    };
    match &error {
        ifg_client::Error::Api {
            status: 404 | 405,
            code: None,
            ..
        } => unsupported(capability),
        // Older servers without the API route answer with the SPA HTML page
        // (often HTTP 200), so JSON decoding fails instead of a 404 error.
        ifg_client::Error::Decode { body_snippet, .. } => {
            let lower = body_snippet.to_ascii_lowercase();
            if lower.trim_start().starts_with("<!doctype") || lower.contains("<html") {
                unsupported(capability)
            } else {
                AppError::Client(error)
            }
        }
        _ => AppError::Client(error),
    }
}

async fn collaborators(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    command: &RepoCollaboratorsCommand,
) -> Result<(), AppError> {
    let repos = ctx.client.repos();
    match command {
        RepoCollaboratorsCommand::List => {
            if cli.structured() {
                let value = repos.collaborators_raw(&repo.owner, &repo.name).await?;
                if let Some(template) = &cli.template {
                    let items = value
                        .as_array()
                        .ok_or_else(|| AppError::Other("invalid collaborator list".into()))?;
                    output::print_template(items, template);
                } else {
                    output::print_json(&value);
                }
            } else {
                let members = repos.collaborators(&repo.owner, &repo.name).await?;
                let rows: Vec<Vec<String>> = members
                    .iter()
                    .map(|m| {
                        vec![
                            m.user_id.to_string(),
                            m.id.to_string(),
                            m.permission.clone(),
                        ]
                    })
                    .collect();
                if rows.is_empty() {
                    output::line!("No direct collaborators in {repo}.");
                } else {
                    output::print_table(&["USER ID", "RECORD ID", "PERMISSION"], &rows);
                }
            }
        }
        RepoCollaboratorsCommand::Add {
            username,
            permission,
        } => {
            let value = repos
                .add_collaborator(&repo.owner, &repo.name, username, permission)
                .await?;
            show_collaborator(cli, &value);
        }
        RepoCollaboratorsCommand::Set {
            username,
            permission,
        } => {
            let user = ctx.client.users().get(username).await?;
            let members = repos.collaborators(&repo.owner, &repo.name).await?;
            let member = members
                .iter()
                .find(|m| m.user_id == user.id)
                .ok_or_else(|| {
                    AppError::NotFound(format!("{username} is not a direct collaborator in {repo}"))
                })?;
            let value = repos
                .update_collaborator(&repo.owner, &repo.name, member.id, permission)
                .await?;
            show_collaborator(cli, &value);
        }
        RepoCollaboratorsCommand::Remove { username, yes } => {
            let user = ctx.client.users().get(username).await?;
            let members = repos.collaborators(&repo.owner, &repo.name).await?;
            if !members.iter().any(|m| m.user_id == user.id) {
                return Err(AppError::NotFound(format!(
                    "{username} is not a direct collaborator in {repo}"
                )));
            }
            if !*yes && !super::confirm(&format!("Remove {username} from {repo}?"))? {
                output::line!("Aborted.");
                return Ok(());
            }
            repos
                .remove_collaborator(&repo.owner, &repo.name, user.id)
                .await?;
            if cli.structured() {
                show_collaborator(
                    cli,
                    &serde_json::json!({"username":username,"user_id":user.id,"removed":true}),
                );
            } else {
                output::line!("Removed {username} from {repo}.");
            }
        }
    }
    Ok(())
}

fn show_collaborator(cli: &Cli, value: &Value) {
    if let Some(template) = &cli.template {
        output::print_template(std::slice::from_ref(value), template);
    } else {
        output::print_json(value);
    }
}

/// `repo create` flags, bundled to keep the handler signature sane.
#[derive(Debug, Clone)]
struct CreateArgs {
    name: String,
    description: Option<String>,
    homepage: Option<String>,
    private: bool,
    org: Option<String>,
    init: bool,
    default_branch: Option<String>,
    template: Option<String>,
    readme: Option<String>,
    license: Option<String>,
    gitignore: Vec<String>,
    source: Option<String>,
    push: bool,
    remote: Option<String>,
    clone: bool,
}

pub(crate) fn resolve_target(
    cli: &Cli,
    ctx: &CommandContext,
    arg: Option<String>,
) -> Result<crate::context::RepoContext, AppError> {
    resolve_repo(arg.as_deref().or(cli.repo.as_deref()), &ctx.host)
}

/// The login name cached for the current host, when `auth login` stored one.
fn cached_user(ctx: &CommandContext) -> Option<String> {
    let key = crate::config::host_key_for_url(&ctx.host.url).or_else(|| ctx.host.name.clone());
    key.as_deref()
        .and_then(|key| ctx.config.hosts.get(key))
        .filter(|entry| crate::config::same_base_url(&entry.url, &ctx.host.url))
        .and_then(|entry| entry.user.clone())
}

/// A cached username is tied to the stored credential, not an overriding PAT.
pub(crate) async fn account_name(ctx: &CommandContext) -> Result<String, AppError> {
    if crate::context::env_pat().is_none() {
        if let Some(user) = cached_user(ctx) {
            return Ok(user);
        }
    }
    Ok(ctx.client.users().me().await?.username)
}

#[allow(clippy::too_many_arguments)]
async fn list(
    ctx: &CommandContext,
    cli: &Cli,
    owner: Option<String>,
    limit: Option<u64>,
    visibility_filter: Option<&str>,
    archived: Option<bool>,
    language: Option<&str>,
    fork: Option<bool>,
    topic: Option<&str>,
) -> Result<(), AppError> {
    let owner = match owner {
        Some(owner) => owner,
        None => account_name(ctx).await.inspect_err(|_| {
            eprintln!("ifg: pass an explicit owner with `ifg repo list OWNER` if the token cannot read /users/me");
        })?,
    };

    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if let Some(topic) = topic {
        if topic.trim().is_empty() || topic.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(AppError::Usage(
                "provide a non-empty topic without whitespace".into(),
            ));
        }
    }
    let language = language.map(str::trim);
    if language.is_some_and(|language| {
        language.is_empty() || language.len() > 64 || language.chars().any(char::is_control)
    }) {
        return Err(AppError::Usage(
            "provide a non-empty language without control characters".into(),
        ));
    }
    let filter = ifg_client::RepoListFilter {
        visibility: visibility_filter.map(str::to_string),
        archived,
        fork,
        topic: topic.map(str::to_string),
        language: language.map(str::to_string),
    };
    let repos: Vec<ifg_client::Repo> = if filter.is_empty() {
        if cli.structured() {
            let items: Vec<Value> = ctx
                .client
                .repos()
                .list_raw(&owner)
                .limit(limit)
                .collect()
                .await?;
            match &cli.template {
                Some(template) => output::print_template(&items, template),
                None => output::print_json(&Value::Array(items)),
            }
            return Ok(());
        }
        ctx.client
            .repos()
            .list(&owner)
            .limit(limit)
            .collect()
            .await?
    } else if cli.structured() {
        let items = ctx
            .client
            .repos()
            .list_filtered_raw(&owner, &filter, limit)
            .await?;
        match &cli.template {
            Some(template) => output::print_template(&items, template),
            None => output::print_json(&Value::Array(items)),
        }
        return Ok(());
    } else {
        ctx.client
            .repos()
            .list_filtered(&owner, &filter, limit)
            .await?
    };
    let rows: Vec<Vec<String>> = repos
        .iter()
        .map(|repo| {
            vec![
                repo.name.clone(),
                visibility(repo.is_private),
                repo.default_branch.clone(),
                repo.stars_count.to_string(),
                if repo.archived {
                    "yes".into()
                } else {
                    "no".into()
                },
                shorten(repo.description.as_deref(), 48),
                short_date(repo.updated_at.as_deref()),
            ]
        })
        .collect();
    if rows.is_empty() {
        output::line!("No repositories for {owner}.");
        return Ok(());
    }
    output::print_table(
        &[
            "NAME",
            "VISIBILITY",
            "BRANCH",
            "STARS",
            "ARCHIVED",
            "DESCRIPTION",
            "UPDATED",
        ],
        &rows,
    );
    Ok(())
}

async fn view(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &crate::context::RepoContext,
) -> Result<(), AppError> {
    if cli.structured() {
        let value = ctx.client.repos().get_raw(&repo.owner, &repo.name).await?;
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let info = ctx.client.repos().get(&repo.owner, &repo.name).await?;
    let mut rows = vec![
        row("name", info.name.clone()),
        row("owner/repo", repo.to_string()),
        row("description", info.description.clone().unwrap_or_default()),
        row("visibility", visibility(info.is_private)),
        row(
            "archived",
            if info.archived { "yes" } else { "no" }.to_string(),
        ),
        row("default branch", info.default_branch.clone()),
        row("stars", info.stars_count.to_string()),
        row("forks", info.forks_count.to_string()),
        row("created", short_date(info.created_at.as_deref())),
        row("updated", short_date(info.updated_at.as_deref())),
    ];
    if let Some(site) = &info.site {
        rows.push(row("homepage", output::sanitize(site)));
    }
    for (feature, enabled) in [("issues", info.issues_enabled), ("wiki", info.wiki_enabled)] {
        if let Some(enabled) = enabled {
            rows.push(row(
                feature,
                if enabled { "enabled" } else { "disabled" }.into(),
            ));
        }
    }
    if let Some(policy) = info.merge_policy {
        let allowed = [
            (policy.allow_merge, "merge"),
            (policy.allow_squash, "squash"),
            (policy.allow_rebase, "rebase"),
        ]
        .into_iter()
        .filter_map(|(enabled, method)| enabled.then_some(method))
        .collect::<Vec<_>>()
        .join(", ");
        rows.extend([
            row(
                "default merge method",
                output::sanitize(&policy.default_merge_method),
            ),
            row("allowed merge methods", allowed),
            row(
                "delete branch on merge",
                policy.delete_branch_on_merge.to_string(),
            ),
        ]);
    }
    output::print_table(&["FIELD", "VALUE"], &rows);
    Ok(())
}

fn validate_homepage(raw: &str) -> Result<&str, AppError> {
    let valid = raw.len() <= 2048
        && !raw.chars().any(|c| c.is_control() || c.is_whitespace())
        && (raw.starts_with("http://") || raw.starts_with("https://"))
        && url::Url::parse(raw).is_ok_and(|url| {
            url.host_str().is_some() && url.username().is_empty() && url.password().is_none()
        });
    if valid {
        Ok(raw)
    } else {
        Err(AppError::Usage(
            "--homepage must be an absolute HTTP(S) URL without credentials".into(),
        ))
    }
}

/// Compare the persisted value returned by the write with the requested value.
fn verify_homepage(repo: &Value, expected: Option<Option<&str>>) -> Result<(), AppError> {
    if let Some(expected) = expected {
        let actual = repo.get("site");
        let matched = match expected {
            Some(site) => actual.and_then(Value::as_str) == Some(site),
            None => actual == Some(&Value::Null),
        };
        if !matched {
            return Err(AppError::Other(
                "repository write completed, but the returned homepage did not match; check repo view before retrying".into(),
            ));
        }
    }
    Ok(())
}

async fn create(ctx: &CommandContext, cli: &Cli, args: &CreateArgs) -> Result<(), AppError> {
    let CreateArgs {
        name,
        description,
        homepage,
        private,
        org,
        init,
        default_branch,
        template,
        readme,
        license,
        gitignore,
        source,
        push,
        remote,
        clone,
    } = args.clone();
    let site = homepage.as_deref().map(validate_homepage).transpose()?;
    if site.is_some() && ctx.client.health().await?["supports_repo_homepage"] != true {
        return Err(AppError::Other(
            "server does not advertise homepage creation; upgrade IronForge before using --homepage".into(),
        ));
    }
    let publish = repo_publish::PublishRequest {
        source: source.clone(),
        push,
        remote: remote.clone(),
        clone,
    };
    let publish_plan = if publish.active() {
        let seeds_files = init || readme.is_some() || license.is_some() || !gitignore.is_empty();
        if seeds_files || template.is_some() {
            return Err(AppError::Usage(
                "--source cannot be combined with --init, template file options or --template-repo; the new repository must start empty for publishing"
                    .into(),
            ));
        }
        Some(publish.prepare(&name)?)
    } else {
        None
    };
    let publish_owner = if publish_plan.is_some() {
        match display_owner(ctx, org.as_deref()).await {
            Owner::Known(owner) => Some(owner),
            Owner::Unknown => {
                return Err(AppError::Other(
                    "cannot determine the repository owner for the remote URL (GET /users/me failed); pass --org or use a token with the user scope"
                        .into(),
                ))
            }
        }
    } else {
        None
    };
    // A template is named OWNER/NAME; resolve its numeric id for the create
    // body. The server enforces that it is marked as a template and readable.
    let template_repo_id = match &template {
        Some(target) => {
            let template = resolve_repo(Some(target), &ctx.host)?;
            Some(
                ctx.client
                    .repos()
                    .get(&template.owner, &template.name)
                    .await?
                    .id,
            )
        }
        None => None,
    };
    let gitignores = if gitignore.is_empty() {
        None
    } else {
        Some(gitignore.join(","))
    };
    // Supplying any auto-init file option implies initialization.
    let auto_init = init || readme.is_some() || license.is_some() || gitignores.is_some();
    // A personal repository belongs to the account, not to the host: the old
    // fallback printed `Created forge.example.com/demo` and a remote URL under
    // `/git/forge.example.com/`, which does not exist.
    let publish_branch = publish_plan
        .as_ref()
        .and_then(|plan| plan.source_branch.clone());
    let options = ifg_client::CreateRepoOptions {
        name: name.to_string(),
        description,
        site: site.map(str::to_owned),
        is_private: Some(private),
        org: org.clone(),
        auto_init: Some(auto_init),
        default_branch: default_branch.or(publish_branch),
        gitignores,
        license,
        readme,
        template_repo_id,
        ..Default::default()
    };
    if let Some(plan) = publish_plan {
        let value = ctx.client.repos().create_raw(&options).await?;
        verify_homepage(&value, site.map(Some))?;
        let owner = publish_owner.ok_or_else(|| {
            AppError::Other("repository owner could not be determined for publishing".into())
        })?;
        let outcome = repo_publish::execute(ctx, &plan, value, &owner, &name);
        if cli.structured() {
            super::show(cli, &outcome.report);
        } else {
            for line in &outcome.human {
                output::line!("{}", line);
            }
        }
        if let Some(failed) = outcome.failed_step {
            return Err(AppError::Other(outcome.failure_message.unwrap_or_else(
                || format!("repository was created, but {failed} failed"),
            )));
        }
        return Ok(());
    }
    if cli.structured() {
        let value = ctx.client.repos().create_raw(&options).await?;
        verify_homepage(&value, site.map(Some))?;
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let repo = ctx.client.repos().create(&options).await?;
    if site.is_some() && repo.site.as_deref() != site {
        return Err(AppError::Other(format!(
            "repository {} was created, but its returned homepage did not match; check repo view before retrying",
            output::sanitize(&repo.name)
        )));
    }
    // The owner name is display-only. Resolving it must never gate the create:
    // a token with `repo` but not `user` scope is enough to create a
    // repository, and `/users/me` would answer 403.
    match display_owner(ctx, org.as_deref()).await {
        Owner::Known(owner) => {
            output::line!("Created {owner}/{} ({})", repo.name, ctx.host.url);
            if !auto_init && template_repo_id.is_none() {
                output::line!(
                    "Empty repository. Push an existing project with:
  git remote add origin {}/git/{owner}/{name}.git
  git push -u origin {}",
                    ctx.host.url,
                    repo.default_branch
                );
            }
        }
        Owner::Unknown => {
            // Never invent a name or print a remote URL under the host name.
            output::line!("Created {} ({})", repo.name, ctx.host.url);
            eprintln!(
                "ifg: note: could not read the account name (GET /users/me failed); \
                 the repository belongs to the token's user"
            );
            if !auto_init && template_repo_id.is_none() {
                output::line!(
                    "Empty repository. Push an existing project with (replace OWNER with your account):
  git remote add origin {}/git/OWNER/{name}.git
  git push -u origin {}",
                    ctx.host.url, repo.default_branch
                );
            }
        }
    }
    Ok(())
}

/// Where the display owner for `repo create` came from.
enum Owner {
    Known(String),
    /// The account could not be read; the create already succeeded.
    Unknown,
}

/// The account a personal repository will belong to, for display purposes.
///
/// A PAT from `IRONFORGE_PAT` may belong to a different account than the one
/// cached in `hosts.toml`, so the cache is only trusted when the stored token
/// is what is actually authenticating. Failure to read `/users/me` degrades to
/// [`Owner::Unknown`] instead of failing the command.
async fn display_owner(ctx: &CommandContext, org: Option<&str>) -> Owner {
    if let Some(org) = org {
        return Owner::Known(org.to_string());
    }
    match account_name(ctx).await {
        Ok(username) => Owner::Known(username),
        Err(_) => Owner::Unknown,
    }
}

pub(crate) fn http_clone_url(host: &str, repo: &RepoContext) -> String {
    crate::cmd::repo_publish::clone_url(
        host,
        &ifg_client::path_segment(&repo.owner),
        &ifg_client::path_segment(&repo.name),
    )
}

/// `repo delete`: the server soft-deletes and the name becomes reusable.
async fn delete(ctx: &CommandContext, repo: &RepoContext, yes: bool) -> Result<(), AppError> {
    if !yes
        && !super::confirm(&format!(
            "Delete {repo}? This removes the repository for everyone."
        ))?
    {
        output::line!("Aborted.");
        return Ok(());
    }
    ctx.client.repos().delete(&repo.owner, &repo.name).await?;
    output::line!("Deleted {repo}.");
    Ok(())
}

async fn rename(
    ctx: &CommandContext,
    cli: &Cli,
    new_name: &str,
    expected_version: Option<&str>,
    yes: bool,
) -> Result<(), AppError> {
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    if !yes
        && !super::confirm(&format!(
            "Rename {repo} to {new_name}? Existing clones keep the old URL."
        ))?
    {
        output::line!("Aborted.");
        return Ok(());
    }
    let repos = ctx.client.repos();
    let version = match expected_version {
        Some(version) => version.to_string(),
        None => repos
            .get(&repo.owner, &repo.name)
            .await
            .map_err(|error| capability_hint(error, "repository rename"))?
            .settings_version
            .ok_or_else(|| {
                AppError::Other(
                    "server does not support repository rename: GET returned no settings_version;                      upgrade IronForge or pass --expected-version"
                        .into(),
                )
            })?,
    };
    let updated = repos
        .rename(&repo.owner, &repo.name, new_name, &version)
        .await
        .map_err(|error| capability_hint(error, "repository rename"))?;
    if cli.structured() {
        super::show(cli, &updated);
        return Ok(());
    }
    let new = updated["name"].as_str().unwrap_or(new_name);
    let new = output::sanitize(new);
    output::line!("Renamed {repo} to {}/{new}.", repo.owner);
    let old_url = http_clone_url(&ctx.host.url, &repo);
    let new_repo = RepoContext {
        owner: repo.owner.clone(),
        name: new.clone(),
    };
    let new_url = http_clone_url(&ctx.host.url, &new_repo);
    output::line!("Existing clones still point at the old URL ({old_url}); update them with:");
    output::line!("  git remote set-url origin {new_url}");
    Ok(())
}

async fn set_archived(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    archive: bool,
    yes: bool,
) -> Result<(), AppError> {
    let (action, consequence) = if archive {
        (
            "Archive",
            "The repository becomes read-only until an administrator unarchives it.",
        )
    } else {
        ("Unarchive", "The repository becomes writable again.")
    };
    if !yes && !super::confirm(&format!("{action} {repo}? {consequence}"))? {
        output::line!("Aborted.");
        return Ok(());
    }
    let repos = ctx.client.repos();
    let value = if archive {
        repos
            .archive(&repo.owner, &repo.name)
            .await
            .map_err(|error| capability_hint(error, "repository archiving"))?
    } else {
        repos
            .unarchive(&repo.owner, &repo.name)
            .await
            .map_err(|error| capability_hint(error, "repository unarchiving"))?
    };
    if cli.structured() {
        super::show(cli, &value);
    } else if archive {
        output::line!("Archived {repo}. It is read-only until unarchived.");
    } else {
        output::line!("Unarchived {repo}.");
    }
    Ok(())
}

async fn template(
    ctx: &CommandContext,
    cli: &Cli,
    command: &RepoTemplateCommand,
) -> Result<(), AppError> {
    let repos = ctx.client.repos();
    match command {
        RepoTemplateCommand::List => {
            let value = repos
                .available_templates_raw()
                .await
                .map_err(|error| capability_hint(error, "repository templates"))?;
            if cli.structured() {
                super::show(cli, &value);
                return Ok(());
            }
            let items = value["data"].as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                output::line!("No templates available.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = items
                .iter()
                .map(|item| {
                    vec![
                        item["id"]
                            .as_i64()
                            .map(|id| id.to_string())
                            .unwrap_or_default(),
                        output::sanitize(item["name"].as_str().unwrap_or("")),
                        visibility(item["is_private"].as_bool().unwrap_or(false)),
                        shorten(item["description"].as_str(), 48),
                    ]
                })
                .collect();
            output::print_table(&["ID", "NAME", "VISIBILITY", "DESCRIPTION"], &rows);
        }
        RepoTemplateCommand::Options { kind } => {
            if let Some(kind) = kind {
                let value = repos
                    .template_options_raw(kind)
                    .await
                    .map_err(|error| capability_hint(error, "repository template options"))?;
                if cli.structured() {
                    super::show(cli, &value);
                } else {
                    let items = value["data"].as_array().cloned().unwrap_or_default();
                    print_options(&items);
                }
            } else {
                let mut map = serde_json::Map::new();
                let mut rows: Vec<Vec<String>> = Vec::new();
                for kind_name in ["gitignores", "licenses", "readmes", "labels"] {
                    let value = repos
                        .template_options_raw(kind_name)
                        .await
                        .map_err(|error| capability_hint(error, "repository template options"))?;
                    let data = value["data"].clone();
                    if let Some(items) = data.as_array() {
                        for item in items {
                            rows.push(vec![
                                kind_name.to_string(),
                                output::sanitize(item["key"].as_str().unwrap_or("")),
                                output::sanitize(item["name"].as_str().unwrap_or("")),
                                output::sanitize(item["description"].as_str().unwrap_or("")),
                            ]);
                        }
                    }
                    map.insert(kind_name.to_string(), data);
                }
                let combined = Value::Object(map);
                if cli.structured() {
                    super::show(cli, &combined);
                } else {
                    output::print_table(&["KIND", "KEY", "NAME", "DESCRIPTION"], &rows);
                }
            }
        }
        RepoTemplateCommand::Set {
            target,
            enable,
            disable,
        } => {
            let is_template = match (*enable, *disable) {
                (true, false) => true,
                (false, true) => false,
                _ => {
                    return Err(AppError::Usage(
                        "pass exactly one of --enable or --disable".into(),
                    ))
                }
            };
            let repo = resolve_target(cli, ctx, target.clone())?;
            let value = repos
                .set_template(&repo.owner, &repo.name, is_template)
                .await
                .map_err(|error| capability_hint(error, "repository template management"))?;
            if cli.structured() {
                super::show(cli, &value);
            } else if is_template {
                output::line!("Template enabled for {repo}.");
            } else {
                output::line!("Template disabled for {repo}.");
            }
        }
    }
    Ok(())
}

fn print_options(items: &[Value]) {
    if items.is_empty() {
        output::line!("No template options.");
        return;
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|item| {
            vec![
                output::sanitize(item["key"].as_str().unwrap_or("")),
                output::sanitize(item["name"].as_str().unwrap_or("")),
                output::sanitize(item["description"].as_str().unwrap_or("")),
            ]
        })
        .collect();
    output::print_table(&["KEY", "NAME", "DESCRIPTION"], &rows);
}

async fn fork_sync(ctx: &CommandContext, cli: &Cli, branch: Option<&str>) -> Result<(), AppError> {
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let value = ctx
        .client
        .repos()
        .sync_fork(&repo.owner, &repo.name, branch)
        .await
        .map_err(|error| capability_hint(error, "server-side fork sync"))?;
    if cli.structured() {
        super::show(cli, &value);
        return Ok(());
    }
    let source = value["source_repository"]
        .as_str()
        .map(output::sanitize)
        .unwrap_or_else(|| "(unknown upstream)".into());
    let target = value["target_repository"]
        .as_str()
        .map(output::sanitize)
        .unwrap_or_else(|| repo.to_string());
    let branch = value["branch"]
        .as_str()
        .map(output::sanitize)
        .unwrap_or_else(|| branch.unwrap_or("main").to_string());
    let source_sha = value["source_sha"]
        .as_str()
        .map(output::sanitize)
        .unwrap_or_default();
    match value["status"].as_str().unwrap_or("") {
        "synced" => {
            let previous = value["previous_sha"]
                .as_str()
                .map(output::sanitize)
                .unwrap_or_else(|| "(none)".into());
            output::line!(
                "Synced fork {target} (target) from upstream {source} (source) on branch {branch}: {previous} -> {source_sha}."
            );
        }
        "up_to_date" => output::line!(
            "Fork {target} (target) is up to date with upstream {source} (source) on branch {branch} ({source_sha})."
        ),
        "ahead" => output::line!(
            "Fork {target} (target) is ahead of upstream {source} (source) on branch {branch}; nothing to fast-forward."
        ),
        other => output::line!(
            "Fork {target} (target) vs upstream {source} (source) on branch {branch}: {other}."
        ),
    }
    Ok(())
}

/// Validate the topic names given on the command line before any request.
fn validate_topic_input(raw: &str, flag: &str) -> Result<String, AppError> {
    let topic = raw.trim().to_ascii_lowercase();
    if topic.is_empty() || topic.len() > 50 {
        return Err(AppError::Usage(format!(
            "{flag} topics must be 1-50 characters long"
        )));
    }
    if !topic
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(AppError::Usage(format!(
            "{flag} topics may contain only ASCII letters, digits, '-', '_' or '.'"
        )));
    }
    Ok(topic)
}

fn plan_topic_changes(
    add: &[String],
    remove: &[String],
) -> Result<(Vec<String>, Vec<String>), AppError> {
    let add: Vec<String> = add
        .iter()
        .map(|topic| validate_topic_input(topic, "--add-topic"))
        .collect::<Result<_, _>>()?;
    let remove: Vec<String> = remove
        .iter()
        .map(|topic| validate_topic_input(topic, "--remove-topic"))
        .collect::<Result<_, _>>()?;
    if let Some(conflict) = add.iter().find(|topic| remove.contains(topic)) {
        return Err(AppError::Usage(format!(
            "topic '{conflict}' cannot be added and removed in the same command"
        )));
    }
    Ok((add, remove))
}

fn apply_topic_changes(current: Vec<String>, add: &[String], remove: &[String]) -> Vec<String> {
    let mut topics: Vec<String> = current
        .into_iter()
        .filter(|topic| !remove.iter().any(|r| r.eq_ignore_ascii_case(topic.trim())))
        .collect();
    for topic in add {
        if !topics
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(topic))
        {
            topics.push(topic.clone());
        }
    }
    topics
}

fn visibility(is_private: bool) -> String {
    if is_private {
        "private".into()
    } else {
        "public".into()
    }
}

fn row(field: &str, value: String) -> Vec<String> {
    vec![field.to_string(), value]
}

fn shorten(text: Option<&str>, max: usize) -> String {
    match text {
        None => "—".to_string(),
        Some(text) if text.chars().count() <= max => text.to_string(),
        Some(text) => {
            let cut: String = text.chars().take(max.saturating_sub(1)).collect();
            format!("{cut}…")
        }
    }
}

fn short_date(iso: Option<&str>) -> String {
    crate::output::human_time(iso)
}

fn set_default(cli: &Cli, target: Option<&str>, view: bool, unset: bool) -> Result<(), AppError> {
    if unset {
        return super::pr::git_success(&["config", "--local", "--unset-all", "ifg.repository"]);
    }
    if view || target.or(cli.repo.as_deref()).is_none() {
        let saved = crate::git::default_repo()
            .ok_or_else(|| AppError::NotFound("no default repository in this checkout".into()))?;
        output::line!("{}", output::sanitize(&saved));
        return Ok(());
    }
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(target.or(cli.repo.as_deref()), &ctx.host)?;
    let url = http_clone_url(&ctx.host.url, &repo);
    super::pr::git_success(&["config", "--local", "--replace-all", "ifg.repository", &url])?;
    output::line!("Default repository: {repo}");
    Ok(())
}

fn sync(
    ctx: &CommandContext,
    cli: &Cli,
    source: Option<&str>,
    branch: Option<&str>,
) -> Result<(), AppError> {
    let current = super::pr::current_branch()?;
    if branch.is_some_and(|b| b != current) {
        return Err(AppError::Usage(
            "check out the requested branch before syncing".into(),
        ));
    }
    let target = resolve_repo(source.or(cli.repo.as_deref()), &ctx.host)?;
    let url = http_clone_url(&ctx.host.url, &target);
    let original = crate::git::command()
        .args(["status", "--porcelain"])
        .output()
        .map_err(|e| AppError::Io(e.to_string()))?;
    if !original.status.success() || !original.stdout.is_empty() {
        return Err(AppError::Usage("sync requires a clean working tree".into()));
    }
    super::pr::fetch_ref(ctx, &url, &format!("refs/heads/{current}"))?;
    if super::pr::current_branch()? != current {
        return Err(AppError::Other("branch changed during fetch".into()));
    }
    super::pr::git_success(&["merge", "--ff-only", "FETCH_HEAD"])?;
    output::line!("Synced {current} from {target}");
    Ok(())
}
