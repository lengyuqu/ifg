use super::*;

fn command(fixture: &Fixture, args: &[&str]) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("ifg");
    command
        .current_dir(&fixture.root)
        .env_remove("IRONFORGE_PAT")
        .env_remove("IRONFORGE_URL")
        .env(
            "IRONFORGE_CONFIG_DIR",
            fixture.root.join("unused-scope-config"),
        )
        .arg("--no-input")
        .args(["collab", "batch"])
        .args(args);
    command
}

fn add_repo(fixture: &mut Fixture, id: &str, item: &str) -> Repo {
    let repo = fixture.repo(id, &[("README.md", "base\n")]);
    let branch = format!("work-{item}");
    let worktree = fixture.worktree(&repo, &branch, "main");
    fixture.item(item, id, &branch, &worktree, &["README.md"]);
    repo
}

fn integration(fixture: &Fixture, exit: i32) -> Value {
    report(
        command(
            fixture,
            &["integration", "--batch", ".", "--offline", "--strict"],
        )
        .output()
        .unwrap(),
        exit,
    )
}

fn resume(fixture: &Fixture, extra: &[&str]) -> Value {
    let mut cmd = cargo_bin_cmd!("ifg");
    cmd.current_dir(&fixture.root)
        .args([
            "--no-input",
            "collab",
            "resume",
            "--batch",
            ".",
            "--stage",
            "combine",
            "--offline",
        ])
        .args(extra);
    report(cmd.output().unwrap(), 0)
}

