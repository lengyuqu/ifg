# Audit local collaboration evidence

Use the audit to trace selected deliveries back to their original local files.

```sh
ifg collab batch audit --batch DIR --offline
ifg collab batch audit --batch DIR --offline --item A1 --strict
ifg collab batch audit --batch DIR --offline --compact
ifg collab batch audit --batch DIR --offline --compact --cursor CURSOR
```

Omit `--item` to audit the whole batch. Repeat it to select several deliveries. The delivery evaluator includes their declared prerequisites at the required stages. The report marks explicitly selected items and lists dependency edges. Candidate and validation evidence is reported for recorded candidates in the selected repositories.

The command uses local Git and the saved batch records. It makes no network requests, starts no checks, and performs no writes. Approval text, raw logs, saved checkout paths, and environment data stay in the source records. Audit is a separate query from the write operation that accepts a delivery.

## Read the report

`verdict` and `counts` come from the delivery evaluator. `audit_status` also accounts for local gaps in recorded candidates and their bound integration runs. Both values apply to the selected scope. An integration stage that has yet to be started is marked separately. Explicitly required CI can remain outstanding offline. Any saved pull-request observation includes its historical timestamp and state.

The report is a single JSON object with schema `ifg.collab.audit/1`. The `entries` array contains items, checks, evidence, dependencies, original runs, integration stages, gaps, and their impacts. Each shared gap has a stable `ref`. Join it to the corresponding `impact` rows for the affected delivery IDs and stages. An impact with `indirect: true` comes through a prerequisite. An integration reference whose original is missing can hide its repository identity. The report marks the selected deliveries it could affect with `potential: true`. Run replacement rows link each replacement to the original failure. Original run paths are relative to the batch directory.

- `locate_original` points to the selected delivery or run ID. Check the referenced file and its provenance with the coordinator.
- `inspect_intent` points to a recorded start without a result. Such a start can be in progress or interrupted.
- `inspect_original` points to a corrupt, inconsistent, or failing record. A newly observed applicable full failure remains visible until the original policy accepts a complete replacement.
- `compare_record_inputs` asks you to compare the recorded revision, candidate, tree, or check inputs.
- `inspect_source` identifies a local source you cannot read or a remote source that requires a separately authorized query.
- `refresh_audit` means that the observation changed while the command was reading. Retry the same query before using the affected verdicts.

Use the existing read-only reports to expand the next action:

```sh
ifg collab verify --batch DIR --offline --item ITEM
ifg collab batch integration --batch DIR --offline
```

A historical manual acknowledgement is marked `manual` when the batch's check policy permits it. The auditor checks the original manual delivery and acknowledgement using that policy. The controlled integration gate still requires its own passing original run.

## Paging and exit codes

`--compact` emits one JSON line of at most 8,192 UTF-8 bytes including the newline. Start another page with `page.next_cursor` and the same selection. A changed result can invalidate the cursor. Restart at the first page if that happens. `--cursor` requires `--compact`. The audit uses its own JSON schema and does not accept summaries, filters, templates, or write options.

| Code | Meaning |
| --- | --- |
| 0 | The report was generated. Inspect its verdict and gaps. |
| 1 | With `--strict`, the selected scope has a required local evidence gap. I/O errors also use code 1. |
| 2 | Invalid options, selection, cursor, or batch input structure. |
| 8 | The specified batch directory or manifest was absent. |
