# Discover and resume collaboration work

Use a local records root when you have access to the original batch plans.
Use the IronForge anchor repository when you only have the platform login.
Choose a directory or group ID explicitly before opening a recovery report.

## Find a saved batch

```sh
ifg collab batch list --root ./handoffs --summary
ifg collab resume --batch ./handoffs/round-17 --summary
ifg collab verify --batch ./handoffs/round-17 --stage handoff --item B1
```

`batch list` reads `batch.json` in the root's immediate subdirectories. It
skips linked directories and validates each plan using the same rules and
4 MiB size limit as `resume`. Discovery needs no login and runs no Git or
network operations. Keep records under an explicit root so a new terminal
can locate them without searching checkouts or reviewing delivery evidence.

The JSON object contains `items`, `scan_complete`, and `issues`. Each item
contains `directory` (relative to the requested root), `batch_id`, `revision`,
`title`, `repo_aliases`, `group_count`, `required_item_count`, and `conflict`.
The group count covers distinct groups with active items. The required count
covers active items explicitly marked required. Sort order is batch ID
ascending, revision descending, then directory ascending. A duplicate
batch ID and revision sets `conflict` on every matching directory.

Bad records produce `issues` entries containing the relative `directory` and
a stable `reason`. A directory name that cannot be represented as UTF-8 is
reported with a null directory. Valid candidates are retained and the
command exits with code 1 and `scan_complete: false`. A fully read root exits
with code 0, including empty roots and duplicate plans. A missing root
returns 8. A root exceeding 200 immediate subdirectories returns 1 without
a report and sets `error.reason` to `batch_scan_limit`. Choose a smaller root.

## Find a coordination group by anchor

```sh
ifg -R acme/forge collab group list --limit 20 --summary
ifg -R acme/forge collab group list --limit 20 --cursor "$NEXT_CURSOR"
ifg -R acme/forge collab resume --group GROUP_ID --summary
```

Supply the repository where the group was created. The current login or PAT
must have collaboration read access to that repository. The list uses the
repository-level `group_list` capability. An undetermined capability response
can lead to one list query on the same anchor. On an older instance, use a
known group ID, task ID or local batch directory to resume. The JSON error
for confirmed missing support has `reason: "unsupported_capability"` and
`capability: "group_list"`.

Each successful call returns one page as `items`, `next_cursor`, and `as_of`.
The server orders the page by creation time and ID descending. Every row
contains `id`, `anchor_repo_id`, `title`, `created_at`, and `origin`. The
page holds up to 50 groups by default, and `--limit` accepts 1–100. Pass the
opaque cursor unchanged for the same anchor and account. A null cursor ends
the listing. Refresh the first page to see groups created since the
previous read or recover from a rejected cursor. Authentication and
permission errors keep exit code 4, missing or unavailable repository errors
keep exit code 8, and malformed responses, rejected cursors, and other
service failures return 1.

Known-group recovery follows the visible link pages. It retains links
in page order, including multiple commits for the same task, and reports
`visible_link_count`, `unique_task_count`, and `commit_only_link_count` in
`discovery`. Task identity combines the target repository ID and task ID.
A link with both a task and a commit counts once as a link and contributes
to the task count. Visit the task in its target repository for details. The
report records `links_complete` and whether a local batch is bound
separately from the unknown delivery verdict. Read the confirmed local
batch plan to check the expected delivery scope.

Both list commands print one JSON object by default. `--json` explicitly
selects that format. `--summary` is mutually exclusive with `--json` and
prints a terminal summary. Both commands reject a session file and output
filters, and report invalid arguments with exit code 2. Local discovery
also rejects remote selection flags. When no usable report is available,
stdout is empty and diagnostics go to stderr. The last stderr line of a
failure without a report is a structured error object in either output mode.

See [batch handoffs](collab-batch.md) for the manifest and stage checks.