fn gate_ids(view: &Value) -> Vec<&str> {
    view["stages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|stage| stage["id"].as_str())
        .filter(|id| {
            matches!(
                *id,
                "server_full" | "client_full" | "client_docs" | "baseline" | "client_e2e"
            )
        })
        .collect()
}

fn init(fixture: &Fixture, options: &[&str]) -> Output {
    command(
        fixture,
        &[
            "init",
            "--out",
            "plan.json",
            "--record-root",
            "records",
            "--worktree-root",
            "trees",
        ],
    )
    .args(options)
    .output()
    .unwrap()
}

#[test]
fn missing_legacy_roles_stop_combination_instead_of_shrinking_it() {
    let mut fixture = Fixture::new();
    let server = add_repo(&mut fixture, "srv", "A");
    let client = add_repo(&mut fixture, "cli", "B");
    fixture.save();
    let known = integration(&fixture, 1);
    assert_eq!(known["scope"], "server_then_client");
    assert_eq!(known["integration_scope"]["source"], "legacy_inferred");
    assert_eq!(
        gate_ids(&known),
        ["server_full", "baseline", "client_e2e", "client_full"]
    );

    fixture.batch["repos"][0]["id"] = json!("backend");
    fixture.batch["items"][0]["repo"] = json!("backend");
    let binding = fixture.local["repos"]
        .as_object_mut()
        .unwrap()
        .remove("srv")
        .unwrap();
    fixture.local["repos"]["backend"] = binding;
    fixture.save();
    let unknown = integration(&fixture, 1);
    assert_eq!(unknown["scope"], "unresolved");
    assert_eq!(unknown["first_incomplete"]["id"], "integration_scope");
    assert_eq!(unknown["integration_scope"]["source"], "unresolved");
    assert_eq!(unknown["verdict"], "blocked");
    assert!(gate_ids(&unknown).is_empty());
    let rejected = command(
        &fixture,
        &[
            "integration",
            "--batch",
            ".",
            "--offline",
            "--record-candidate",
            "backend=HEAD",
        ],
    )
    .output()
    .unwrap();
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("INTEGRATION_SCOPE_UNRESOLVED"));
    p12_integration::accepted(&mut fixture, "A", "backend", &server.base);
    p12_integration::accepted(&mut fixture, "B", "cli", &client.base);
    let ready = resume(&fixture, &["--item", "A"]);
    let blocked = resume(&fixture, &[]);
    assert_eq!(ready["verdict"], "ready");
    assert_eq!(blocked["counts"]["ready"], 2);
    let selected = resume(&fixture, &["--item", "A", "--item", "B"]);
    assert_eq!(selected["verdict"], "blocked");
    assert_eq!(selected["counts"]["ready"], 2);
    assert_eq!(blocked["counts"]["required"], 2);
    assert_eq!(ready["counts"]["required"], 1);
    assert_eq!(blocked["verdict"], "blocked");
    assert_eq!(
        blocked["reasons"].as_array().unwrap().last().unwrap()["code"],
        "INTEGRATION_SCOPE_UNRESOLVED"
    );
    assert_eq!(blocked["integration_scope"], unknown["integration_scope"]);
    assert!(!fixture.root.join("p1").exists());

    // Import can preserve the old manifest so its owner can inspect the plan.
    let imported = report(
        init(
            &fixture,
            &[
                "--import",
                "batch.json",
                "--repo-root",
                &format!("backend={}", server.root.display()),
                "--repo-root",
                &format!("cli={}", client.root.display()),
            ],
        ),
        0,
    );
    assert_eq!(imported["integration_scope"], unknown["integration_scope"]);
    let preview_args = [
        "prepare",
        "--spec",
        "plan.json",
        "--batch",
        "records/round-preflight",
    ];
    let preview = report(command(&fixture, &preview_args).output().unwrap(), 0);
    assert_eq!(preview["verdict"], "blocked");
    let refusal = command(&fixture, &preview_args)
        .args(["--apply", preview["plan_digest"].as_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(refusal.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refusal.stderr).contains("confirm repository roles"));
    assert!(!fixture.root.join("records").exists());
}

#[test]
fn explicit_roles_keep_cross_repository_gates_across_custom_aliases() {
    for (server, client) in [
        ("srv", "cli"),
        ("backend", "frontend"),
        ("payments", "cashier"),
    ] {
        let mut fixture = Fixture::new();
        // Deliberately list the client first to exercise server-first ordering.
        add_repo(&mut fixture, client, "B");
        add_repo(&mut fixture, server, "A");
        fixture.batch["repos"][0]["role"] = json!("client");
        fixture.batch["repos"][0]["validation_profile"] = json!("ifg");
        fixture.batch["repos"][0]["contract"] = json!({
            "server": server, "baseline": true, "combined_e2e": true
        });
        fixture.batch["repos"][1]["role"] = json!("server");
        fixture.batch["repos"][1]["validation_profile"] = json!("ironforge");
        fixture.save();
        let result = integration(&fixture, 1);
        assert_eq!(result["scope"], "server_then_client");
        assert_eq!(result["integration_scope"]["source"], "explicit");
        assert_eq!(
            result["integration_scope"]["repositories"][client]["contract"]["server"],
            server
        );
        assert_eq!(
            gate_ids(&result),
            ["server_full", "baseline", "client_e2e", "client_full"]
        );
        let baseline = result["stages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|stage| stage["id"] == "baseline")
            .unwrap();
        assert_eq!(baseline["repo"], client);
        assert_eq!(baseline["required"], true);
    }
}

#[test]
fn init_previews_and_imports_explicit_scope_and_unchanged_contract() {
    let mut fixture = Fixture::new();
    let server = add_repo(&mut fixture, "backend", "A");
    let client = add_repo(&mut fixture, "tool", "B");
    let bindings = [
        format!("backend={}", server.root.display()),
        format!("tool={}", client.root.display()),
    ];
    let generated = report(
        init(
            &fixture,
            &[
                "--preset",
                "dual-repo",
                "--id",
                "explicit",
                "--repo-alias",
                "srv=backend",
                "--repo-alias",
                "cli=tool",
                "--repo-root",
                &bindings[0],
                "--repo-root",
                &bindings[1],
                "--contract-unchanged",
            ],
        ),
        0,
    );
    let spec: Value =
        serde_json::from_slice(&fs::read(fixture.root.join("plan.json")).unwrap()).unwrap();
    let scope = &generated["integration_scope"];
    assert_eq!(scope["source"], "explicit");
    assert_eq!(
        scope["repositories"]["tool"]["contract"],
        json!({
            "server": "backend", "baseline": false, "combined_e2e": false,
        })
    );
    let preview = report(
        command(
            &fixture,
            &[
                "prepare",
                "--spec",
                "plan.json",
                "--batch",
                "records/explicit",
            ],
        )
        .output()
        .unwrap(),
        0,
    );
    assert_eq!(preview["verdict"], "ready");
    assert_eq!(&preview["integration_scope"], scope);
    assert!(!fixture.root.join("records/explicit").exists());
    let digest = preview["plan_digest"].as_str().unwrap();
    let mut changed = spec.clone();
    changed["manifest"]["repos"][1]["contract"]["baseline"] = json!(true);
    fixture.write("plan.json", &changed);
    let rejected = command(
        &fixture,
        &[
            "prepare",
            "--spec",
            "plan.json",
            "--batch",
            "records/explicit",
            "--apply",
            digest,
        ],
    )
    .output()
    .unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("PLAN_CHANGED"));
    assert!(!fixture.root.join("records/explicit").exists());
    fixture.write("plan.json", &spec);
    let applied = report(
        command(
            &fixture,
            &[
                "prepare",
                "--spec",
                "plan.json",
                "--batch",
                "records/explicit",
                "--apply",
                digest,
            ],
        )
        .output()
        .unwrap(),
        0,
    );
    assert_eq!(applied["verdict"], "applied");
    let view = report(
        command(
            &fixture,
            &["integration", "--batch", "records/explicit", "--offline"],
        )
        .output()
        .unwrap(),
        0,
    );
    assert_eq!(gate_ids(&view), ["server_full", "client_full"]);
    fixture.write("export.json", &spec["manifest"]);
    let imported = report(
        command(
            &fixture,
            &[
                "init",
                "--import",
                "export.json",
                "--out",
                "imported.json",
                "--record-root",
                "other-records",
                "--worktree-root",
                "other-trees",
                "--repo-root",
                &bindings[0],
                "--repo-root",
                &bindings[1],
            ],
        )
        .output()
        .unwrap(),
        0,
    );
    assert_eq!(&imported["integration_scope"], scope);
    let imported_spec: Value =
        serde_json::from_slice(&fs::read(fixture.root.join("imported.json")).unwrap()).unwrap();
    assert_eq!(imported_spec["manifest"], spec["manifest"]);
}

#[test]
fn single_repository_presets_declare_roles_independently_of_aliases() {
    for (preset, canonical, alias, role, profile, kind, expected) in [
        (
            "server-only",
            "srv",
            "cli",
            "server",
            "ironforge",
            "server_only",
            "server_full",
        ),
        (
            "single-repo",
            "cli",
            "srv",
            "client",
            "ifg",
            "client_only",
            "client_docs",
        ),
    ] {
        let mut fixture = Fixture::new();
        let repo = add_repo(&mut fixture, alias, "A");
        let response = report(
            init(
                &fixture,
                &[
                    "--preset",
                    preset,
                    "--id",
                    "single",
                    "--repo-alias",
                    &format!("{canonical}={alias}"),
                    "--repo-root",
                    &format!("{alias}={}", repo.root.display()),
                ],
            ),
            0,
        );
        assert_eq!(response["integration_scope"]["kind"], kind);
        assert_eq!(
            response["integration_scope"]["repositories"][alias]["role"],
            role
        );
        assert_eq!(
            response["integration_scope"]["repositories"][alias]["validation_profile"],
            profile
        );
        fixture.batch["repos"][0]["role"] = json!(role);
        fixture.batch["repos"][0]["validation_profile"] = json!(profile);
        fixture.save();
        let tree = PathBuf::from(fixture.local["worktrees"]["A"].as_str().unwrap());
        edit(&tree, &[("README.md", "updated\n")]);
        let candidate = commit(&tree);
        p12_integration::accepted(&mut fixture, "A", alias, &candidate);
        let result = report(
            command(
                &fixture,
                &[
                    "integration",
                    "--batch",
                    ".",
                    "--offline",
                    "--record-candidate",
                    &format!("{alias}={candidate}"),
                ],
            )
            .output()
            .unwrap(),
            0,
        );
        assert_eq!(result["scope"], kind);
        assert_eq!(gate_ids(&result), [expected]);
        if profile == "ifg" {
            p12_integration::record_run(&fixture, &repo, alias, &candidate, "docs", "docs");
            let validated = report(
                command(
                    &fixture,
                    &[
                        "integration",
                        "--batch",
                        ".",
                        "--offline",
                        "--record-run",
                        "docs",
                    ],
                )
                .output()
                .unwrap(),
                0,
            );
            let docs = validated["stages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|stage| stage["id"] == "client_docs")
                .unwrap();
            assert_eq!(docs["verdict"], "ready");
        }
    }
}

#[test]
fn incomplete_and_conflicting_contracts_block_and_independent_flags_are_honored() {
    let mut fixture = Fixture::new();
    add_repo(&mut fixture, "srv", "A");
    add_repo(&mut fixture, "cli", "B");
    fixture.batch["repos"][0]["role"] = json!("server");
    fixture.batch["repos"][0]["validation_profile"] = json!("ironforge");
    fixture.batch["repos"][1]["role"] = json!("client");
    fixture.batch["repos"][1]["validation_profile"] = json!("ifg");
    let assert_blocked = |fixture: &Fixture, repo: &str, reason: &str| {
        fixture.save();
        let result = integration(fixture, 1);
        assert_eq!(result["scope"], "unresolved");
        assert_eq!(result["first_incomplete"]["id"], "integration_scope");
        assert_eq!(result["integration_scope"]["problems"][repo], reason);
    };
    assert_blocked(&fixture, "cli", "CROSS_REPOSITORY_CONTRACT_REQUIRED");
    for target in ["absent", "cli"] {
        fixture.batch["repos"][1]["contract"] = json!({
            "server": target, "baseline": false, "combined_e2e": false,
        });
        assert_blocked(&fixture, "cli", "CONTRACT_SERVER_INVALID");
    }
    fixture.batch["repos"][1]["contract"]["server"] = json!("srv");
    fixture.batch["repos"][0]["contract"] = fixture.batch["repos"][1]["contract"].clone();
    assert_blocked(&fixture, "srv", "SERVER_DECLARED_CLIENT_CONTRACT");
    fixture.batch["repos"][0]
        .as_object_mut()
        .unwrap()
        .remove("contract");
    fixture.batch["repos"][1]
        .as_object_mut()
        .unwrap()
        .remove("validation_profile");
    assert_blocked(&fixture, "cli", "VALIDATION_PROFILE_REQUIRED");
    fixture.batch["repos"][1]["validation_profile"] = json!("ifg");

    for (baseline, combined_e2e, gates) in [
        (true, false, ["server_full", "baseline", "client_full"]),
        (false, true, ["server_full", "client_e2e", "client_full"]),
    ] {
        fixture.batch["repos"][1]["contract"]["baseline"] = json!(baseline);
        fixture.batch["repos"][1]["contract"]["combined_e2e"] = json!(combined_e2e);
        fixture.save();
        assert_eq!(gate_ids(&integration(&fixture, 1)), gates);
    }
}
