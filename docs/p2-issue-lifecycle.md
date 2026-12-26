# Issue types and lifecycle

Issue types are `bug`, `feature` and `task`. Setting or clearing a type requires repository write access.

```sh
ifg -R owner/repo issue create --title 'Improve empty state' --type feature
ifg -R owner/repo issue edit 42 --type task
ifg -R owner/repo issue edit 42 --clear-type
ifg -R owner/repo issue view 42 --json --fields id,number,issue_type
ifg -R owner/repo issue list --type none --state all
ifg search issues --type bug --json
```

`none` selects untyped issues in lists and search. Existing issues are untyped until someone assigns a type. Type writes and filtered lists check the repository capability first. Issue search requires the server to acknowledge the applied filter.

Repository admins can soft-delete and restore issues. Both commands prompt unless you pass `--yes`. Use `--no-input --yes` in automation.

```sh
ifg -R owner/repo issue delete 42 --yes
ifg -R owner/repo issue deleted --jsonl --fields id,number,deleted_at
ifg -R owner/repo issue restore 42 --yes
```

The commands use the issue at the current repository and number and bind the write to its stable ID and version. Use the destination repository and number for a transferred issue. Restoration keeps the ID, number, comments, attachments and project memberships. Current permissions govern their visibility. Deleted issues are hidden from normal issue reads, lists and search.

The real E2E target requires `IFG_E2E_URL` for a disposable IronForge instance, `IFG_E2E_BUILD_COMMIT` for its clean server commit, `CARGO_BIN_EXE_ifg` for the candidate CLI, and an unset `IFG_E2E_PAT`. Use `bash scripts/e2e-docker.sh --issue-lifecycle` for restart coverage. The launcher sets `IFG_E2E_CONTAINER` to a dedicated, labeled container with a fixed loopback port. Run `cargo test --locked -p ifg-e2e --test p2_issue_lifecycle -- --ignored --nocapture --test-threads=1`.
