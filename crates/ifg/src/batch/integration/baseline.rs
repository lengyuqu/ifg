use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::{Host, Url};

use crate::batch::observe::records::{full_oid, Directory};
use crate::batch::run_record::hash;
use crate::error::AppError;

use super::candidate::{blob, Candidate};
use super::reject;
use super::remote::{command_json, Observed, Remote};

const EXEMPTIONS: &str = "fixtures/openapi/uncovered.txt";
const METHODS: &[&str] = &[
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Baseline {
    pub server_repo: String,
    pub server_commit: String,
    pub client_repo: String,
    pub client_candidate: String,
    pub image_id: String,
    pub container_id: String,
    pub observed_at: String,
    pub build_commit: Option<String>,
    pub build_dirty: Option<bool>,
    pub version: String,
    pub snapshot_path: String,
    pub snapshot_sha256: String,
    pub authenticated_openapi_sha256: String,
    pub exemption_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2e_selection: Option<String>,
    pub batch_exemptions: BTreeSet<String>,
    pub contract: Contract,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct Contract {
    candidate_operation_count: usize,
    server_operation_count: usize,
    added: Vec<String>,
    removed: Vec<String>,
    changed: Vec<String>,
    changed_sections: Vec<String>,
    batch_exemptions_present: Vec<String>,
    batch_exemptions_ready_to_remove: Vec<String>,
    batch_operations_missing: Vec<String>,
}

type Operations<'a> = BTreeMap<String, &'a Value>;

pub(super) struct Inputs<'a> {
    pub server_repo: &'a str,
    pub server_commit: &'a str,
    pub client_root: &'a Path,
    pub client: &'a Candidate,
    pub container_id: &'a str,
    pub snapshot_path: &'a str,
    pub batch_exemptions: &'a PathBuf,
    pub e2e_selection: Option<&'a str>,
    pub time: &'a str,
}

pub(super) async fn collect(remote: &Remote<'_>, input: Inputs<'_>) -> Result<Baseline, AppError> {
    tokio::time::timeout(Duration::from_secs(25), collect_inner(remote, input))
        .await
        .map_err(|_| reject("BASELINE_SOURCE_TIMEOUT"))?
}

async fn collect_inner(remote: &Remote<'_>, input: Inputs<'_>) -> Result<Baseline, AppError> {
    if input
        .e2e_selection
        .is_some_and(|selection| !super::run_id(selection))
    {
        return Err(AppError::Usage("invalid E2E scenario name".into()));
    }
    let ctx = remote.client().map_err(reject)?;
    let token =
        ctx.host.token.as_ref().ok_or_else(|| {
            AppError::Auth("the baseline requires an IronForge credential".into())
        })?;
    let url = ctx.client.base_url();
    let instance = published_container(input.container_id, url).map_err(reject)?;
    let image = instance["image"]
        .as_str()
        .filter(|image| image_id(image))
        .ok_or_else(|| reject("IMAGE_ID_UNAVAILABLE"))?;
    // The same address and transport serve the identity and the OpenAPI.
    // Keep these reads on the verified container port and outside redirects.
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(7))
        .build()
        .map_err(|_| reject("BASELINE_SOURCE_UNAVAILABLE"))?;
    let capabilities = authenticated_json(
        &client,
        url,
        token.expose(),
        "api/v1/collaboration/capabilities",
    )
    .await?;
    let health = authenticated_json(&client, url, token.expose(), "health").await?;
    let openapi = authenticated_json(&client, url, token.expose(), "api-docs/openapi.json").await?;
    let after = authenticated_json(
        &client,
        url,
        token.expose(),
        "api/v1/collaboration/capabilities",
    )
    .await?;
    if capabilities["build_commit"] != after["build_commit"]
        || capabilities["build_dirty"] != after["build_dirty"]
        || published_container(input.container_id, url).map_err(reject)? != instance
    {
        return Err(reject("BASELINE_OBSERVATION_CHANGED"));
    }
    let version = health["version"]
        .as_str()
        .filter(|version| super::run_id(&version.replace('.', "_")))
        .ok_or_else(|| reject("SERVER_VERSION_UNAVAILABLE"))?;
    if input.snapshot_path != format!("fixtures/openapi/openapi-v{version}.json") {
        return Err(reject("BASELINE_SNAPSHOT_VERSION_MISMATCH"));
    }
    let snapshot =
        blob(input.client_root, &input.client.oid, input.snapshot_path).map_err(reject)?;
    let snapshot_json =
        serde_json::from_slice(&snapshot).map_err(|_| reject("SNAPSHOT_JSON_INVALID"))?;
    let exemptions = blob(input.client_root, &input.client.oid, EXEMPTIONS).map_err(reject)?;
    let exemptions_text =
        std::str::from_utf8(&exemptions).map_err(|_| reject("EXEMPTION_FILE_INVALID"))?;
    let batch_exemptions = policy(input.batch_exemptions)?;
    let contract = compare(&snapshot_json, &openapi, exemptions_text, &batch_exemptions)?;
    let build_commit = capabilities["build_commit"]
        .as_str()
        .filter(|oid| full_oid(oid))
        .map(str::to_ascii_lowercase);
    let build_dirty = capabilities["build_dirty"].as_bool();
    let mut reasons = Vec::new();
    if build_commit.as_deref() != Some(input.server_commit) {
        reasons.push("IMAGE_COMMIT_MISMATCH");
    }
    if build_dirty != Some(false) {
        reasons.push("IMAGE_SOURCE_NOT_CLEAN");
    }
    if snapshot_json != openapi {
        reasons.push("OPENAPI_SNAPSHOT_MISMATCH");
    }
    if !contract.batch_exemptions_present.is_empty() {
        reasons.push("BATCH_EXEMPTIONS_REMAIN");
    }
    if !contract.batch_operations_missing.is_empty() {
        reasons.push("BATCH_OPERATIONS_MISSING");
    }
    Ok(Baseline {
        server_repo: input.server_repo.to_owned(),
        server_commit: input.server_commit.to_owned(),
        client_repo: input.client.repo.clone(),
        client_candidate: input.client.oid.clone(),
        image_id: image.to_owned(),
        container_id: input.container_id.to_owned(),
        observed_at: input.time.to_owned(),
        build_commit,
        build_dirty,
        version: version.to_owned(),
        snapshot_path: input.snapshot_path.to_owned(),
        snapshot_sha256: hash(&snapshot),
        authenticated_openapi_sha256: hash(
            &serde_json::to_vec(&openapi).map_err(|_| reject("OPENAPI_JSON_INVALID"))?,
        ),
        exemption_sha256: hash(&exemptions),
        e2e_selection: input.e2e_selection.map(str::to_owned),
        batch_exemptions,
        contract,
        reasons: reasons.into_iter().map(str::to_owned).collect(),
    })
}

