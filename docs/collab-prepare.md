# Prepare a local collaboration batch

Use separate roots for the batch records and development checkouts. Start with Git repositories you trust and a configured remote for each. The remote identifies the repository for [P0 batch observation](collab-batch.md). Initialization and preparation use only the configured URL and local Git objects, so the remote can be offline.

## Generate a specification

In this example, `$ROOT` is an existing directory outside the repositories. `$SRV` and `$CLI` are the roots of existing repositories.

```sh
ifg --no-input collab batch init --preset dual-repo \
  --id round-18 --out "$ROOT/round.json" \
  --record-root "$ROOT/records" --worktree-root "$ROOT/trees" \
  --repo-root "srv=$SRV" --repo-root "cli=$CLI"
```

The dual-repository example has five documentation items and three worktrees. A1 is on the server branch. B1 and B2 share one client branch, and C1 and C2 share another. B2 requires the A1 handoff during combination. For a single repository, use `--preset single-repo` and supply only the `cli` binding. It produces three items and three worktrees. An interactive terminal prompts for missing values, offers owner assignments, and confirms the draft before writing. The output path must be a new file in an existing directory.

By default, the examples use the current local branch and the configured `origin` remote. Use `--target cli=refs/heads/main` to select a different local target and `--remote cli=github` to name a different configured remote. A detached source checkout requires an explicit target for the examples. Local bare remotes and ordinary SSH or HTTPS remote URLs are supported. For a repository with no remote configured, configure a Git identity first so P0 can observe it.

The example paths and `docs` check describe Markdown-only work. For a development item, supply its title, scope, and a fixed test selection supported by `ifg collab batch check`. These options can be repeated for different items or for multiple scopes and checks on one item.

```sh
ifg --no-input collab batch init --preset single-repo \
  --id discovery-update --out "$ROOT/discovery.json" \
  --record-root "$ROOT/records" --worktree-root "$ROOT/trees" \
  --repo-root "cli=$CLI" --owner "B=client-team" \
  --item-title "B1=Update discovery" \
  --item-path "B1=crates/ifg/src/cmd/collab_batch/discovery.rs" \
  --item-path "B1=crates/ifg/tests/collab_discovery.rs" \
  --item-test "B1=ifg:collab_discovery"
```

Preset selections are limited to the [fixed Cargo test targets](../crates/ifg/src/batch/targets.rs) used by the local check runner. For a server item in the dual-repository example, use options such as `--item-path A1=crates/rg-http/src/api/collab_groups.rs --item-test A1=rg-http:collab_groups_tests`. Import an existing manifest for other policies. Importing one does not authorize new commands.

After preparing this batch and committing the B1 changes, run its generated check in the bound worktree.

```sh
ifg collab batch check --batch "$ROOT/records/discovery-update" \
  --item B1 --run test-ifg-collab_discovery \
  --trust-worktree "$ROOT/trees/discovery-update/B-cli"
```

For custom branches, dependency graphs or check policies, replace the preset with `--import PATH_TO_BATCH_JSON`. Supply one `--repo-root ID=DIR` for each manifest repository. The imported manifest retains its original ID, revision, check definitions and delivery policy. A `--shared-path "cli:PATH=coordinator"` assignment records a shared path owner when different groups declare overlapping scopes. A named group can also own a shared path. By default, worktree names are derived from batch, group and repository. To set a custom location, use `--worktree-dir ITEM=RELATIVE_DIR` for the first item on the branch.

## Preview and apply

```sh
ifg collab batch prepare --spec "$ROOT/round.json" \
  --batch "$ROOT/records/round-18" --summary
```

The preview reads the spec, manifests and Git metadata. It identifies the starting commit, destination, bindings, item scopes and any resource conflicts. It writes neither Git state nor a batch record. Review the proposed local files and worktree paths, then use the reported `sha256:…` digest in a separate call.

```sh
ifg collab batch prepare --spec "$ROOT/round.json" \
  --batch "$ROOT/records/round-18" --apply "$PLAN_DIGEST"
ifg collab resume --batch "$ROOT/records/round-18" --offline
```

The batch directory receives P0 `batch.json` and `local.json`, the default `p1/order.json` for preflight, and a `p1/briefs/GROUP.md` handoff for each active group. The batch root is local to this machine and contains absolute paths. Keep it private.

## Recover interrupted preparation

Run a new preview after an interruption. If the digest still matches, use the same apply command. The batch lock serializes concurrent requests. Action receipts under `p1/actions` and local Git ownership records let prepare resume after a branch or worktree was created. Git records branch creation and its `refs/ifg/prepare/` ownership ref in one transaction. A verified worktree retains its ownership marker in its Git administrative directory. These Git metadata are used during later readback. A dirty or advanced owned worktree is reported and preserved.

A stale digest reports `PLAN_CHANGED`. A revised manifest must link directly to the previous revision and include the P0 change note. A new plan can retain resources with the same group, repository, start, branch and path. A branch or worktree from another task requires coordinator resolution, even if it points to the same commit. When checkout finished without enough evidence to establish its ownership or completeness, the command leaves it in place and reports the affected resource. Repository-configured checkout filters require a separate, explicit checkout workflow.

Prepare uses the batch lock for local writes, disables Git hooks and automatic maintenance, forbids Git transports, and uses local commit objects. It does not fetch missing objects or launch the assigned agents. Keep `p1/plan.json`, `p1/actions` and Git's ownership records until the batch no longer needs to be resumed.

## Starting in a new terminal

The preparation report includes `cli_executable` and `cli_version`. Compare the executable you intend to use with the coordinator's selection. Verify `ifg collab batch check --help` and `ifg collab resume --help` before starting work. A missing command can mean an older installation is first on PATH. Use the verified binary explicitly in that terminal.

IronForge Smart HTTP remotes can use either `https://host/OWNER/REPO.git` or `https://host/git/OWNER/REPO.git`. Keep the deployment prefix and port in the manifest. Git URLs do not select where the CLI sends platform requests.
