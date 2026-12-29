# Read task context and declared path overlaps

Use the repository that owns the task and your account's IronForge login.
A stored login or `IRONFORGE_URL` with `IRONFORGE_PAT` works in a new terminal.
Use `--summary` for a human-readable view. Both commands default to a single
JSON object, which you can also request explicitly with `--json`.

```sh
ifg -R OWNER/REPO collab task context TASK_ID
ifg -R OWNER/REPO collab task context TASK_ID --sections handoffs,work_packages --summary
ifg -R OWNER/REPO collab task overlaps TASK_ID --limit 20
```

## Task context

The task itself is always included. The default sections are `questions`,
`decisions`, `handoffs`, `work_packages`, and `dependencies`. Request the
additional `overlaps` or `messages` sections explicitly. In JSON,
`requested_sections` lists the requested sections in service priority
order, with duplicates removed. Each returned section carries its own
`captured_at`, `source`, `returned_count`, and `has_more`. The Git observation
carries its own time and an `observed`, `unavailable`, or `no_branch` status.
Compare the work package commit with the observed branch head even when the
task version stays the same.

The default response budget is 16,384 bytes. `--max-bytes` takes
4,096–262,144 bytes for the server response body. Read `truncation.sections`
for omitted items and `truncation.fields` for shortened fields. A section can
return zero items and still have more. `continue_with` names a relative
collaboration resource. Follow that resource's pagination contract when
you need to read further. For messages use `after_seq`, and for overlaps
use the cursor returned by the overlaps command. When a valid budget can't
hold the task, the command exits 1 with `error.code=BUDGET_TOO_SMALL` and
`error.details.needed_bytes` on stderr when the server supplies the size.

The summary shows open questions, active decisions, reported handoff
blockers and work packages. Use JSON to inspect the returned message bodies
and each record's `origin`. Treat titles, paths and bodies as user content.
The CLI leaves links and commands in those records for the reader to inspect.

The CLI checks the requested ID against the pack and its single task item.
It rejects conflicting IDs or section counts. For overlap pages, only an
explicit null cursor indicates the end. A missing, empty or repeated cursor
fails the read so a caller cannot mistake an incomplete page for a final one.

## Declared path overlap hints

The server compares literal files and directories declared by unfinished
tasks in the same repository. Use `--limit` between 1 and 100 to request one
page. A short or empty page can still carry a `next_cursor`. Pass the
opaque value back unchanged.

```sh
ifg -R OWNER/REPO collab task overlaps TASK_ID --cursor "$NEXT_CURSOR"
```

`authority=hint` identifies the result as a coordination aid.
`not_covered` lists the scope limits, including undeclared paths, actual
Git changes, glob expansion, and other repositories. `confidence` and
`declared_at` describe the freshness of the path declaration. Use
`owner_session_id`, `owner_state`, and `task_version` to distinguish the
current assignment from session presence. An item's `overlaps_truncated`
flag concerns additional path pairs for that item. Page continuation is
independent of that flag.

These reads use account credentials and reject `--session-file`. A server
without the requested capability returns an `unsupported_capability` error
with an alternate entry point. Task and repository authorization errors
follow the usual exit codes. Failed reads leave stdout empty and include a
JSON error on stderr in either output mode. Context records and overlap hints
document what was observed and declared. Use `ifg collab verify --batch DIR` to judge a
batch against its acceptance criteria.

## Isolated regression

Run `bash scripts/e2e-docker.sh --collab-context` with the pinned IronForge
image in `Cargo.toml` available locally. The suite creates temporary accounts
and sessions on a disposable instance and verifies the reported server
commit and clean build flag.
