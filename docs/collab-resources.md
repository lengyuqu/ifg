# Collaboration resources and run evidence

The local batch directory contains the approved manifest, local repository
bindings, and evidence. These commands use repository aliases from that
manifest. Put `--batch DIR` before the action. JSON is the default output.
Use `--summary` for a terminal report.

## Build resource snapshots

```sh
ifg collab batch resources --batch "$batch"
ifg collab batch resources --batch "$batch" register --repo-id cli --path "$extra_target"
ifg collab batch resources --batch "$batch" collect --repo-id cli --phase before --sizes \
  --reserve-bytes 21474836480 --estimate-bytes 8589934592
ifg collab batch resources --batch "$batch" collect --repo-id cli --phase after
```

The default reads saved snapshots. Collect each repository before dispatch
and after syncing the final branch. Collection asks Cargo for the effective
artifact and build directories for each bound worktree. It resolves path
aliases and reports shared or nested writable directories. Two groups with
independent directories can use the same sccache. Extra directories require
an explicit local registration. The inventory records Cargo directory
environment overrides, local sccache configuration, detectable build locks,
worktree cleanliness, and containment in the local target ref.

On Unix, collection reports capacity per filesystem. `--sizes` additionally
measures allocated bytes in the named directories with a bounded walk that
skips links and nested mounts. Equal paths share one measurement. Size values
describe individual directories and can overlap. Shared cache and Docker
usage have separate fields. An unavailable measurement or unconfirmed process
state is `null`. A supplied comparable build estimate and reserve inform the
number of concurrent builds. With an unknown estimate, measure one build
before planning the next set. These commands perform inventory and write
local observations under `p1/resources/<repo-id>/inventory.json`.

## Candidate validation

```sh
ifg collab batch runs --batch "$batch"
ifg collab batch runs --batch "$batch" collect --repo-id cli \
  --checkout "$checkout" --candidate "$candidate" --kind cargo --selection ifg:collab_checks
ifg collab batch runs --batch "$batch" collect --repo-id cli \
  --checkout "$checkout" --candidate "$candidate" --kind nextest --selection ifg:collab_checks
ifg collab batch runs --batch "$batch" collect --repo-id cli \
  --checkout "$checkout" --candidate "$candidate" --kind docs --selection ifg
ifg collab batch runs --batch "$batch" collect --repo-id cli \
  --checkout "$checkout" --candidate "$candidate" --kind full --selection ifg
ifg collab batch runs --batch "$batch" collect --repo-id cli \
  --checkout "$checkout" --candidate "$candidate" --kind e2e --selection collab-context
ifg collab batch runs --batch "$batch" show "$run_id"
ifg collab batch integration --batch "$batch" --record-run "$run_id"
```

The chosen checkout must be the exact root of a clean worktree for the bound
repository. Its HEAD must equal the full candidate OID. The collector
executes fixed commands against a private checkout and build directory and
checks the candidate, tree, and recorded inputs again before sealing.
`cargo` and `nextest` accept targets from the batch check allowlist. Choose
`ifg` or `ironforge` for the corresponding docs and full gate. Full validation
requires each prescribed step and a complete test transcript. Set aside disk
space for the isolated build when collecting a full or E2E run.

A run records actual passed, failed, skipped, and filtered counts alongside
the covered tests when the output supplies them. Ignored workspace E2E tests
are reported separately from a dedicated E2E run. The Cargo collector
requires a known E2E target and a binary path identifying the `ifg-e2e`
package. Its case names start with `ifg-e2e::`. A matching filename alone
does not exempt a skip, including on older Cargo layouts without a package
in the path. Review other skipped cases by passing an
exact recorded skipped test name and reason with repeatable
`--allow-skip 'CASE=REASON'`. A zero-execution run, a missing tool or step,
and incomplete output leave the evidence incomplete.

The E2E modes `collab-context` and `collab-registry` start a disposable
loopback server using the exact local image in the candidate manifest. They
build the candidate CLI with a fresh target, use that binary for the tests,
verify its digest, and require the live server to report the full expected
commit and a clean build. The reported container image ID must match the
candidate's pinned image ID.

### Reading the result

A successful `runs collect` exits 0. A failed or incomplete validation exits
1 and still emits the recorded result. Keep the run ID for diagnosis. When available,
`steps[].counts.failed_cases` lists the tests to rerun.
`runs show` returns 0 when the record can be read, even if the recorded
check failed. Use `outcome` to judge the check. A successful import
indicates that the transcript was saved as manual evidence.

Only collect from a trusted candidate. The isolated checkout runs its
build scripts, tests and gate script with the current user's privileges.
Git subprocesses may use local file transport for disposable fixtures.
Cargo resolves dependencies offline. The full gate runs the repository's
`scripts/check.sh --full` and requests unabridged Cargo output so the
collector can match case names, counts and skipped tests.

## External transcripts

```sh
ifg collab batch runs --batch "$batch" import --repo-id cli \
  --checkout "$checkout" --candidate "$candidate" --kind cargo --selection ifg:collab_checks \
  --transcript "$log" --exit-code 0
```

Import checks available transcript structure and records it as manual
evidence. Cargoy 0.8 JSON carries a tool status and may contain condensed test
output. Manual records support diagnosis. The integration stage requires
eligible controlled evidence for the exact candidate and required selection.

Sealed records are stored under `p1/integration-runs/<run-id>/result.json`.
The result stores hashes, execution facts, normalized counts, and stable
reason codes. Raw logs, credentials, and environment values are excluded.
