use ifg_client::Pulls;
use serde_json::Value;

use crate::error::AppError;

pub(super) struct Changes {
    add: Vec<String>,
    remove: Vec<String>,
}

impl Changes {
    pub(super) fn parse(add: &[String], remove: &[String]) -> Result<Self, AppError> {
        let add = usernames(add)?;
        let remove = usernames(remove)?;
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
                pulls.request_reviewer(number, user).await.map(drop)
            } else {
                pulls.remove_reviewer(number, user).await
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

fn usernames(values: &[String]) -> Result<Vec<String>, AppError> {
    let mut names = Vec::new();
    for raw in values {
        let user = raw.trim();
        if user.is_empty() || user.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(AppError::Usage(format!(
                "invalid reviewer username {raw:?}"
            )));
        }
        if !contains(&names, user) {
            names.push(user.to_string());
        }
    }
    Ok(names)
}

fn contains(names: &[String], user: &str) -> bool {
    names.iter().any(|name| name.eq_ignore_ascii_case(user))
}

fn names(state: &Value) -> Result<Vec<&str>, AppError> {
    let invalid = || AppError::Other("server reviewer response lacks a list of usernames".into());
    state
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|value| value["username"].as_str().ok_or_else(invalid))
        .collect()
}

async fn reviewers(pulls: &Pulls<'_>, number: i64) -> Result<Value, AppError> {
    let value = pulls.reviewers(number).await?;
    names(&value)?;
    Ok(value)
}