pub(super) fn image_id(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|sha| {
        sha.len() == 64
            && sha
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn published_container(id: &str, url: &Url) -> Observed<Value> {
    if id.len() != 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("CONTAINER_ID_INVALID");
    }
    let ip: IpAddr = match url.host() {
        Some(Host::Ipv4(ip)) if ip.is_loopback() => ip.into(),
        Some(Host::Ipv6(ip)) if ip.is_loopback() => ip.into(),
        _ => return Err("BASELINE_INSTANCE_REQUIRES_LOOPBACK"),
    };
    let port = url
        .port_or_known_default()
        .ok_or("CONTAINER_PORT_MISMATCH")?
        .to_string();
    let mut command = Command::new("docker");
    command.args([
        "--context", "default", "container", "inspect", "--format",
        r#"{"id":{{json .Id}},"image":{{json .Image}},"running":{{json .State.Running}},"started":{{json .State.StartedAt}},"ports":{{json .NetworkSettings.Ports}}}"#,
        id,
    ]).env_remove("DOCKER_HOST").env_remove("DOCKER_CONTEXT").env_remove("DOCKER_TLS_VERIFY");
    let instance = command_json(command).map_err(|_| "CONTAINER_INSPECT_UNAVAILABLE")?;
    if instance["id"] != id || instance["running"] != true || !instance["started"].is_string() {
        return Err("CONTAINER_IDENTITY_MISMATCH");
    }
    let published = instance["ports"]["8080/tcp"]
        .as_array()
        .is_some_and(|ports| {
            ports.iter().any(|binding| {
                binding["HostPort"] == port
                    && binding["HostIp"]
                        .as_str()
                        .and_then(|address| address.parse::<IpAddr>().ok())
                        .is_some_and(|bound| {
                            bound == ip
                                || (bound.is_unspecified() && bound.is_ipv4() == ip.is_ipv4())
                        })
            })
        });
    if !published {
        return Err("CONTAINER_PORT_MISMATCH");
    }
    Ok(instance)
}

async fn authenticated_json(
    client: &reqwest::Client,
    base: &Url,
    token: &str,
    route: &str,
) -> Result<Value, AppError> {
    let mut url = base.clone();
    url.set_path(&format!("{}/{route}", base.path().trim_end_matches('/')));
    let mut response = client
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| reject("BASELINE_API_UNAVAILABLE"))?;
    if matches!(response.status().as_u16(), 401 | 403) {
        return Err(AppError::Auth(
            "the selected credential cannot read the baseline API".into(),
        ));
    }
    if !response.status().is_success() {
        return Err(reject("BASELINE_API_UNAVAILABLE"));
    }
    let mut bytes = Vec::new();
    const LIMIT: usize = 8 * 1024 * 1024;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| reject("BASELINE_API_UNAVAILABLE"))?
    {
        if chunk.len().saturating_add(bytes.len()) > LIMIT {
            return Err(reject("BASELINE_API_RESPONSE_LIMIT"));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| reject("BASELINE_API_JSON_INVALID"))
}

