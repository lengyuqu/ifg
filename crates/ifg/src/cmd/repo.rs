//! `ifg repo …` (design doc §4.2): list, view, create, clone.
//! `--ssh` and credential injection land with `auth git-credential` in M3.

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
            fork,
            topic,
        } => {
            list(
                &ctx,
                cli,
                owner.clone(),
                *limit,
                visibility.as_deref(),
                *archived,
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
        RepoCommand::View { target, web } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            if *web {
                return crate::web::open(&crate::web::repo_url(&ctx.host.url, &repo));
            }
            view(&ctx, cli, &repo).await
        }
        RepoCommand::Edit {
            target,
            description,
            clear_description,
            visibility,
            default_branch,
            expected_version,
            add_topic,
            remove_topic,
            merge_policy,
        } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            let topic_changes = !add_topic.is_empty() || !remove_topic.is_empty();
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
                && visibility.is_none()
                && default_branch.is_none()
                && !topic_changes
                && !policy_changes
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
            let fetched = if expected_version.is_none() || topic_changes || policy_changes {
                Some(repos.get(&repo.owner, &repo.name).await?)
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
            if *clear_description {
                body["description"] = Value::Null;
            }
            if let Some(description) = description {
                body["description"] = serde_json::json!(description);
            }
            if let Some(visibility) = visibility {
                body["is_private"] = serde_json::json!(visibility == "private");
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
        } => {
            let repo = resolve_target(cli, &ctx, target.clone())?;
            fork(&ctx, cli, &repo, org.as_deref(), remote.as_deref()).await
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
        } => clone(
            &ctx,
            target,
            dir.as_deref(),
            *ssh,
            *depth,
            branch.as_deref(),
            *single_branch,
            *no_checkout,
            *no_tags,
            origin.as_deref(),
        ),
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
    let filter = ifg_client::RepoListFilter {
        visibility: visibility_filter.map(str::to_string),
        archived,
        fork,
        topic: topic.map(str::to_string),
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

async fn create(ctx: &CommandContext, cli: &Cli, args: &CreateArgs) -> Result<(), AppError> {
    let CreateArgs {
        name,
        description,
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
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let repo = ctx.client.repos().create(&options).await?;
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

async fn fork(
    ctx: &CommandContext,
    cli: &Cli,
    source: &RepoContext,
    org: Option<&str>,
    remote: Option<&str>,
) -> Result<(), AppError> {
    if let Some(org) = org {
        if org.trim().is_empty()
            || org.trim() != org
            || org.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(AppError::Usage("provide a valid organization name".into()));
        }
    }
    let remote_account = if let Some(remote) = remote {
        validate_new_remote(remote)?;
        if org.is_none() {
            Some(ctx.client.users().me().await?)
        } else {
            None
        }
    } else {
        None
    };
    let value = match org {
        Some(org) => {
            // Older servers ignore the request body and create a personal
            // fork. Checking org_id after the POST cannot undo that write.
            let capabilities = ctx
                .client
                .repos()
                .get_raw(&source.owner, &source.name)
                .await?;
            if capabilities["supports_org_fork"] != true {
                return Err(AppError::Other(
                    "server does not advertise organization forks; upgrade IronForge before using --org (no fork was requested)".into()
                ));
            }
            ctx.client
                .repos()
                .fork_into(&source.owner, &source.name, org)
                .await?
        }
        None => ctx.client.repos().fork(&source.owner, &source.name).await?,
    };
    let name = value["name"].as_str().ok_or_else(|| {
        AppError::Other("fork was accepted, but its response lacks a name".into())
    })?;
    // An older server ignores the `org` body field and silently forks into the
    // caller's account. Never report that as an organization fork.
    if let Some(org) = org {
        if value["org_id"].as_i64().is_none() {
            return Err(AppError::Other(format!(
                "server did not place the fork in organization '{}' (org_id missing; older IronForge ignores --org); check where the fork landed and delete it if needed",
                output::sanitize(org)
            )));
        }
    }

    if let Some(remote) = remote {
        let target = if let Some(org) = org {
            resolve_repo(Some(&format!("{org}/{name}")), &ctx.host)?
        } else {
            let account = remote_account.ok_or_else(|| {
                AppError::Other("authenticated account was not resolved for the fork".into())
            })?;
            if value["owner_id"].as_i64() != Some(account.id) {
                return Err(AppError::Other(
                    "fork was accepted, but its response does not identify the authenticated account"
                        .into(),
                ));
            }
            resolve_repo(Some(&format!("{}/{name}", account.username)), &ctx.host)?
        };
        let url = http_clone_url(&ctx.host.url, &target);
        let status = crate::git::command()
            .args(["remote", "add", "--", remote, &url])
            .stdout(std::process::Stdio::null())
            .status()
            .map_err(|error| {
                AppError::Other(format!(
                    "fork {target} was created, but git remote add could not run: {error}"
                ))
            })?;
        if !status.success() {
            return Err(AppError::Other(format!(
                "fork {target} was created, but adding Git remote '{}' failed",
                output::sanitize(remote)
            )));
        }
        if !cli.structured() {
            output::line!(
                "Created fork {target} and added remote {}.",
                output::sanitize(remote)
            );
        }
    } else if !cli.structured() {
        if let Some(org) = org {
            output::line!(
                "Created fork {}/{}.",
                output::sanitize(org),
                output::sanitize(name)
            );
        } else {
            match display_owner(ctx, None).await {
                Owner::Known(owner) => output::line!(
                    "Created fork {}/{}.",
                    output::sanitize(&owner),
                    output::sanitize(name)
                ),
                Owner::Unknown => {
                    output::line!("Created fork {} in your account.", output::sanitize(name))
                }
            }
        }
    }
    if cli.structured() {
        super::show(cli, &value);
    }
    Ok(())
}

fn validate_new_remote(name: &str) -> Result<(), AppError> {
    let valid = crate::git::command()
        .args(["check-ref-format", &format!("refs/remotes/{name}/HEAD")])
        .output()
        .map_err(|error| AppError::Other(format!("could not check Git remote name: {error}")))?;
    if name.starts_with('-') || !valid.status.success() {
        return Err(AppError::Usage("provide a valid Git remote name".into()));
    }
    let remotes = crate::git::command()
        .arg("remote")
        .output()
        .map_err(|error| AppError::Other(format!("could not list Git remotes: {error}")))?;
    if !remotes.status.success() {
        return Err(AppError::Usage(
            "--remote requires a local Git checkout".into(),
        ));
    }
    if String::from_utf8_lossy(&remotes.stdout)
        .lines()
        .any(|remote| remote == name)
    {
        return Err(AppError::Usage(format!(
            "Git remote '{}' already exists",
            output::sanitize(name)
        )));
    }
    Ok(())
}

pub(crate) fn http_clone_url(host: &str, repo: &RepoContext) -> String {
    format!("{host}/git/{repo}.git")
}

#[allow(clippy::too_many_arguments)]
fn clone(
    ctx: &CommandContext,
    target: &str,
    dir: Option<&str>,
    ssh: bool,
    depth: Option<u32>,
    branch: Option<&str>,
    single_branch: bool,
    no_checkout: bool,
    no_tags: bool,
    origin: Option<&str>,
) -> Result<(), AppError> {
    let repo = resolve_repo(Some(target), &ctx.host)?;
    let use_ssh = ctx
        .host
        .name
        .as_ref()
        .and_then(|k| ctx.config.hosts.get(k))
        .and_then(|h| h.git_protocol.as_deref())
        == Some("ssh");
    let url = if ssh || use_ssh {
        ssh_clone_url(&ctx.host.url, &repo)?
    } else {
        http_clone_url(&ctx.host.url, &repo)
    };
    output::line!("Cloning {url}");
    let mut command = crate::git::command();
    command.arg("clone");
    if let Some(depth) = depth {
        command.arg(format!("--depth={depth}"));
    }
    if let Some(branch) = branch {
        command.arg(format!("--branch={branch}"));
    }
    if single_branch {
        command.arg("--single-branch");
    }
    if no_checkout {
        command.arg("--no-checkout");
    }
    if no_tags {
        command.arg("--no-tags");
    }
    if let Some(origin) = origin {
        command.arg(format!("--origin={origin}"));
    }
    command.arg("--").arg(&url);
    if let Some(dir) = dir {
        command.arg(dir);
    }
    let status = command
        .status()
        .map_err(|e| AppError::Other(format!("could not run git clone: {e}")))?;
    if !status.success() {
        return Err(AppError::Other(format!("git clone failed for {url}")));
    }
    Ok(())
}

/// `ssh://git@HOST:PORT/OWNER/NAME` — the server's SSH clone form
/// (IronForge serves git over SSH with the `git` user; port defaults to
/// 2222, override with `IRONFORGE_SSH_PORT`).
fn ssh_clone_url(host_url: &str, repo: &RepoContext) -> Result<String, AppError> {
    let parsed = url::Url::parse(host_url)
        .map_err(|e| AppError::Other(format!("invalid host URL {host_url}: {e}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| AppError::Other("host URL has no host".into()))?;
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]") // IPv6 literal
    } else {
        host.to_string()
    };
    let port = std::env::var("IRONFORGE_SSH_PORT").unwrap_or_else(|_| "2222".into());
    let port_part = if port.is_empty() {
        String::new()
    } else {
        format!(":{port}")
    };
    Ok(format!(
        "ssh://git@{host}{port_part}/{}/{}",
        repo.owner, repo.name
    ))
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
