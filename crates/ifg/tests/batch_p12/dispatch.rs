use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const ANCHOR: &str = "owner/anchor";
const TARGET: &str = "owner/target";
const ORIGINAL: &str = "10000000-0000-4000-8000-000000000001";
const REPLACEMENT: &str = "10000000-0000-4000-8000-000000000002";
const ANCHOR_SESSION: &str = "10000000-0000-4000-8000-000000000003";
const GROUP: &str = "20000000-0000-4000-8000-000000000001";
const TEMPLATE: &str = "30000000-0000-4000-8000-000000000001";
const OID: &str = "ce684d4575033e6d7a1ba2bc38ed8493ca5d8d60";
const TOKEN: &str = "test-account-private-token";
const SECRET: &str = "test-session-private-secret";

pub(super) struct Fixture {
    _temp: tempfile::TempDir,
    pub(super) batch: PathBuf,
    pub(super) mapping: PathBuf,
    anchor: PathBuf,
    pub(super) original: PathBuf,
    replacement: PathBuf,
    pub(super) url: String,
}

impl Fixture {
    pub(super) fn new(url: &str, count: usize) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let batch = temp.path().canonicalize().unwrap();
        let mapping = batch.join("dispatch.json");
        let host = url.trim_start_matches("http://");
        fs::write(
            batch.join("batch.json"),
            serde_json::to_vec(&json!({
                "schema":"ifg.collab.batch/1", "batch_id":"round", "revision":1, "title":"Round",
                "repos": [
                    {"id":"anchor","kind":"ironforge","identity":format!("{host}/{ANCHOR}"),
                     "repo_id":1,"target_ref":"refs/heads/main","base_oid":OID},
                    {"id":"target","kind":"ironforge","identity":format!("{host}/{TARGET}"),
                     "repo_id":2,"target_ref":"refs/heads/main","base_oid":OID}
                ],
                "checks":[],
                "items": (0..count).map(|index| json!({
                    "id":format!("work-{index}"),"group":format!("team-{}", index % 3),
                    "repo": if index % 2 == 0 { "target" } else { "anchor" },
                    "title":"Same title","branch":format!("work/{index}"),"required":false,
                    "delivery":"local","required_checks":[],"paths":["src"]
                })).collect::<Vec<_>>()
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            &mapping,
            serde_json::to_vec(&json!({
                "schema":"ifg.collab.dispatch-mapping/1", "binding":"required",
                "anchor_repo_id":1, "group_title":"Round",
                "items": (0..count).map(|index| json!({
                    "item":format!("work-{index}"),"template_id":TEMPLATE,"version":1,
                    "params":{"name":"same"}, "rules_ref":"main"
                })).collect::<Vec<_>>()
            }))
            .unwrap(),
        )
        .unwrap();
        let fixture = Self {
            _temp: temp,
            anchor: batch.join("anchor.session"),
            original: batch.join("original.session"),
            replacement: batch.join("replacement.session"),
            batch,
            mapping,
            url: url.into(),
        };
        fixture.session(&fixture.anchor, ANCHOR, ANCHOR_SESSION);
        fixture.session(&fixture.original, TARGET, ORIGINAL);
        fixture.session(&fixture.replacement, TARGET, REPLACEMENT);
        fixture
    }

    fn session(&self, path: &Path, repo: &str, id: &str) {
        fs::write(
            path,
            serde_json::to_vec(&json!({
                "host":self.url,"repo":repo,"id":id,"secret":SECRET
            }))
            .unwrap(),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ifg"));
        command
            .current_dir(&self.batch)
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", TOKEN)
            .env("IRONFORGE_CONFIG_DIR", self.batch.join("config"))
            .args(["--no-input", "collab", "batch", "dispatch", "--batch"])
            .arg(&self.batch)
            .args(["--anchor", ANCHOR]);
        command
    }

    pub(super) fn run(&self, session: &Path, args: &[&str], expected: i32) -> Value {
        let output = self.output(session, args);
        super::status(&output, expected);
        super::output_json(&output)
    }

    pub(super) fn output(&self, session: &Path, args: &[&str]) -> Output {
        let output = self
            .command()
            .arg("--mapping")
            .arg(&self.mapping)
            .args(["--session", &format!("{ANCHOR}={}", self.anchor.display())])
            .args(["--session", &format!("{TARGET}={}", session.display())])
            .args(args)
            .output()
            .unwrap();
        assert_private(&output);
        output
    }

    pub(super) fn preview(&self) -> Value {
        self.run(&self.original, &[], 0)
    }
}

fn assert_private(output: &Output) {
    for stream in [&output.stdout, &output.stderr] {
        let stream = String::from_utf8_lossy(stream);
        assert!(!stream.contains(TOKEN));
        assert!(!stream.contains(SECRET));
    }
}

#[derive(Default)]
struct State {
    group: bool,
    takeovers: Vec<Value>,
    tasks: BTreeMap<String, (String, Value, Value)>,
    links: BTreeMap<String, Value>,
    writes: Vec<(String, Value, String)>,
    lose_task: usize,
    conflict_task: bool,
    lose_link: usize,
    removed: bool,
    deny_target: bool,
    old: bool,
    latest: i64,
    accounts: usize,
}

#[derive(Clone, Default)]
pub(super) struct Server(Arc<Mutex<State>>);

fn uuid(index: usize) -> String {
    format!("40000000-0000-4000-8000-{index:012}")
}

fn reply(value: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(value)
}

fn code(http: u16, name: &str) -> ResponseTemplate {
    ResponseTemplate::new(http).set_body_json(json!({"error":{"code":name,"message":TOKEN}}))
}

fn group(state: &State) -> Value {
    let active: Vec<_> = state
        .links
        .values()
        .filter(|row| row["removed_at"].is_null())
        .cloned()
        .collect();
    json!({
        "id": GROUP, "anchor_repo_id":1,"title":"Round","description":"",
        "created_by_kind":"session","created_by_id":ANCHOR_SESSION,
        "version":1 + state.links.len() + usize::from(state.removed),
        "links":{"items":active,"next_cursor":null,"has_more":false}
    })
}

fn content() -> Value {
    json!({"title_pattern":"Handle {name}","goal":"Review fixture","deliverables":[],"checklist":[]})
}

impl Server {
    pub(super) fn write_count(&self) -> usize {
        self.0.lock().unwrap().writes.len()
    }

    pub(super) fn remove_link(&self) {
        let mut state = self.0.lock().unwrap();
        state.links.values_mut().next().unwrap()["removed_at"] = json!("removed");
    }
}

impl Respond for Server {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut state = self.0.lock().unwrap();
        let path = request.url.path();
        if path == "/api/v1/users/me" {
            state.accounts += 1;
            return reply(json!({"id":7,"username":"owner"}));
        }
        let Some(relative) = path.strip_prefix("/api/v1/repos/owner/") else {
            return code(404, "NOT_FOUND");
        };
        let (repo, route) = relative.split_once('/').unwrap_or((relative, ""));
        let repo_id = match repo {
            "anchor" => 1,
            "target" => 2,
            _ => return code(404, "NOT_FOUND"),
        };
        if repo == "target" && state.deny_target {
            return code(403, "FORBIDDEN");
        }
        if route.is_empty() {
            return reply(
                json!({"id":repo_id,"name":repo,"viewer_can_write":true,"recovery_actor_id":7}),
            );
        }
        let Some(route) = route.strip_prefix("collaboration/") else {
            return code(404, "NOT_FOUND");
        };
        if request.method.as_str() == "GET" {
            if route == "capabilities" {
                let names = if state.old {
                    vec!["sessions"]
                } else {
                    vec!["groups", "templates", "rules", "sessions"]
                };
                return reply(json!({
                    "contract_version":"1.2","repo":format!("owner/{repo}"),
                    "caller":{"repo_collab_read":true,"repo_write":true},
                    "capabilities":names.into_iter().map(|name| json!({"name":name,"version":"1.0","status":"stable"})).collect::<Vec<_>>()
                }));
            }
            if route == "sessions" {
                return reply(json!({"items":[
                    {"id":ORIGINAL,"state":"online"},{"id":REPLACEMENT,"state":"online"},
                    {"id":ANCHOR_SESSION,"state":"online"}
                ],"next_cursor":null}));
            }
            if route == "rules" {
                return reply(json!({"resolved_commit":OID,"discovery_version":1,
                    "entries":[],"truncated":false,"skipped":[],"manifest":{"status":"absent"}}));
            }
            if route == format!("templates/{TEMPLATE}") {
                assert_eq!(request.url.query(), Some("version=1"));
                let mut version = content();
                version["template_id"] = json!(TEMPLATE);
                version["version"] = json!(1);
                return reply(
                    json!({"id":TEMPLATE,"name":"Template","latest_version":state.latest.max(1),
                    "version":version}),
                );
            }
            if route == format!("groups/{GROUP}") && state.group {
                return reply(group(&state));
            }
            if let Some(task) = route.strip_prefix("tasks/") {
                let (id, part) = task.split_once('/').unwrap_or((task, ""));
                if let Some((_, row, source)) = state
                    .tasks
                    .values()
                    .find(|(owner, row, _)| owner == repo && row["id"] == id)
                {
                    return reply(match part {
                        "template" => source.clone(),
                        "takeovers" => json!({"items":state.takeovers,"next_cursor":null}),
                        "completion-status" => json!({
                            "task_id":id,"task_version":1,"declared_status":"done","conditions":[]
                        }),
                        "dependencies" => json!({
                            "task_id":id,"graph_version":1,"status_source":"declared",
                            "dependencies":[],"blocked_by":[]
                        }),
                        _ => row.clone(),
                    });
                }
            }
            return code(404, "NOT_FOUND");
        }
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let session = request
            .headers
            .get("X-Ironforge-Session")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            request.headers.get("X-Ironforge-Session-Secret").unwrap(),
            SECRET
        );
        state
            .writes
            .push((route.into(), body.clone(), session.clone()));
        if route == "groups" {
            state.group = true;
            return reply(group(&state));
        }
        if route == "tasks/from-template" {
            if state.conflict_task {
                return code(409, "IDEMPOTENCY_KEY_REUSED");
            }
            let key = body["client_task_id"].as_str().unwrap().to_owned();
            if let Some((_, task, template_link)) = state.tasks.get(&key) {
                return reply(json!({"task":task,"template_link":template_link,"replayed":true}));
            }
            let id = uuid(state.tasks.len() + 1);
            let task = json!({"id":id,"title":"Handle same","branch":body["branch"],
                "owner_session_id":body["owner_session_id"],"paths":body["paths"],"version":1,"status":"done"});
            let source = json!({
                "task_id":id,"creator_kind":"session","creator_id":session,
                "rules_commit":body["rules_ref"],"template_id":TEMPLATE,"template_version":body["version"],
                "snapshot":{
                    "template_id":TEMPLATE,"template_name":"Template","template_version":1,
                    "title_pattern":"Handle {name}","goal":"Review fixture","deliverables":[],"checklist":[],
                    "params":body["params"],"rendered_title":"Handle same"
                }
            });
            state
                .tasks
                .insert(key, (repo.into(), task.clone(), source.clone()));
            if state.lose_task > 0 {
                state.lose_task -= 1;
                return code(503, "LOST_RESPONSE");
            }
            return reply(json!({"task":task,"template_link":source,"replayed":false}));
        }
        if route == format!("groups/{GROUP}/links") {
            let key = body["client_request_id"].as_str().unwrap().to_owned();
            if let Some(link) = state.links.get(&key) {
                return reply(link.clone());
            }
            if body["expected_group_version"] != group(&state)["version"] {
                return code(409, "VERSION_CONFLICT");
            }
            let id = uuid(state.links.len() + 100);
            let link = json!({
                "id":id,"group_id":GROUP,"target_repo":{"id":body["target_repo_id"]},
                "task":{"id":body["target_task_id"],"version":1},"commit":null,"removed_at":null,
                "created_by_kind":"session","created_by_id":session
            });
            state.links.insert(key, link.clone());
            if state.lose_link > 0 {
                state.lose_link -= 1;
                return code(503, "LOST_RESPONSE");
            }
            return reply(link);
        }
        code(404, "NOT_FOUND")
    }
}

pub(super) async fn start() -> (MockServer, Server) {
    let server = MockServer::start().await;
    let state = Server::default();
    Mock::given(|_: &Request| true)
        .respond_with(state.clone())
        .mount(&server)
        .await;
    (server, state)
}

fn actions(report: &Value) -> &[Value] {
    report["actions"].as_array().unwrap()
}

#[tokio::test]
async fn dispatch_replays_eight_items_and_preserves_pinned_version() {
    let (server, state) = start().await;
    let fixture = Fixture::new(&server.uri(), 8);
    let preview = fixture.preview();
    let digest = preview["plan_digest"].as_str().unwrap();
    assert_eq!(actions(&preview).len(), 17);
    assert!(!fixture.batch.join("p1").exists());
    assert!(!fixture.batch.join(".ifg-p1.lock").exists());
    assert!(state.0.lock().unwrap().writes.is_empty());
    let manifest = fs::read(fixture.batch.join("batch.json")).unwrap();
    {
        let mut state = state.0.lock().unwrap();
        state.latest = 2;
        state.lose_task = 1;
        state.lose_link = 1;
    }
    let first = fixture.run(&fixture.original, &["--apply", digest], 1);
    assert_eq!(actions(&first)[1]["reason"], "REMOTE_RESULT_UNKNOWN");
    assert_eq!(state.0.lock().unwrap().tasks.len(), 8);
    let second = fixture.run(&fixture.original, &["--apply", digest], 1);
    assert_eq!(actions(&second)[1]["proof"], "same_request_acknowledged");
    assert_eq!(actions(&second)[9]["reason"], "REMOTE_RESULT_UNKNOWN");
    let complete = fixture.run(&fixture.original, &["--apply", digest], 0);
    assert_eq!(complete["status"], "verified");
    assert_eq!(
        actions(&complete)
            .iter()
            .filter(|row| row["status"] == "verified")
            .count(),
        17
    );
    assert_eq!(actions(&complete)[9]["proof"], "same_request_acknowledged");
    assert_eq!(actions(&complete)[1]["template"]["rules_commit"], OID);
    let replay = fixture.run(&fixture.original, &["--apply", digest], 0);
    assert_eq!(replay["remote_requests"], 0);
    assert_eq!(replay["writes_performed"], false);
    let journal = fs::read_to_string(fixture.batch.join("p1/dispatch/journal.json")).unwrap();
    assert!(!journal.contains(TOKEN));
    assert!(!journal.contains(SECRET));
    assert_eq!(
        fs::read(fixture.batch.join("batch.json")).unwrap(),
        manifest
    );
    let published = fixture.run(&fixture.original, &["--publish", digest], 0);
    assert_eq!(published["publication"]["revision"], 2);
    let manifest = super::read(&fixture.batch.join("batch.json"));
    assert_eq!(manifest["group_id"], GROUP);
    assert_eq!(
        manifest["items"][0]["task_id"],
        actions(&complete)[1]["object_id"]
    );
    assert_eq!(
        fixture.run(&fixture.original, &["--publish", digest], 0)["writes_performed"],
        false
    );
    let state = state.0.lock().unwrap();
    assert_eq!(state.tasks.len(), 8);
    assert_eq!(state.links.len(), 8);
    assert_eq!(state.writes.len(), 19);
    for (route, body, _) in &state.writes {
        if route == "tasks/from-template" {
            assert_eq!(body["version"], 1);
            assert_eq!(body["rules_ref"], OID);
        }
    }
}

#[tokio::test]
async fn dispatch_identity_changes_require_explicit_verified_binding() {
    let (server, state) = start().await;
    let fixture = Fixture::new(&server.uri(), 2);
    let preview = fixture.preview();
    let digest = preview["plan_digest"].as_str().unwrap();
    state.0.lock().unwrap().lose_task = 1;
    fixture.run(&fixture.original, &["--apply", digest], 1);
    let op = actions(&preview)[1]["op_id"].as_str().unwrap();
    let writes = state.0.lock().unwrap().writes.len();
    let inspected = fixture.run(&fixture.replacement, &["--reconcile", op], 0);
    assert_eq!(actions(&inspected)[0]["status"], "unknown");
    let refused = fixture.run(&fixture.replacement, &["--apply", digest], 1);
    assert_eq!(actions(&refused)[1]["detail"], "DISPATCH_IDENTITY_CHANGED");
    assert_eq!(state.0.lock().unwrap().writes.len(), writes);
    let incorrect = fixture.run(
        &fixture.replacement,
        &["--reconcile", op, "--bind", &uuid(2)],
        1,
    );
    assert_eq!(actions(&incorrect)[0]["status"], "unknown");
    let reconciled = fixture.run(
        &fixture.replacement,
        &["--reconcile", op, "--bind", &uuid(1)],
        0,
    );
    assert_eq!(actions(&reconciled)[0]["proof"], "operator_bound");
    fixture.run(&fixture.replacement, &["--apply", digest], 0);
    let state = state.0.lock().unwrap();
    assert!(state
        .writes
        .iter()
        .all(|(_, _, session)| session != REPLACEMENT));
    assert_eq!(state.tasks.len(), 2);
    assert_eq!(state.links.len(), 2);
}

#[tokio::test]
async fn dispatch_blocks_old_server_permission_loss_and_removed_links() {
    let (server, state) = start().await;
    let fixture = Fixture::new(&server.uri(), 2);
    state.0.lock().unwrap().old = true;
    let old = fixture.preview();
    assert_eq!(old["reason"], "DISPATCH_CAPABILITY_UNAVAILABLE");
    assert!(!fixture.batch.join("p1").exists());
    state.0.lock().unwrap().old = false;
    let preview = fixture.preview();
    let digest = preview["plan_digest"].as_str().unwrap();
    fixture.run(&fixture.original, &["--apply", digest], 0);
    let writes = state.0.lock().unwrap().writes.len();
    {
        let mut state = state.0.lock().unwrap();
        state.removed = true;
        state.links.values_mut().next().unwrap()["removed_at"] = json!("removed");
    }
    let removed = fixture.run(&fixture.original, &["--apply", digest], 1);
    assert_eq!(
        actions(&removed)[0]["reason"],
        "GROUP_VERSION_OR_LINKS_CHANGED"
    );
    assert_eq!(removed["remote_requests"], 0);
    {
        let mut state = state.0.lock().unwrap();
        state.removed = false;
        for row in state.links.values_mut() {
            row["removed_at"] = Value::Null;
        }
        state.deny_target = true;
    }
    let denied = fixture.run(&fixture.original, &["--apply", digest], 1);
    assert_eq!(denied["remote_requests"], 0);
    assert!(actions(&denied)[1]["object_id"].is_null());
    assert_eq!(state.0.lock().unwrap().writes.len(), writes);
}

#[tokio::test]
async fn dispatch_stops_on_persisted_idempotency_key_conflict() {
    let (server, state) = start().await;
    let fixture = Fixture::new(&server.uri(), 1);
    let preview = fixture.preview();
    let digest = preview["plan_digest"].as_str().unwrap();
    state.0.lock().unwrap().conflict_task = true;
    let rejected = fixture.run(&fixture.original, &["--apply", digest], 1);
    assert_eq!(
        actions(&rejected)[1]["detail"],
        "DISPATCH_REQUEST_KEY_CONFLICT"
    );
    assert_eq!(actions(&rejected)[1]["status"], "unknown");
    let writes = state.0.lock().unwrap().writes.len();
    state.0.lock().unwrap().conflict_task = false;
    let retried = fixture.run(&fixture.original, &["--apply", digest], 1);
    assert_eq!(
        actions(&retried)[1]["detail"],
        "DISPATCH_REQUEST_KEY_CONFLICT"
    );
    assert_eq!(retried["remote_requests"], 0);
    assert_eq!(state.0.lock().unwrap().writes.len(), writes);
}

#[tokio::test]
async fn dispatch_refuses_git_mapping_and_changed_input_without_remote_writes() {
    let (server, state) = start().await;
    let fixture = Fixture::new(&server.uri(), 1);
    let report = fixture.command().output().unwrap();
    super::status(&report, 0);
    assert_eq!(super::output_json(&report)["status"], "unbound");
    assert_eq!(state.0.lock().unwrap().accounts, 0);
    let preview = fixture.preview();
    let digest = preview["plan_digest"].as_str().unwrap();
    let mut mapping = super::read(&fixture.mapping);
    mapping["items"][0]["params"]["name"] = json!("other");
    fs::write(&fixture.mapping, serde_json::to_vec(&mapping).unwrap()).unwrap();
    let mut changed = fixture.command();
    changed.arg("--mapping").arg(&fixture.mapping).args([
        "--session",
        &format!("{ANCHOR}={}", fixture.anchor.display()),
        "--session",
        &format!("{TARGET}={}", fixture.original.display()),
        "--apply",
        digest,
    ]);
    let changed = changed.output().unwrap();
    super::status(&changed, 1);
    assert!(String::from_utf8_lossy(&changed.stderr).contains("PLAN_CHANGED"));
    assert!(!fixture.batch.join("p1").exists());
    let mut batch = super::read(&fixture.batch.join("batch.json"));
    batch["repos"][1]["kind"] = json!("git");
    batch["repos"][1]["repo_id"] = Value::Null;
    fs::write(
        fixture.batch.join("batch.json"),
        serde_json::to_vec(&batch).unwrap(),
    )
    .unwrap();
    let rejected = fixture
        .command()
        .arg("--mapping")
        .arg(&fixture.mapping)
        .output()
        .unwrap();
    super::status(&rejected, 2);
    assert!(state.0.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn separate_worker_sessions_and_verify_reassignment_without_recreating_tasks() {
    let (server, state) = start().await;
    let f = Fixture::new(&server.uri(), 3);
    let old = f.preview();
    let mut mapping = super::read(&f.mapping);
    mapping["group_owners"] = json!([
        {"repo":"target","group":"team-0","owner_session_id":REPLACEMENT},
        {"repo":"target","group":"team-2","owner_session_id":REPLACEMENT}
    ]);
    mapping["items"][2]["owner_session_id"] = json!(ORIGINAL);
    fs::write(&f.mapping, mapping.to_string()).unwrap();
    let preview = f.preview();
    let digest = preview["plan_digest"].as_str().unwrap();
    assert_ne!(old["plan_digest"], digest);
    assert_eq!(actions(&preview)[1]["creator_session_id"], ORIGINAL);
    assert_eq!(
        actions(&preview)[1]["initial_owner_session_id"],
        REPLACEMENT
    );
    assert_eq!(actions(&preview)[3]["initial_owner_session_id"], ORIGINAL);
    assert!(state.0.lock().unwrap().writes.is_empty());
    let applied = f.run(&f.original, &["--apply", digest], 0);
    let id = actions(&applied)[1]["object_id"].clone();
    let writes = {
        let mut state = state.0.lock().unwrap();
        let (_, task, _) = state
            .tasks
            .values_mut()
            .find(|(_, task, _)| task["id"] == id)
            .unwrap();
        task["owner_session_id"] = json!(ORIGINAL);
        task["version"] = json!(3);
        state.writes.len()
    };
    let no_history = f.run(&f.original, &["--apply", digest], 1);
    assert_eq!(no_history["remote_requests"], 0);
    state.0.lock().unwrap().takeovers.push(json!({
        "task_id":id,"from_session_id":REPLACEMENT,"to_session_id":ORIGINAL,
        "previous_task_version":2,"new_task_version":3,"outcome":"reassigned"
    }));
    for op in ["--apply", "--publish", "--publish"] {
        let replay = f.run(&f.original, &[op, digest], 0);
        assert_eq!(replay["remote_requests"], 0);
        assert_eq!(actions(&replay)[1]["current_owner_session_id"], ORIGINAL);
        assert_eq!(actions(&replay)[1]["owner_changed"], true);
    }
    assert_eq!(state.0.lock().unwrap().writes.len(), writes);
}

#[tokio::test]
async fn missing_owner_is_rejected_before_creating_a_group() {
    let (server, state) = start().await;
    let f = Fixture::new(&server.uri(), 1);
    let mut mapping = super::read(&f.mapping);
    mapping["items"][0]["owner_session_id"] = json!(uuid(42));
    fs::write(&f.mapping, mapping.to_string()).unwrap();
    assert_eq!(f.preview()["status"], "blocked");
    mapping["group_owners"] =
        json!([{"repo":"anchor","group":"team-0","owner_session_id": ORIGINAL}]);
    fs::write(&f.mapping, mapping.to_string()).unwrap();
    super::status(&f.output(&f.original, &[]), 2);
    assert!(state.0.lock().unwrap().writes.is_empty());
}
