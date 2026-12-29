# Batch conflict preflight

Run preflight after dispatch to preview local branch changes. Run it again with
`--strict` after selecting the delivery records and updating the local target
refs for the batch.

```sh
ifg collab batch preflight --batch ./round-18 --summary
ifg collab batch preflight --batch ./round-18 --strict --offline
ifg collab batch preflight --batch ./round-18 --order ./order.json --summary
```

The command reads the P0 `batch.json` and `local.json` bindings, as well as
`review.json` and its selected `deliveries/<item>/<attempt>.json` records when
present. It compares the bound repository's configured remote identity and
checks each bound worktree's repository and branch. It runs locally in every
mode and accepts `--offline` for use alongside the other batch commands.
For remote deliveries the report identifies any cached remote-tracking refs
used. Update those refs separately when the preflight must reflect a recent
remote target.

## Merge order

The default is `p1/order.json` when prepared, otherwise the first active item
for each branch in manifest order. `--order FILE` replaces that order. Each
repository lists representative item IDs in the sequence the coordinator wants
to try. An entry may pin an item to a complete commit OID.

```json
{
  "schema": "ifg.collab.preflight-order/1",
  "repos": {
    "srv": ["A1"],
    "cli": [
      {"item": "B1", "oid": "ee67db59e5ac3d586ede53440f0173d918fc2725"},
      "C1"
    ]
  }
}
```

Items sharing a branch must select one candidate commit. Separate branches
that point to the same commit still produce one input head. An explicit order
must cover every available head exactly once and stay within repository
boundaries. The prepared or manifest order automatically collapses aliases.

## Reading the report

The default output is one JSON document with schema
`ifg.collab.preflight/1`. `--summary` prints repository, pair and order
diagnostics for review.

- `items` links each delivery to its candidate, declaration and observed
  worktree paths. `heads` deduplicates commit IDs within a repository.
  Each head lists the dispatch-base delta, its relationship to the target
  and its common-ancestor delta. The repository lists the current target
  and its delta from the dispatch base.
- `containments` shows when one head already contains another. `pairs`
  compares independent heads and reports both declared and actual path
  overlap. An overlapping path can merge cleanly. Distinct repositories
  appear independently in the report. The `dependencies` field lists
  declared links between items in different repositories.
- `ordered_steps` simulates the exact sequence from the observed target and
  records the input commits, resulting tree, and conflict paths. A conflict
  stops the sequence. Separate pair results may still be clean.
- `follow_up_checks` flags contract, migration registration, shared entry
  point and shared file behavior checks where the paths warrant them.
  Use `ifg collab batch review` and `ifg collab verify` for delivery evidence
  and its approval.

An early report returns exit status 0 when it can show usable diagnostics.
A strict report returns 1 when required deliveries, Git facts or the ordered
merge remain unresolved. Strict preflight checks the selected delivery
digest, candidate and current applicable local or cached refs, and requires
a clean worktree where the delivery calls for one. Invalid input returns 2
and a missing input entry returns 8.

Merge objects are written to a temporary Git directory with read-only
access to the source object store through Git alternates. Its synthetic
commit IDs are useful for explaining ordered steps and expire with the
temporary directory. Preflight leaves source worktrees, indexes, refs,
stashes and object stores intact. It disables hooks and executable filters,
reports custom merge drivers as requiring manual review, and distinguishes
text conflicts from missing Git data, timeout and storage failures. Git must
provide `merge-tree --write-tree` with `--attr-source` and
`check-attr --source` for divergent merge simulations. A shallow history or an observation that still changes
after one retry is reported as unknown.
