# Automation and Git

`ifg repo clone OWNER/NAME [DIR]` accepts `--depth N` (N > 0),
`--branch NAME`, `--single-branch`, `--no-checkout`, `--no-tags` and
`--origin NAME`. These are passed as individual arguments to Git, before the
URL and directory. The configured HTTPS/SSH transport and `--no-input`
behavior remain in effect. Git resolves a branch/tag name collision; callers
that require an unambiguous ref should verify the resulting checkout.

`ifg ci retry ID --debug` currently exits with a usage error before sending a
retry: the present server/runner has no debug rerun contract. Normal retry,
`--job` and `--failed` retain their existing behavior. Do not treat this as a
successful debug run.

`events watch` polls the repository event API; it is not a server subscription.
It stops with an error if the server reports that its cursor may have expired,
because events may have been lost. Recheck repository state, then start a new
watch. The server's expiry indication is conservative. Events are retained for
seven days. The existing watch command does not persist cursor or repository
identity and cannot safely recover across a repository rename or name reuse.

`events subscription create NAME --repository OWNER/NAME [--repository ...]
[--kind TYPE ...] [--pr NUMBER | --run ID]` stores one cursor and stable
repository ID per repository, plus the selected host and filters, in the local
configuration directory. `list`, `view`, `delete` and `run NAME --jsonl` manage
and resume it. Each saved cursor is paired with the repository's retention
generation and deletion watermark. The server updates both transactionally
when an event is deleted, and serializes event-ID allocation per repository
through commit so concurrent writes cannot overtake an uncommitted cursor.
Cleanup of already consumed events advances the saved generation and continues;
if the watermark passes the cursor, the subscription stops for review. A server
without watermark support, or a saved subscription without one, is refused;
recheck repository state and create a new subscription after upgrading. After
restoring an older database backup or running an older server binary, recheck
repository state and create new subscriptions: neither a restored generation
nor an older writer can prove event ordering across that interval. It is
polling, not a server subscription. Only one process can
hold a subscription lock at a time. Credentials are not saved. Each repository
is checked before and after polling; identity changes, revoked access, missing
identity envelopes and potentially expired cursors stop the run. Transient
transport, 429 and server failures retry from the saved cursor. Delivery is
at least once: a crash after output but before saving the cursor may replay an
event; consumers should deduplicate by repository ID and event ID. PR filters
require a number in a PR event payload and run filters require a pipeline ID.
The updated server emits `pull_request.review` and `commit_status.changed` in
the same database transaction as their respective writes. These event contracts
are available to the PR group; older servers do not emit them. Polling cannot
recover events the server never wrote, and cursor expiry requires a state check.

`cache delete --all --dry-run` previews a complete versioned server inventory;
`--yes` confirms deletion without a prompt. The fixed ID list is captured before
the first deletion, and output reports planned, deleted, failed and unattempted
IDs. On interruption the current ID can have an unknown outcome. The server
requires repository admin for both inventory and deletion; an older server
without inventory support is refused before deletion. An empty inventory exits 8
unless `--succeed-on-no-caches` is supplied. `--ref BRANCH` selects only caches
known to be exclusive to `refs/heads/BRANCH`; pass `refs/tags/NAME` to select
a tag. Shared and unknown entries are reported and preserved. The server
rechecks exclusivity under the cache-key lock at the separate `ref-exclusive`
endpoint; an older server cannot silently treat it as an unconditional delete.
Legacy caches remain unknown. As a safeguard against untracked access during a
binary downgrade, ref provenance from earlier server processes is considered
unknown after restart; it is not used for deletion. Roll back by restoring a
consistent database and cache archive backup, not by running an old binary on
the newer database. The cache-ref migration is forward-only.

For integration, add an `--automation-git` scenario to the existing isolated
container harness. Run `cargo test --locked -p ifg-e2e --test p1_automation_git
-- --ignored --nocapture --test-threads=1` with `IFG_E2E_URL`,
`CARGO_BIN_EXE_ifg`, and `P1_E2E_CONTAINER_ID` set to the disposable instance
and this worktree's binary. Clear external credentials and `IFG_E2E_PAT` first.
The instance needs Python 3 and `--allow-host-execution`; it must have no host
workspace or Docker socket mounts. The tests seed cache and event rows only in
that disposable container. Run `p1_ci_events` separately against the same kind
of instance for real CI failure, cancellation, attempt history and masking.