fn policy(path: &Path) -> Result<BTreeSet<String>, AppError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| AppError::Usage("expected an exemption file".into()))?;
    let directory = Directory::open(parent).map_err(|err| err.input("exemption directory"))?;
    let (json, _) = directory
        .read(&[name])
        .map_err(|err| err.input("batch exemptions"))?;
    let rows = json
        .as_array()
        .ok_or_else(|| AppError::Usage("batch exemptions must be a JSON string array".into()))?;
    let mut result = BTreeSet::new();
    for row in rows {
        let key = row
            .as_str()
            .filter(|text| {
                text.split_once(' ').is_some_and(|(method, path)| {
                    METHODS
                        .iter()
                        .any(|known| known.to_ascii_uppercase() == method)
                        && operation_path(path)
                })
            })
            .ok_or_else(|| {
                AppError::Usage("batch exemptions require METHOD /path entries".into())
            })?;
        if !result.insert(key.to_owned()) {
            return Err(AppError::Usage("duplicate batch exemption".into()));
        }
    }
    Ok(result)
}

fn operation_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 512
        && !path.chars().any(|ch| ch.is_control() || ch.is_whitespace())
}

fn operations(doc: &Value) -> Result<Operations<'_>, AppError> {
    let paths = doc["paths"]
        .as_object()
        .ok_or_else(|| reject("OPENAPI_PATHS_INVALID"))?;
    if !doc["openapi"]
        .as_str()
        .is_some_and(|version| version.starts_with("3."))
    {
        return Err(reject("OPENAPI_VERSION_UNSUPPORTED"));
    }
    let mut operations = BTreeMap::new();
    for (path, item) in paths {
        if !operation_path(path) {
            return Err(reject("OPENAPI_PATHS_INVALID"));
        }
        let item = item
            .as_object()
            .ok_or_else(|| reject("OPENAPI_PATHS_INVALID"))?;
        for method in METHODS {
            if let Some(operation) = item.get(*method) {
                if !operation.is_object() {
                    return Err(reject("OPENAPI_OPERATION_INVALID"));
                }
                operations.insert(format!("{} {path}", method.to_ascii_uppercase()), operation);
            }
        }
    }
    if operations.is_empty() {
        return Err(reject("OPENAPI_OPERATIONS_EMPTY"));
    }
    Ok(operations)
}

fn compare(
    snapshot: &Value,
    observed: &Value,
    exemptions: &str,
    batch_exemptions: &BTreeSet<String>,
) -> Result<Contract, AppError> {
    let local = operations(snapshot)?;
    let remote = operations(observed)?;
    let current = exemptions
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect::<BTreeSet<_>>();
    let sections = snapshot
        .as_object()
        .into_iter()
        .flatten()
        .chain(observed.as_object().into_iter().flatten())
        .map(|(key, _)| key)
        .collect::<BTreeSet<_>>();
    let changed_sections = sections
        .into_iter()
        .filter(|key| snapshot.get(*key) != observed.get(*key))
        .cloned()
        .collect();
    Ok(Contract {
        candidate_operation_count: local.len(),
        server_operation_count: remote.len(),
        added: remote
            .keys()
            .filter(|key| !local.contains_key(*key))
            .cloned()
            .collect(),
        removed: local
            .keys()
            .filter(|key| !remote.contains_key(*key))
            .cloned()
            .collect(),
        changed: local
            .iter()
            .filter(|(key, operation)| remote.get(*key).is_some_and(|actual| actual != *operation))
            .map(|(key, _)| key.clone())
            .collect(),
        changed_sections,
        batch_exemptions_present: batch_exemptions
            .iter()
            .filter(|key| current.contains(key.as_str()))
            .cloned()
            .collect(),
        batch_exemptions_ready_to_remove: batch_exemptions
            .iter()
            .filter(|key| current.contains(key.as_str()) && remote.contains_key(*key))
            .cloned()
            .collect(),
        batch_operations_missing: batch_exemptions
            .iter()
            .filter(|key| !remote.contains_key(*key))
            .cloned()
            .collect(),
    })
}

pub(super) fn files_match(root: &Path, candidate: &Candidate, baseline: &Baseline) -> bool {
    blob(root, &candidate.oid, &baseline.snapshot_path)
        .is_ok_and(|bytes| hash(&bytes) == baseline.snapshot_sha256)
        && blob(root, &candidate.oid, EXEMPTIONS)
            .is_ok_and(|bytes| hash(&bytes) == baseline.exemption_sha256)
}
