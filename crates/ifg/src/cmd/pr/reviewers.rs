use ifg_client::{Client, Pulls};
use serde_json::Value;

use crate::context::RepoContext;
use crate::error::AppError;

pub(super) struct Changes {
    add: Vec<String>,
    remove: Vec<String>,
}

impl Changes {
    pub(super) fn parse(add: &[String], remove: &[String]) -> Result<Self, AppError> {
        let add = handles(add)?;
        let remove = handles(remove)?;
        if let Some(user) = add.iter().find(|user| contains(&remove, user)) {
            return Err(AppError::Usage(format!(
                "reviewer '{user}' cannot be both added and removed"
            )));
        }
        Ok(Self { add, remove })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.add.is_empty() && self.remove.is_empty()
    }

    pub(super) async fn preflight(
        &self,
        client: &Client,
        repo: &RepoContext,
    ) -> Result<(), AppError> {
        require_team_support(client, repo, self.add.iter().chain(&self.remove), None).await
    }

    pub(super) async fn apply(
        &self,
        pulls: &Pulls<'_>,
        number: i64,
        applied: &mut Vec<String>,
    ) -> Result<Value, AppError> {
        let mut state = reviewers(pulls, number).await?;
        let operations = self
            .add
            .iter()
            .map(|user| (user, true))
            .chain(self.remove.iter().map(|user| (user, false)));
        for (user, add) in operations {
            let names = names(&state)?;
            let present = names.iter().any(|name| name.eq_ignore_ascii_case(user));
            if present == add {
                continue;
            }
            let write = if add {
                request(pulls, number, user).await.map(drop)
            } else {
                remove(pulls, number, user).await
            };
            state = reviewers(pulls, number).await.map_err(|error| {
                AppError::Other(format!(
                    "could not verify the change for reviewer '{user}': {error}"
                ))
            })?;
            let now_present = self::names(&state)?
                .iter()
                .any(|name| name.eq_ignore_ascii_case(user));
            if now_present != add {
                write?;
                return Err(AppError::Other(format!(
                    "server did not apply the change for reviewer '{user}'"
                )));
            }
            let action = if add { "requested" } else { "removed" };
            applied.push(format!("{action} reviewer {user}"));
            if let Err(error) = write {
                // A concurrent request may have set the desired state.
                if !(add && error.status() == Some(409) || !add && error.status() == Some(404)) {
                    return Err(error.into());
                }
            }
        }
        Ok(state)
    }
}

pub(super) fn handles(values: &[String]) -> Result<Vec<String>, AppError> {
    let mut names = Vec::new();
    for raw in values {
        let user = handle(raw)?;
        if !contains(&names, user) {
            names.push(user.to_string());
        }
    }
    Ok(names)
}

pub(super) fn handle(raw: &str) -> Result<&str, AppError> {
    let name = raw.trim();
    let invalid_char = |c: char| c.is_whitespace() || c.is_control();
    if let Some((org, team)) = name.split_once('/') {
        let invalid_part = |part: &str| {
            matches!(part, "" | "." | "..") || part.contains('/') || part.chars().any(invalid_char)
        };
        if invalid_part(org) || invalid_part(team) {
            return Err(AppError::Usage(format!(
                "invalid team reviewer {raw:?}; use ORG/TEAM"
            )));
        }
    } else if name.is_empty() || name.chars().any(invalid_char) {
        return Err(AppError::Usage(format!(
            "invalid reviewer username {raw:?}"
        )));
    }
    Ok(name)
}

pub(in crate::cmd) async fn require_team_support<T: AsRef<str>>(
    client: &Client,
    repo: &RepoContext,
    handles: impl IntoIterator<Item = T>,
    known_repo: Option<&Value>,
) -> Result<(), AppError> {
    if !handles.into_iter().any(|name| name.as_ref().contains('/')) {
        return Ok(());
    }
    let supported = match known_repo {
        Some(repository) => repository["supports_pr_team_reviewers"] == true,
        None => {
            client.repos().get_raw(&repo.owner, &repo.name).await?["supports_pr_team_reviewers"]
                == true
        }
    };
    if !supported {
        return Err(AppError::Other(
            "this IronForge server does not support team review requests".into(),
        ));
    }
    Ok(())
}

pub(super) async fn request(
    pulls: &Pulls<'_>,
    number: i64,
    handle: &str,
) -> Result<Value, ifg_client::Error> {
    let Some((org, team)) = handle.split_once('/') else {
        return pulls.request_reviewer(number, handle).await;
    };
    let value = pulls.request_team_reviewer(number, org, team).await?;
    if value["team_id"].as_i64().filter(|id| *id > 0).is_none()
        || !value["handle"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(handle))
    {
        return Err(ifg_client::Error::StateMismatch(format!(
            "team reviewer '{handle}' was not confirmed"
        )));
    }
    Ok(value)
}

pub(super) async fn remove(
    pulls: &Pulls<'_>,
    number: i64,
    handle: &str,
) -> Result<(), ifg_client::Error> {
    if let Some((org, team)) = handle.split_once('/') {
        pulls.remove_team_reviewer(number, org, team).await
    } else {
        pulls.remove_reviewer(number, handle).await
    }
}

fn contains(names: &[String], user: &str) -> bool {
    names.iter().any(|name| name.eq_ignore_ascii_case(user))
}

fn names(state: &Value) -> Result<Vec<&str>, AppError> {
    let invalid =
        || AppError::Other("server reviewer response lacks a list of reviewer handles".into());
    state
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|value| {
            if value["team_id"].is_number() {
                value["handle"].as_str()
            } else {
                value["username"].as_str().or_else(|| value.as_str())
            }
            .ok_or_else(invalid)
        })
        .collect()
}

async fn reviewers(pulls: &Pulls<'_>, number: i64) -> Result<Value, AppError> {
    let value = pulls.reviewers_with_teams(number).await?;
    names(&value)?;
    Ok(value)
}

pub(in crate::cmd) async fn missing(
    pulls: &Pulls<'_>,
    number: i64,
    review_handles: &[String],
) -> Result<Vec<String>, AppError> {
    let state = reviewers(pulls, number).await?;
    let existing = names(&state)?;
    Ok(review_handles
        .iter()
        .filter(|handle| {
            !existing
                .iter()
                .any(|name| name.eq_ignore_ascii_case(handle))
        })
        .cloned()
        .collect())
}
