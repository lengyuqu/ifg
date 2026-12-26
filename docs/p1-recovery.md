# Recover issue and pull-request writes

Use `ifg issue create --recover` or `ifg pr create --recover` in the same
instance, repository and account after a failed create. Use the ID printed
with the failure to choose a particular operation, for example
`ifg -R owner/repo pr create --recover=ID`. A run checks the server's durable
write receipt before deciding whether to create an object or resume its
remaining steps. The server commits the receipt, object and opening event
together. A missing or contradictory receipt for a known object stops
recovery and leaves the local state available for inspection.

A recovery journal under the configured ifg directory stores the request
inputs, stable repository and actor identities, and follow-up steps in an
owner-only file. It never stores the authentication token or a byte-for-byte
copy of body files or attachments. Keep the original files available until
the operation finishes. Restore a changed file before retrying its upload.
If the create request has no receipt and read its body from stdin, provide the
same bytes with `--recover=ID --body-file -`. Explicit title, body and PR
head/base arguments can replace saved input before a create commits. A receipt
fixes the created object, and input overrides at that point produce an error.
Use ordinary edit commands to change the object afterwards.

## Attachments

`issue create`, `issue comment`, `issue edit`, `pr create`, `pr edit`,
`pr comment` and `pr review` accept repeated `--attach FILE`. All files are
checked locally before writing. `issue edit --attach` accepts exactly one
issue, and `pr edit` uses the existing single-PR resolution rules.
Multi-step writes reject `--idempotency-key`.

New recovery-aware commands record each attempted upload by its own random ID.
A repeated upload after a missing response checks the receipt first. The server
checks the stable parent and bytes before committing an upload. After a partial
create, continue with `create --recover=ID`. For a partial edit, PR comment
or PR review, use the printed `issue attachment resume ID` or
`pr attachment resume ID`. The resume command accepts `--stdin` when the
original comment came from stdin and the server has no creation receipt.
Failures exit nonzero. Structured output from attachment steps includes the
confirmed uploads, incomplete uploads and the recovery command.

`pr attachment list REVIEW_ID --review-on PR_NUMBER` lists files on a
top-level review or general PR comment. Use `--comment` with a PR inline
comment ID or an issue comment ID. A direct PR attachment uses its PR number.
The review route scopes lookups to the parent PR and repository. Deleting a
general PR comment removes its attachment metadata and triggers blob cleanup.
An independently deleted attachment stays deleted on recovery.

## Discussions

`issue reopen NUMBER --comment TEXT` and `pr reopen TARGET --comment TEXT`
check the current object version before reopening. IronForge commits the
comment, state transition and events together, clears closure metadata and
rejects an unavailable PR source or base branch. Repeating a reopen on an
open discussion reports `reopened: false` and adds no comment. A locked
discussion can only receive the reopening comment from a repository writer.

`issue lock NUMBER --reason REASON` and `pr lock TARGET --reason REASON`
accept `off-topic`, `too-heated`, `resolved`, and `spam`. `view` shows the
current lock reason. Locking again with the same reason leaves the discussion
version unchanged. Unlocking clears the reason. Older servers must advertise
the new discussion and attachment capabilities before ifg sends those writes.

The server migration is additive. It preserves recoverable operation IDs across
restarts and rollbacks of client versions. A server downgrade after any use
requires restoring the pre-upgrade backup.
