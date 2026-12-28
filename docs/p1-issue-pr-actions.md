# Issue and PR body file input

`ifg issue edit NUMBER... --body-file FILE` and `ifg pr review [TARGET] --body-file FILE` read UTF-8 text from a file; `-` reads standard input. An initial UTF-8 BOM is removed, and empty input is passed through as an empty body. Input is limited to 16 MiB. `--body` and `--body-file` cannot be combined. Batch issue edits read the body once and preserve the existing per-issue version checks and partial-failure reporting. Unreadable or invalid UTF-8 input fails before any write. The commands work with `--no-input`; JSON output and exit codes retain their existing behavior.

## Issue URLs and compatibility flags

Use an issue number or a full IronForge issue URL with `issue view`, `edit`,
`comment`, `close` and `reopen`. A URL can select the repository without a
checkout. It must match the configured instance, including any deployment
prefix. A single trailing slash, query and fragment are accepted. Extra path
components after the number are refused. In a batch edit, numeric targets
use the repository named by the URL, and every URL and any explicit `-R`
must agree. A target or repository conflict fails the batch before any write.

The following aliases use the existing issue fields and permissions:

| Command | Option | Equivalent |
| --- | --- | --- |
| `issue edit` | `--add-sub-issue` / `--remove-sub-issue` | `--add-child` / `--remove-child` |
| `issue edit` | `--add-blocking` / `--remove-blocking` | `--add-blocks` / `--remove-blocks` |
| `issue edit` | `--remove-type` | `--clear-type` |
| `issue create` | `--blocking` | `--blocks` |
| `pr merge` | `--match-head-commit SHA` | `--expected-head SHA` |

Blocking options identify issues that the selected issue blocks. Blocked-by
options identify issues that block the selected issue. Relationship lists
accept comma-separated or repeated values, each a number or an issue URL
in the same repository. Relation and type changes still require the server
to advertise those capabilities. A head-bound merge still requires the
server's expected-head capability and refuses a moved head.

Use `-L N` as shorthand for `--limit N` with issue, pull request,
repository, release and cache lists and with search. For example:

```sh
ifg issue edit https://forge.example.com/alice/demo/issues/23 --add-sub-issue 40,41
ifg issue list -R alice/demo -L 5
ifg pr merge 12 --match-head-commit "$reviewed_sha"
```

## Browser views

`issue list --web` opens the Issues page. It takes open, closed or all state,
literal search text, one exact label, an assignee and a milestone. Labels
and milestone titles are resolved to repository IDs where needed. The browser
uses its own signed-in account to read results. `pr list --web` opens the
open, closed or merged tab. `pr diff --web` opens the Changes tab for the
selected pull request and takes a number, URL or branch.

Filters the corresponding page cannot represent are rejected. That includes
an explicit list limit, an advanced query, and diff options such as
`--patch`, `--name-only` and `--exclude`. Browser modes also reject structured
output flags. Each command prints the URL so it can be opened manually if
the platform opener is unavailable. Use an IronForge web build that provides
the Issues and Pulls routes and supports their URL filters.

## Closing issues

`ifg issue close NUMBER --reason completed|not-planned` records a structured reason. `--duplicate-of NUMBER` or `--duplicate-of OWNER/REPO#NUMBER` selects a duplicate target and implies `--reason duplicate`. `--comment TEXT` joins the closing comment and state change in one transaction. Bare `issue close NUMBER` retains its legacy behavior. `--json`, `--jsonl`, field selection, templates and `--jq` follow the existing output rules.

The author or a repository writer may close an issue; a comment on a locked issue requires repository write access. The target repository must be unarchived and visible to the account and token; the target must be currently located at the specified coordinates and unambiguous. A duplicate cannot point to itself or another duplicate; an issue that has incoming duplicates cannot itself become a duplicate. These restrictions prevent chains and cycles. Transferring a target preserves its stable identity; the detail response shows its current coordinates only when the current viewer and token can read it. Reopening clears the source issue's close metadata.

The close endpoint compares the issue version and observed snapshot, commits the state, comment, metadata and webhook events together, and returns 409 when the issue changed. An identical retry is a no-op using the stored closer and closing comment ID, even after event-log retention removes the event. If the closing comment was deleted or edited, inspect the issue and comments before retrying; the server returns a conflict rather than duplicating a comment. An old server lacking the capability is refused before the write. Because this endpoint can address another repository, IronForge refuses repository-allowlisted tokens for the structured close operation; tokens limited to branches are also refused. Bare legacy close keeps its existing token behavior. Invalid input is a usage error; server permission errors and conflicts preserve the existing exit and JSON error conventions.

## Pull request discussion and closing

`ifg pr lock [TARGET]` and `ifg pr unlock [TARGET]` require write permission to the target repository and fail on an archived repository. While locked, a user without write access cannot submit or edit a general comment, submit an inline comment, or submit a review, including approvals and change requests; a requested reviewer seat does not bypass the lock. Writers can continue. Locking does not prevent deleting one's comment or resolving threads. Lock changes and discussion writes serialize on the PR row. Repeating the same lock state is a no-op and does not create another event. Old servers are refused before a lock write. Branch-limited tokens are refused on these new endpoints.

`ifg pr close [TARGET] --comment TEXT` uses one transaction for the comment, close state and events. It compares the PR snapshot and version, and an identical retry does not add a second comment. The PR author or a writer may close; locked discussions require a writer to add the comment. An old server without the atomic capability is refused before writing.

`ifg pr close [TARGET] --delete-branch` independently confirms deletion; use `--yes` for non-interactive use. It resolves the source repository, checks its stable ID, current user's write access, archive and default-branch state, and requires a server that advertises guarded deletion with a repository-ID precondition. Fork source ownership comes from the PR rather than the target repository. It then closes the PR, performs a dry run, and deletes only the exact `refs/heads/` branch at the observed SHA. Both requests include the expected repository ID, so a different repository appearing at the same path cannot be deleted even if it contains the same commit. The server checks protection rules, other open or merging PRs and a compare-and-swap on the ref. Under IronForge's single-instance deployment boundary, repository locks serialize deletion with protection changes, PR creation or reopening, import, default-branch changes and repository lifecycle operations. PR creation and reopening refuse missing head or base branches; restoring the source ref makes reopening possible. An open PR import that encounters a concurrent reference operation stops with a retry instruction. A changed ref or refusal leaves the PR closed and reports how to inspect and retry. With `--json`, a deletion attempt returns a `pull_request` and `branch_deletion` object; a partial failure exits nonzero and reports the error on stderr. Multi-write `--delete-branch` cannot use an idempotency key.

For a merge conflict, stale version, moved branch, missing fork or insufficient source permission, inspect the PR and source repository before retrying. No branch is inferred from a tag or from an identically named target-repository branch.

Permission changes are not serialized with every in-flight request: a request that already passed an access check can continue while a collaborator or organization grant is revoked. Drain in-flight writes before relying on an immediate revocation boundary. The PR discussion row lock serializes lock state and discussion writes, but does not by itself serialize grant changes.

## Isolated integration

Run `bash scripts/e2e-docker.sh --issue-pr-actions`. The test registers temporary users, checks project links and close metadata across a restart, and verifies that only accepted reviews appear in search and events. It uses `git ls-remote` to verify that deleting a source branch preserves a same-named tag. It also checks fork permissions and source-only deletion.
