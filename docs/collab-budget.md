# Batch build budgets and revalidation

`ifg collab batch resources --batch DIR --advice` shows recorded resource observations and the offline revalidation plan. Use `--summary` for the text view. The plain `resources` command continues to read the original before and after inventory format. These views use local records and Git facts. Platform evidence is marked unavailable in the offline view.

## Plan a build wave

Collect the effective Cargo layout once for each bound repository. The phase names identify inventory slots, and each slot retains its actual observation time.

```sh
ifg collab batch resources --batch DIR collect --repo-id cli --phase before
ifg collab batch resources --batch DIR --advice --budget ./budget.json
ifg collab batch resources --batch DIR --summary --budget ./budget.json
```

Use `--budget` to authorize a current filesystem observation. It checks known build paths and the filesystem containing each path. It reads available capacity with `statvfs` unless the input provides an explicit observation. A path and its device come from a bound worktree and its collected effective Cargo layout. Legacy snapshots still show their historical observations. Collect a fresh layout for capacity planning when the layout is missing or when Cargo configuration, branch, path identity, or binding changes. Cargo config includes require a layout the collector can verify from the recorded inputs.

The JSON below assumes that A, B and C share device 123. Substitute the decimal device ID reported in `resources.build_budget.filesystems` or the collection's `filesystems` object.

```json
{
  "schema": "ifg.collab.resource-budget-input/1",
  "required_first": ["A"],
  "order": ["A", "B", "C"],
  "filesystems": {
    "123": {
      "available_bytes": 32212254720,
      "observed_at": "2026-12-30T12:34:56.123456789Z",
      "reserve_bytes": 8589934592,
      "unspent_commitment_bytes": 4294967296
    }
  },
  "estimates": {
    "A": 10737418240,
    "B": 8589934592,
    "C": 7516192768
  }
}
```

The budget is 18 GiB after subtracting the 8 GiB reserve and the 4 GiB in unspent commitments. A and B fit exactly, and the third group would put the total 7 GiB over budget. Use the timestamp of the supplied capacity observation. Omit both `available_bytes` and `observed_at` to query capacity locally. An omitted reserve uses the largest recorded reserve among the bound paths on that device. Enter commitments for additional space promised to other work. Existing occupancy is already reflected in available capacity.

An `estimates` value is an upper bound for a group's additional space on each device it uses. Without a group estimate or a requested sample class, the planner accepts an explicit `collect --estimate-bytes` value as the estimate per independent worktree and device. Several delivery items can share one worktree. Cargo's target and build directories consume the same per-worktree allowance when they are on the same device. Distinct filesystems have individual budgets. Device IDs, free bytes and quotas follow the local filesystem's reporting.

The planner considers prerequisite groups and the supplied order and recommends up to three groups. Every active group is still listed for editing. The wave describes disk feasibility under its reported observations. CPU, memory and concurrent external allocations require separate consideration. Missing paths, estimates or capacity leave a group pending measurement. The other groups can still be evaluated from their known independent paths.

Shared or nested writable paths block the affected groups while ownership is unclear. Where one group is authorized to use the path and the other group will stay idle, add a `directory_owners` object mapping the reported canonical directory to its approved group. Shared sccache is outside the writable-worktree isolation test.

## Record a peak series

Measure one isolated build and record filesystem available bytes before, during and after it. Supply the times of the build and the sampled readings in a JSON file. Give separate executions distinct IDs.

```json
{
  "schema": "ifg.collab.resource-peak-input/1",
  "sample_id": "branch-build-1",
  "filesystem": 123,
  "class": {
    "purpose": "branch",
    "check_type": "cargo",
    "build_config": "debug-j3",
    "toolchain": "rustc 1.95",
    "cache_state": "warm"
  },
  "started_at": "2026-12-30T12:00:01Z",
  "finished_at": "2026-12-30T12:00:17Z",
  "readings": [
    {"observed_at":"2026-12-30T12:00:00Z","available_bytes":32212254720},
    {"observed_at":"2026-12-30T12:00:10Z","available_bytes":21474836480},
    {"observed_at":"2026-12-30T12:00:18Z","available_bytes":26843545600}
  ]
}
```

```sh
ifg collab batch resources --batch DIR collect --repo-id cli --phase after --peak-sample ./peak.json
```

The import verifies the device against the bound repository's effective build paths. A series needs 3 to 128 ordered readings, coverage at both ends of the declared build interval, at least one observed point at the peak inside that interval, and a gap of at most 60 seconds between readings. The history retains up to 32 series per local batch repository. Duplicate IDs or overlapping measurement intervals on one device are rejected. The recorded increment is the observed drop from the first reading to the peak. The operator supplies the series, so other writes during measurement and peaks between readings remain sources of uncertainty. The command only imports an explicitly supplied series and leaves both saved inventory slots in place.

Set `sample_classes` in the budget input to map a group ID to the same five-field class object. Comparable series share their class, local binding, repository and device. The estimate needs three valid independent intervals and uses the largest measured increment. Use `estimates` to give a group an explicit bound. With only one or two comparable samples, plan to measure one build first. Inventory before and after values describe their own timestamps and provide no peak sample.

## Review the revalidation plan

`revalidation.items` keeps the verdict, applicable failures, original evidence, known inputs, unknown conditions and suggested targets for each check. `revalidation.plan.branch` groups matching execution inputs and retains every referencing item and check. Recover a missing referenced original before rerunning its selection if recovery is possible. A diagnostic run of one failed case retains its narrow coverage.

`revalidation.plan.combined` lists the required integration gates with their own source runs and scope. `shared_inputs` flags a known path changed by multiple groups for a combined behavior check. `merged` lists the post-merge assessment separately. A smoke-only recommendation is conditional on fresh confirmation of the bound merge and target and, where applicable, the server baseline. Full candidate validation remains a separate gate. These plans leave formal runs, reviews, and batch records unchanged.
