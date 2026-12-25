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

Cache metadata does not include a ref, so ref-scoped deletion cannot be
implemented safely against this server. Bulk deletion and persistent,
cross-repository subscriptions are not implemented by this change.

For integration, wire an `--automation-git` scenario to the existing isolated
container harness and invoke `cargo test --locked -p ifg-e2e --test
p1_automation_git -- --ignored --nocapture` with `IFG_E2E_URL` and
`CARGO_BIN_EXE_ifg` set to the disposable instance and this worktree's binary.
Clear external credentials and `IFG_E2E_PAT` first. The current scenario covers
only the clone and unsupported-debug paths; it is not complete D-group
acceptance and must be extended before treating the group as complete.
