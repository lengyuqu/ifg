//! Repository roles and contract gates shared by preparation and integration.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::preflight::inputs::active;
use super::{Batch, Repo};

pub(crate) const CONFIRM: &str =
    "confirm repository roles, validation profiles and cross-repository contracts in the batch manifest";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Role {
    Server,
    Client,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Profile {
    Ironforge,
    Ifg,
}

impl Profile {
    pub(crate) fn selection(self) -> &'static str {
        match self {
            Self::Ironforge => "ironforge",
            Self::Ifg => "ifg",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Contract {
    pub(crate) server: String,
    pub(crate) baseline: bool,
    pub(crate) combined_e2e: bool,
}

impl Contract {
    pub(crate) fn requires_baseline_evidence(&self) -> bool {
        self.baseline || self.combined_e2e
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct RepositoryScope {
    pub(crate) role: Role,
    pub(crate) validation_profile: Profile,
    basis: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) contract: Option<Contract>,
}

#[derive(Debug, Serialize)]
pub(crate) struct IntegrationScope {
    pub(crate) kind: &'static str,
    pub(crate) source: &'static str,
    pub(crate) repositories: BTreeMap<String, RepositoryScope>,
    pub(crate) problems: BTreeMap<String, &'static str>,
}

impl IntegrationScope {
    pub(crate) fn resolve(batch: &Batch) -> Self {
        let active: Vec<_> = batch
            .repos
            .iter()
            .filter(|repo| {
                batch
                    .items
                    .iter()
                    .any(|item| item.repo == repo.id && active(item))
            })
            .collect();
        let explicit = active.iter().any(|repo| {
            repo.role.is_some() || repo.validation_profile.is_some() || repo.contract.is_some()
        });
        let mut repositories = BTreeMap::new();
        let mut problems = BTreeMap::new();
        for repo in &active {
            let result = if explicit {
                declared(repo)
            } else {
                inferred(repo, active.len() == 1)
            };
            match result {
                Ok(entry) => {
                    repositories.insert(repo.id.clone(), entry);
                }
                Err(reason) => {
                    problems.insert(repo.id.clone(), reason);
                }
            }
        }

        let servers: Vec<_> = repositories
            .iter()
            .filter(|(_, entry)| entry.role == Role::Server)
            .map(|(id, _)| id.clone())
            .collect();
        let clients = repositories.len() - servers.len();
        let mixed = !servers.is_empty() && clients > 0;

        if explicit {
            for repo in &active {
                let Some(entry) = repositories.get(&repo.id) else {
                    continue;
                };
                let problem = match (entry.role, &entry.contract) {
                    (Role::Server, Some(_)) => Some("SERVER_DECLARED_CLIENT_CONTRACT"),
                    (Role::Client, Some(contract))
                        if !servers.contains(&contract.server)
                            || active.iter().any(|target| {
                                target.id == contract.server && target.identity == repo.identity
                            }) =>
                    {
                        Some("CONTRACT_SERVER_INVALID")
                    }
                    (Role::Client, None) if mixed => Some("CROSS_REPOSITORY_CONTRACT_REQUIRED"),
                    _ => None,
                };
                if let Some(problem) = problem {
                    problems.insert(repo.id.clone(), problem);
                }
            }
        } else if active.len() == 2 && problems.is_empty() && mixed {
            let server = &servers[0];
            let client = repositories
                .iter_mut()
                .find(|(_, entry)| entry.role == Role::Client)
                .expect("one inferred client");
            if active[0].identity == active[1].identity {
                problems.insert(client.0.clone(), "CONTRACT_SERVER_INVALID");
            } else {
                client.1.contract = Some(Contract {
                    server: server.clone(),
                    baseline: true,
                    combined_e2e: true,
                });
            }
        } else if active.len() > 1 && problems.is_empty() {
            for repo in &active {
                problems.insert(repo.id.clone(), "LEGACY_REPOSITORY_RELATION_AMBIGUOUS");
            }
        }

        let kind = if !problems.is_empty() {
            "unresolved"
        } else if mixed {
            "server_then_client"
        } else if !servers.is_empty() {
            "server_only"
        } else {
            "client_only"
        };
        Self {
            kind,
            source: if !problems.is_empty() {
                "unresolved"
            } else if explicit {
                "explicit"
            } else {
                "legacy_inferred"
            },
            repositories,
            problems,
        }
    }

    pub(crate) fn resolved(&self) -> bool {
        self.problems.is_empty()
    }
}

fn declared(repo: &Repo) -> Result<RepositoryScope, &'static str> {
    Ok(RepositoryScope {
        role: repo.role.ok_or("REPOSITORY_ROLE_REQUIRED")?,
        validation_profile: repo
            .validation_profile
            .ok_or("VALIDATION_PROFILE_REQUIRED")?,
        basis: "manifest",
        contract: repo.contract.clone(),
    })
}

fn inferred(repo: &Repo, single: bool) -> Result<RepositoryScope, &'static str> {
    let identity = repo.identity.rsplit('/').next().unwrap_or_default();
    let name = identity.strip_suffix(".git").unwrap_or(identity);
    let canonical = match name.to_ascii_lowercase().as_str() {
        "ironforge" => Some(Role::Server),
        "ifg" => Some(Role::Client),
        _ => None,
    };
    let alias = match repo.id.as_str() {
        "srv" | "server" | "ironforge" => Some(Role::Server),
        "cli" | "client" | "ifg" => Some(Role::Client),
        _ => None,
    };
    let (role, basis) = match (canonical, alias) {
        (Some(identity), Some(alias)) if single && identity != alias => {
            // The old single-repository rule selected the server if either
            // signal named it. Preserve its full gate and report the basis.
            (Role::Server, "legacy_single_repository_server_rule")
        }
        (Some(identity), Some(alias)) if identity != alias => {
            return Err("LEGACY_REPOSITORY_ROLE_CONFLICT");
        }
        (Some(role), _) => (role, "legacy_repository_identity"),
        (_, Some(role)) => (role, "legacy_repository_alias"),
        _ if single => (Role::Client, "legacy_single_repository_default"),
        _ => return Err("REPOSITORY_ROLE_REQUIRED"),
    };
    Ok(RepositoryScope {
        role,
        validation_profile: match role {
            Role::Server => Profile::Ironforge,
            Role::Client => Profile::Ifg,
        },
        basis,
        contract: None,
    })
}

/// Keep text summaries consistent with the structured scope reported by each command.
pub(crate) fn summary(scope: &Value) -> Vec<String> {
    let Some(kind) = scope["kind"].as_str() else {
        return Vec::new();
    };
    let source = scope["source"].as_str().unwrap_or_default();
    let mut lines = vec![format!("Integration scope {kind} ({source})")];
    for (id, repository) in scope["repositories"].as_object().into_iter().flatten() {
        let role = repository["role"].as_str().unwrap_or_default();
        let profile = repository["validation_profile"]
            .as_str()
            .unwrap_or_default();
        let basis = repository["basis"].as_str().unwrap_or_default();
        lines.push(format!("  {id} · {role} · {profile} · {basis}"));
        let contract = &repository["contract"];
        if let Some(server) = contract["server"].as_str() {
            let gate = |key| {
                if contract[key] == true {
                    "required"
                } else {
                    "waived"
                }
            };
            let baseline = gate("baseline");
            let e2e = gate("combined_e2e");
            lines.push(format!(
                "    server {server} · baseline {baseline} · combined E2E {e2e}"
            ));
        }
    }
    for (id, problem) in scope["problems"].as_object().into_iter().flatten() {
        lines.push(format!("  {id} · {}", problem.as_str().unwrap_or_default()));
    }
    if kind == "unresolved" {
        lines.push(format!("  Next: {CONFIRM}"));
    }
    lines
}
