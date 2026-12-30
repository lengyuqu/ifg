# Focused local checks and acknowledgements

The batch workflow uses the existing [P0 records](collab-batch.md). Put the batch directory and the worktree in separate directory trees. The batch needs an item, a check policy and a local binding for both the repository and the item's branch.

```sh
ifg collab batch check --batch ./round-18 --item B2 --summary
ifg collab batch check --batch ./round-18 --item B2 --run docs \
  --trust-worktree /work/round-18/checks
ifg collab batch submit --batch ./round-18 --item B2 --run-id RUN_ID
ifg collab batch review --batch ./round-18 --item B2 --attempt ATTEMPT_ID
ifg collab batch review --batch ./round-18 --item B2 --attempt ATTEMPT_ID \
  --accept REVIEW_DIGEST --reason 'Confirmed the applicable checks' --reviewer Coordinator
ifg collab verify --batch ./round-18 --item B2 --stage handoff --offline
```

The check preview reads committed, staged, unstaged and untracked paths, including both names of a rename. Its suggestions identify the rules and paths they matched. Unmapped paths require the coordinator to review the scope. When several items share a branch, the preview identifies changes with overlapping or undeclared ownership. An item excludes paths assigned only to another item on the same branch. Undeclared paths remain visible to every item on that branch. The summary shows up to three paths per rule. Use JSON for the complete list and the declared check IDs. Preview leaves the batch directory and the checkout untouched and does not run a build.

The check ID identifies a policy in `batch.json`. The policy's `expected.selection` maps to a built-in operation. Use `docs` with kind `docs` for Markdown. The documentation adapter checks the committed diff, Markdown content and simple relative inline links. It checks repository-local link targets for existence and leaves external URLs, reference links and fragment anchors for manual review. For a test use kind `test` and a whitelisted package and integration target such as `ifg:collab_context` or `ifg-client:contract`. The full list lives in the CLI's [fixed target list](../crates/ifg/src/batch/targets.rs). The legacy `group-list` selection resolves to `ifg:collab_discovery`. Selection text is never passed to a shell.

To run, name one check and supply its absolute bound worktree with `--trust-worktree`. Cargo tests run in that checkout with the workspace lockfile, offline dependency resolution and a separate local `target/`. The tests and build scripts in that checkout execute local repository code. Use an exclusively controlled worktree for formal evidence. Git and the coordinator's local toolchain are part of the trust boundary. The workflow checks the candidate, tree, scope, binding, build settings and environment before and after execution. Dirty or narrowed runs provide development feedback and cannot become formal evidence. The tool does not capture raw output or environment values in the run record.

A passing test requires an observed libtest transcript and a successful process exit. It must run a nonzero number of tests and cover all `required_cases` in the policy. Only named `optional_cases` may be skipped. A narrow retest with `--case` helps diagnose a failure. To replace a failure, rerun the full check on the same candidate and include `--supersedes FAILED_RUN_ID`. The replacement must cover the previously executed cases and meet the original count. Submission includes failures for the same batch, repository, branch, candidate, selection and input snapshot, including failures the submitter omitted. Shared runs are evaluated against the case policy of each item.

Run evidence is sealed under `p1/runs/RUN_ID/result.json` with its digest. A directory containing only an intent indicates an interrupted or unfinished run. Repeat `--run-id` to submit several runs. An applicable run may serve multiple items on the same branch. Each check applies its own case policy to the observed transcript. Each item gets its own attempt, check-specific evidence entries and coordinator acknowledgement. Submission writes the P0 delivery with source `agent_report` before any acknowledgement. Failed or missing required checks yield a nonzero status even when an attempt record was written.

Review previews the evidence and current acknowledgements without writing. Use the preview's `review_digest` to accept; use `--reason` for all currently eligible evidence or a `--basis` JSON file mapping specific evidence IDs to reasons. Supply `--reviewer` when the repository has no local `user.name`. The tool binds the acknowledgement to the exact delivery bytes, evidence ID, check ID, item, attempt and candidate. To revoke, get a fresh preview for that attempt and use `--revoke REVIEW_DIGEST`. Revocations remain in `review.json`. Unrelated acknowledgements stay in force. Concurrent record changes require a fresh preview.

Review, resume, verify and the integration delivery stage check the original run records and look for applicable failures. A full failure with the same recorded inputs blocks the affected check as soon as its result is sealed. Recovery requires a full passing retry with `--supersedes`, submission and a new acknowledgement. A failure from a different candidate or input snapshot and a narrow `--case` run are outside this check. The report returns `unknown` when it cannot validate a required original. Review previews and delivery reports read the evidence without running tests.

Use local acknowledgement only for checks accepting `local_review`. Older manual evidence without a run ID continues to use its delivery and acknowledgement. Platform checks retain their existing platform requirements. Coordinators who share an operating-system account rely on local file ownership and reviewer judgement for the independence of reviews.

## Concurrent delivery

Short batch writes wait up to three seconds for the record lock. Checks in the same worktree still exclude each other. Retrying the same submission with identical evidence returns its existing attempt ID and `writes_performed: false`. A new applicable failure changes the evidence and requires another review.

A preview binds the selected item's review and its prerequisites. Independent reviewers can accept unrelated items from their original previews. An acceptance or revocation on the same item, or a changed prerequisite, requires a fresh preview. Reopen any preview issued before this upgrade.

The fixed `ifg:collab_batch_workflow` suite needs the local Git file transport for its disposable bare repositories. Its focused run now uses the same file-only policy as the isolated runner. Other focused targets retain their existing transport policy. The two entry points still provide distinct evidence and use separate checkout and build scopes.
